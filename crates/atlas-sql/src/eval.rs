//! SQLite-exact expression evaluation over batches (milestone 2.8).
//!
//! [`CompiledExpr`] is an [`Expr`] whose column references
//! have been resolved to batch column indexes at operator-construction time
//! (v0 resolution: by name against the scan schema). Evaluation is
//! **batch-grain** per [ADR-0010](
//! ../../../docs/adr/0010-executor-concurrency-model.md): one call evaluates
//! a whole [`RowBatch`], producing a value per row or a filter mask for
//! `WHERE`.
//!
//! # Semantics are SQLite's, verified against the embedded engine
//!
//! The embedded engine doubles as the differential-testing oracle
//! ([ADR-0001](../../../docs/adr/0001-embed-sqlite-per-node-engine.md)); the
//! behaviors below follow the cited documentation and were pinned
//! empirically against its bundled SQLite (3.53.x):
//!
//! * **Value comparison ordering** — NULL < INTEGER/REAL < TEXT < BLOB;
//!   numbers compare numerically across INTEGER/REAL (exactly, even past
//!   2⁵³); text compares by memcmp (`BINARY` collation); blobs compare by
//!   memcmp (<https://sqlite.org/datatype3.html> §4.1).
//! * **Three-valued logic** — a comparison with a NULL operand is NULL;
//!   `AND`/`OR`/`NOT` follow
//!   <https://sqlite.org/lang_expr.html#booleanexpr>:
//!   `FALSE AND unknown = FALSE`, `TRUE AND unknown = unknown`,
//!   `TRUE OR unknown = TRUE`, `FALSE OR unknown = unknown`,
//!   `NOT unknown = unknown`.
//! * **Truthiness** — numeric context: 0 and 0.0 are false, everything else
//!   true; text coerces through the CAST-to-NUMERIC rules first; blobs are
//!   false; NULL is unknown.
//! * **Arithmetic** (`+ - * / %`) — NULL propagates; operands coerce to
//!   numeric (non-numeric text and blobs become 0,
//!   <https://sqlite.org/lang_expr.html#binaryops>); mixed INTEGER/REAL runs
//!   in floating point; integer division/modulo by zero is NULL; **integer
//!   overflow promotes to REAL rather than erroring** on this engine
//!   generation (controller ruling for B9: follow the oracle; pre-3.47
//!   SQLite raised "integer overflow" here instead); float results that
//!   would be NaN normalize to NULL — SQLite has no NaN.
//! * **Modulo `%`** — both operands are intified (CAST-to-INTEGER:
//!   truncate toward zero, saturate, NaN→0) before the remainder; the
//!   result is INTEGER unless an operand was REAL-class, then REAL;
//!   `MIN % -1` is 0; a zero divisor (before *or* after intification) is
//!   NULL.
//! * **Concatenation `||`** — NULL propagates; every non-NULL operand is
//!   rendered as text and the result is always TEXT-class
//!   (<https://sqlite.org/lang_expr.html#concatop>). Blob operands contribute
//!   their raw bytes; bytes that are not valid UTF-8 pass through
//!   lossily-replaced because C1 models text as `String`
//!   ([NOTE(concat-lossy)] below).
//!
//! Milestone: 2.8 (batch B9), per ADR-0006: this evaluator runs Atlas-side
//! expressions only — engine-trait predicates stay in the `Value`
//! vocabulary, never a SQL AST.

use atlas_storage::engine::{Column, RowBatch};
use atlas_storage::value::Value;

use crate::ast::{BinaryOperator, Expr, UnaryOperator};
use crate::error::{Error, Result};

/// The schema an expression resolves against: the input columns plus the
/// relation names allowed as qualifiers (the table name and any alias).
#[derive(Debug, Clone, Copy)]
pub struct InputSchema<'a> {
    /// Columns of the input rows, in order.
    pub columns: &'a [Column],
    /// Qualifier names (table name, alias); matched ASCII
    /// case-insensitively like SQLite identifiers.
    pub relations: &'a [&'a str],
}

impl InputSchema<'_> {
    /// A schema with no columns and no relations — INSERT VALUES evaluate
    /// against this, so any column reference fails resolution exactly the
    /// way SQLite rejects "no such column" inside a VALUES clause.
    pub const EMPTY: InputSchema<'static> = InputSchema {
        columns: &[],
        relations: &[],
    };
}

/// An expression compiled against an [`InputSchema`]: column references are
/// bound to ordinal positions, literals carried as-is.
///
/// Owns only resolved data (`Send + 'static` by construction), so operators
/// built over it satisfy the ADR-0010 resource bound.
#[derive(Debug, Clone)]
pub struct CompiledExpr {
    root: Node,
}

#[derive(Debug, Clone)]
enum Node {
    Literal(Value),
    /// Ordinal position into each row of the evaluated batch.
    Column(usize),
    Binary {
        op: BinaryOperator,
        lhs: Box<Node>,
        rhs: Box<Node>,
    },
    Unary {
        op: UnaryOperator,
        expr: Box<Node>,
    },
}

impl CompiledExpr {
    /// Resolves `expr` against `schema`, binding column names to positions.
    ///
    /// Resolution is ASCII case-insensitive; a qualifier must name one of
    /// the schema's relations. Unknown names raise
    /// [`Error::UndefinedColumn`].
    pub fn compile(expr: &Expr, schema: &InputSchema<'_>) -> Result<Self> {
        Ok(Self {
            root: compile_node(expr, schema)?,
        })
    }

    /// Evaluates the expression once with no input row — the INSERT VALUES
    /// contract: only literals and constant sub-expressions reach here,
    /// because compilation against [`InputSchema::EMPTY`] already rejected
    /// column references.
    pub fn eval_const(&self) -> Result<Value> {
        let batch = RowBatch {
            rows: vec![Vec::new()],
        };
        self.eval_batch(&batch)?
            .pop()
            .ok_or_else(|| Error::Other("constant evaluation produced no row".to_string()))
    }

    /// Evaluates over a whole batch: one output [`Value`] per input row,
    /// in order (the batch-grain contract of ADR-0010).
    pub fn eval_batch(&self, batch: &RowBatch) -> Result<Vec<Value>> {
        batch.rows.iter().map(|row| self.eval_row(row)).collect()
    }

    /// Evaluates as a `WHERE` predicate over a batch, returning a keep-mask:
    /// `true` only where the result is truthy. Rows evaluating to NULL or
    /// false are excluded, exactly as SQLite's `WHERE` discards
    /// false-or-NULL (<https://sqlite.org/lang_expr.html#booleanexpr>).
    pub fn eval_mask(&self, batch: &RowBatch) -> Result<Vec<bool>> {
        batch
            .rows
            .iter()
            .map(|row| Ok(truthy(&self.eval_row(row)?) == Some(true)))
            .collect()
    }

    fn eval_row(&self, row: &[Value]) -> Result<Value> {
        eval_node(&self.root, row)
    }
}

fn compile_node(expr: &Expr, schema: &InputSchema<'_>) -> Result<Node> {
    match expr {
        Expr::Literal(value) => Ok(Node::Literal(value.clone())),
        Expr::ColumnRef { table, name } => {
            resolve_column(table.as_deref(), name, schema).map(Node::Column)
        }
        Expr::BinaryOp { op, lhs, rhs } => Ok(Node::Binary {
            op: *op,
            lhs: Box::new(compile_node(lhs, schema)?),
            rhs: Box::new(compile_node(rhs, schema)?),
        }),
        Expr::UnaryOp { op, expr } => Ok(Node::Unary {
            op: *op,
            expr: Box::new(compile_node(expr, schema)?),
        }),
    }
}

/// Resolves a (possibly qualified) column reference to its ordinal position.
///
/// Matching is ASCII case-insensitive per SQLite identifier rules; a
/// qualifier must name one of the schema's relations. The first match wins
/// if names repeat (scan schemas come from CREATE TABLE, which keeps them
/// unique, but projection outputs may legitimately duplicate names later).
/// Also used by the plan builder ([`crate::exec_sql`]) to detect direct-
/// column projections that can pass engine metadata through unchanged.
pub(crate) fn resolve_column(
    table: Option<&str>,
    name: &str,
    schema: &InputSchema<'_>,
) -> Result<usize> {
    if let Some(qualifier) = table {
        let known = schema
            .relations
            .iter()
            .any(|r| r.eq_ignore_ascii_case(qualifier));
        if !known {
            return Err(Error::UndefinedColumn(format!("{qualifier}.{name}")));
        }
    }
    schema
        .columns
        .iter()
        .position(|c| c.name.eq_ignore_ascii_case(name))
        .ok_or_else(|| Error::UndefinedColumn(name.to_owned()))
}

fn eval_node(node: &Node, row: &[Value]) -> Result<Value> {
    match node {
        Node::Literal(value) => Ok(value.clone()),
        Node::Column(index) => row.get(*index).cloned().ok_or_else(|| {
            Error::Other(format!(
                "batch row width {} too small for column index {index}",
                row.len()
            ))
        }),
        Node::Binary { op, lhs, rhs } => {
            let l = eval_node(lhs, row)?;
            let r = eval_node(rhs, row)?;
            eval_binary(*op, &l, &r)
        }
        Node::Unary { op, expr } => {
            let v = eval_node(expr, row)?;
            eval_unary(*op, &v)
        }
    }
}

fn eval_binary(op: BinaryOperator, l: &Value, r: &Value) -> Result<Value> {
    match op {
        BinaryOperator::Eq | BinaryOperator::NotEq => {
            let eq = match compare(l, r) {
                None => return Ok(Value::Null), // NULL propagates through =
                Some(o) => o.is_eq(),
            };
            Ok(Value::Integer(i64::from(eq == (op == BinaryOperator::Eq))))
        }
        BinaryOperator::Lt | BinaryOperator::LtEq | BinaryOperator::Gt | BinaryOperator::GtEq => {
            let hit = match compare(l, r) {
                None => return Ok(Value::Null),
                Some(o) => match op {
                    BinaryOperator::Lt => o.is_lt(),
                    BinaryOperator::LtEq => o.is_le(),
                    BinaryOperator::Gt => o.is_gt(),
                    _ => o.is_ge(),
                },
            };
            Ok(Value::Integer(i64::from(hit)))
        }
        BinaryOperator::Add | BinaryOperator::Sub | BinaryOperator::Mul | BinaryOperator::Div => {
            Ok(arith(op, l, r))
        }
        BinaryOperator::Mod => Ok(modulo(l, r)),
        BinaryOperator::Concat => Ok(concat(l, r)),
        // Three-valued logic, https://sqlite.org/lang_expr.html#booleanexpr.
        // Operands go through numeric truthiness ('abc'/blobs are false,
        // '-1' is true, NULL is unknown); FALSE AND x and TRUE OR x
        // short-circuit on the left operand alone.
        BinaryOperator::And => Ok(match truthy(l) {
            Some(false) => Value::Integer(0),
            Some(true) => match truthy(r) {
                Some(b) => Value::Integer(i64::from(b)),
                None => Value::Null,
            },
            None => match truthy(r) {
                Some(false) => Value::Integer(0),
                _ => Value::Null,
            },
        }),
        BinaryOperator::Or => Ok(match truthy(l) {
            Some(true) => Value::Integer(1),
            Some(false) => match truthy(r) {
                Some(b) => Value::Integer(i64::from(b)),
                None => Value::Null,
            },
            None => match truthy(r) {
                Some(true) => Value::Integer(1),
                _ => Value::Null,
            },
        }),
    }
}

fn eval_unary(op: UnaryOperator, v: &Value) -> Result<Value> {
    match op {
        // Negation follows the same promotion rules as binary arithmetic:
        // integers negate exactly except i64::MIN, which promotes to REAL
        // (verified against the bundled engine: -(-9223372036854775808) is
        // Real(9223372036854775808.0) there, not an error).
        UnaryOperator::Neg => Ok(match numeric_operand(v) {
            None => Value::Null,
            Some(Num::I(i)) => i
                .checked_neg()
                .map(Value::Integer)
                .unwrap_or_else(|| Value::Real(-(i as f64))),
            Some(Num::R(r)) => Value::Real(-r),
        }),
        UnaryOperator::Not => Ok(match truthy(v) {
            None => Value::Null,
            Some(b) => Value::Integer(i64::from(!b)),
        }),
    }
}

// ---- scalar helpers ------------------------------------------------------

/// Numeric operand classes after coercion; INTEGER arithmetic stays exact
/// until overflow promotes it to REAL (see [`arith`]).
#[derive(Debug, Clone, Copy, PartialEq)]
enum Num {
    I(i64),
    R(f64),
}

/// Three-valued truthiness: `None` is SQL unknown (a NULL operand).
fn truthy(value: &Value) -> Option<bool> {
    match value {
        Value::Null => None,
        Value::Integer(i) => Some(*i != 0),
        // SQLite has no NaN (datatype3.html §3.1: values that would be NaN
        // are stored/normalized as NULL); a stray NaN is therefore unknown,
        // exactly like NULL, instead of truthy (`NaN != 0.0` is true).
        Value::Real(r) if r.is_nan() => None,
        Value::Real(r) => Some(*r != 0.0),
        // Numeric context per https://sqlite.org/lang_expr.html#booleanexpr:
        // text coerces first, so 'abc' (no number → 0) is false and '-1'
        // is true; blobs are 0, hence false.
        Value::Text(s) => Some(match text_to_number(s) {
            Some(Num::I(i)) => i != 0,
            Some(Num::R(r)) => r != 0.0,
            None => false,
        }),
        Value::Blob(_) => Some(false),
        // Future C1 classes: conservative falsy until specified.
        _ => Some(false),
    }
}

/// Coerces a value into an arithmetic/modulo operand:
/// NULL → `None` (propagates); INTEGER/REAL pass through; text parses the
/// longest numeric prefix; blobs are 0
/// (https://sqlite.org/datatype3.html §3, CAST-to-NUMERIC rules).
fn numeric_operand(value: &Value) -> Option<Num> {
    match value {
        Value::Null => None,
        Value::Integer(i) => Some(Num::I(*i)),
        Value::Real(r) => Some(Num::R(*r)),
        Value::Text(s) => Some(text_to_number(s).unwrap_or(Num::I(0))),
        Value::Blob(_) => Some(Num::I(0)),
        // Future C1 classes coerce like blobs (zero) until specified.
        _ => Some(Num::I(0)),
    }
}

/// Parses the longest prefix of `s` that forms a SQLite numeric literal
/// (optional sign, digits, optional fraction, optional exponent; leading
/// whitespace skipped), distinguishing INTEGER from REAL results the way
/// CAST-to-NUMERIC does: a fraction or exponent makes it REAL, and an
/// integer too large for i64 turns into a REAL
/// (https://sqlite.org/lang_expr.html#literal_values). `None` when no
/// number is present at all (callers substitute 0, per SQLite).
fn text_to_number(s: &str) -> Option<Num> {
    let b = s.as_bytes();
    // All skipped/consumed bytes below are ASCII, so byte offsets stay on
    // char boundaries and `&s[..i]` slices are safe.
    let mut i = b
        .iter()
        .position(|c| !c.is_ascii_whitespace())
        .unwrap_or(b.len());
    let start = i;
    if matches!(b.get(i), Some(b'+') | Some(b'-')) {
        i += 1;
    }
    let int_start = i;
    while matches!(b.get(i), Some(c) if c.is_ascii_digit()) {
        i += 1;
    }
    let int_digits = i - int_start;
    let mut is_real = false;
    if b.get(i) == Some(&b'.') {
        let mut j = i + 1;
        while matches!(b.get(j), Some(c) if c.is_ascii_digit()) {
            j += 1;
        }
        // "5." and ".5" both count; a lone "." does not.
        if int_digits > 0 || j > i + 1 {
            is_real = true;
            i = j;
        }
    }
    if int_digits == 0 && !is_real {
        return None;
    }
    // Exponent only counts when well-formed; otherwise the prefix simply
    // ends before the 'e'.
    if matches!(b.get(i), Some(b'e') | Some(b'E')) {
        let mut j = i + 1;
        if matches!(b.get(j), Some(b'+') | Some(b'-')) {
            j += 1;
        }
        let exp_start = j;
        while matches!(b.get(j), Some(c) if c.is_ascii_digit()) {
            j += 1;
        }
        if j > exp_start {
            is_real = true;
            i = j;
        }
    }

    let text = &s[start..i];
    if is_real {
        text.parse::<f64>().ok().map(Num::R)
    } else {
        // Out-of-range integers become REAL ("integer too large turns into
        // a real"), matching literal parsing.
        Some(match text.parse::<i64>() {
            Ok(v) => Num::I(v),
            Err(_) => Num::R(text.parse::<f64>().ok()?),
        })
    }
}

/// Storage-class rank for cross-class comparison:
/// NULL < INTEGER/REAL < TEXT < BLOB
/// (https://sqlite.org/datatype3.html §4.1).
fn class_rank(value: &Value) -> u8 {
    match value {
        Value::Null => 0,
        Value::Integer(_) | Value::Real(_) => 1,
        Value::Text(_) => 2,
        Value::Blob(_) => 3,
        // Future C1 classes sort at the top until specified.
        _ => u8::MAX,
    }
}

/// Total-order comparison over non-NULL [`Value`] pairs; `None` when either
/// side is NULL (the comparison itself is then NULL — three-valued logic).
///
/// Numbers compare numerically across INTEGER/REAL — exactly, even beyond
/// f64's 53-bit mantissa (https://sqlite.org/datatype3.html §4.1: "numeric
/// ... compared using numeric affinity"); text and blobs compare by memcmp
/// (`BINARY` collation).
fn compare(l: &Value, r: &Value) -> Option<std::cmp::Ordering> {
    use Value::{Blob, Integer, Real, Text};
    use std::cmp::Ordering;

    if l.is_null() || r.is_null() {
        return None;
    }
    // SQLite has no NaN (datatype3.html §3.1): float results that would be
    // NaN are normalized to NULL upstream ([`arith`], storage), so a stray
    // NaN compares like NULL — the comparison itself is NULL (three-valued
    // logic). Handling it here keeps both numeric paths consistent, where
    // per-arm handling once ordered NaN greatest on one path and least on
    // the other.
    if matches!(l, Real(a) if a.is_nan()) || matches!(r, Real(b) if b.is_nan()) {
        return None;
    }
    let ord = match (l, r) {
        (Integer(a), Integer(b)) => a.cmp(b),
        // NaN excluded above, so the total order always applies.
        (Real(a), Real(b)) => a.partial_cmp(b).unwrap_or(Ordering::Equal),
        (Integer(a), Real(b)) => cmp_i64_f64(*a, *b),
        (Real(a), Integer(b)) => cmp_i64_f64(*b, *a).reverse(),
        (Text(a), Text(b)) => a.as_bytes().cmp(b.as_bytes()),
        (Blob(a), Blob(b)) => a.cmp(b),
        // Different classes never interleave numerically: rank decides.
        _ => class_rank(l).cmp(&class_rank(r)),
    };
    Some(ord)
}

/// Exact INTEGER-vs-REAL ordering, immune to f64's 53-bit mantissa:
/// SQLite answers `9007199254740993 < 9007199254740992.0` with false
/// (they compare equal), which naive `as f64` conversion gets wrong.
///
/// Precondition: `r` is finite — NaN compares like NULL upstream in
/// [`compare`] before this runs.
fn cmp_i64_f64(i: i64, r: f64) -> std::cmp::Ordering {
    use std::cmp::Ordering;

    const TWO_POW_63: f64 = 9_223_372_036_854_775_808.0; // exactly representable
    if r >= TWO_POW_63 {
        return Ordering::Less; // every i64 < 2^63
    }
    if r < -TWO_POW_63 {
        return Ordering::Greater;
    }
    // Within [-2^63, 2^63) the truncated integer part fits i128 exactly.
    let trunc = r.trunc() as i128;
    match (i as i128).cmp(&trunc) {
        Ordering::Equal => {
            // Same integer part: the fractional residue breaks ties.
            let frac = r - r.trunc();
            if frac > 0.0 {
                Ordering::Less
            } else if frac < 0.0 {
                Ordering::Greater
            } else {
                Ordering::Equal
            }
        }
        other => other,
    }
}

/// `+ - * /` with SQLite semantics: NULL propagation happened upstream
/// ([`numeric_operand`] returned `None`); INTEGER×INTEGER stays exact until
/// overflow, which promotes the operation to REAL (controller ruling B9:
/// follow the bundled engine, which yields Real(2^63) for
/// `9223372036854775807 + 1`); any REAL operand runs the whole op in f64
/// (±Inf on float overflow, as observed on the engine); results that would
/// be NaN normalize to NULL — SQLite has no NaN.
fn arith(op: BinaryOperator, l: &Value, r: &Value) -> Value {
    let (l, r) = match (numeric_operand(l), numeric_operand(r)) {
        (Some(l), Some(r)) => (l, r),
        _ => return Value::Null,
    };
    // Any zero divisor makes division NULL — integer zero or real zero
    // (including -0.0, which compares equal):
    // https://sqlite.org/lang_expr.html#binaryops.
    if op == BinaryOperator::Div && is_zero(r) {
        return Value::Null;
    }
    match (op, l, r) {
        (
            BinaryOperator::Add | BinaryOperator::Sub | BinaryOperator::Mul | BinaryOperator::Div,
            Num::I(a),
            Num::I(b),
        ) => {
            let exact = match op {
                BinaryOperator::Add => a.checked_add(b),
                BinaryOperator::Sub => a.checked_sub(b),
                BinaryOperator::Mul => a.checked_mul(b),
                _ => a.checked_div(b),
            };
            // Overflow (and only overflow: the zero divisor returned above)
            // promotes to REAL, mirroring the bundled engine.
            exact.map_or_else(
                || real_value(real_apply(op, a as f64, b as f64)),
                Value::Integer,
            )
        }
        (op, l, r) => real_value(real_apply(op, num_f64(l), num_f64(r))),
    }
}

/// Wraps a raw f64 arithmetic result as a [`Value`], normalizing NaN to
/// NULL: SQLite has no NaN — float results that would be NaN (reachable
/// through deliberately-kept ±Inf operands, e.g. `Inf - Inf` or `0 * Inf`)
/// surface as NULL, exactly like `SELECT (1e308*10) - (1e308*10)` returns
/// NULL on the engine (https://sqlite.org/datatype3.html §3.1).
/// ±Inf survives, as observed on the engine (`1e300*1e300` → Inf).
/// Modulo needs no such step: [`intify`] maps any NaN operand to 0 pre-op.
fn real_value(r: f64) -> Value {
    if r.is_nan() {
        Value::Null
    } else {
        Value::Real(r)
    }
}

/// Zero test across operand classes (`-0.0` counts as zero too).
fn is_zero(n: Num) -> bool {
    match n {
        Num::I(0) => true,
        Num::R(x) => x == 0.0,
        _ => false,
    }
}

fn num_f64(n: Num) -> f64 {
    match n {
        Num::I(i) => i as f64,
        Num::R(r) => r,
    }
}

fn real_apply(op: BinaryOperator, a: f64, b: f64) -> f64 {
    match op {
        BinaryOperator::Add => a + b,
        BinaryOperator::Sub => a - b,
        BinaryOperator::Mul => a * b,
        BinaryOperator::Div => a / b,
        _ => f64::NAN, // unreachable: only arithmetic ops route here
    }
}

/// `%` per the bundled engine: operands are intified (CAST-to-INTEGER:
/// truncate toward zero, saturate, NaN→0 — exactly Rust's `as i64`) before
/// the remainder; `MIN % -1` is 0; a divisor that is zero before *or after*
/// intification is NULL; the result stays INTEGER unless an operand arrived
/// REAL-class, then it surfaces as REAL (observed: `7.5 % 2` = Real(1.0),
/// `'7.5' % 2` = Real(1.0), `7 % -2` = Integer(1)).
fn modulo(l: &Value, r: &Value) -> Value {
    let l = numeric_operand(l);
    let r = numeric_operand(r);
    let (l, r) = match (l, r) {
        (Some(l), Some(r)) => (l, r),
        _ => return Value::Null,
    };
    // Zero divisor: checked on the coerced value before intification (1/0,
    // 1.0/0.0) and again after (7 % 0.5 intifies to 0).
    let divisor_zero = match r {
        Num::I(0) => true,
        Num::I(_) => false,
        Num::R(x) => x == 0.0,
    };
    if divisor_zero {
        return Value::Null;
    }
    let a = intify(l);
    let b = intify(r);
    if b == 0 {
        return Value::Null;
    }
    // C leaves MIN % -1 undefined; SQLite defines it as 0 (verified).
    let m = if a == i64::MIN && b == -1 {
        0
    } else {
        a.wrapping_rem(b)
    };
    if matches!(l, Num::R(_)) || matches!(r, Num::R(_)) {
        Value::Real(m as f64)
    } else {
        Value::Integer(m)
    }
}

/// CAST-to-INTEGER for a coerced operand (truncate/saturate/NaN→0).
fn intify(n: Num) -> i64 {
    match n {
        Num::I(i) => i,
        // Rust's float→int `as` implements exactly SQLite's saturation
        // rules (truncate toward zero, clamp to i64 range, NaN → 0).
        Num::R(r) => r as i64,
    }
}

/// `||` concatenation: NULL propagates; every non-NULL operand renders as
/// text and the result is always TEXT-class — even with blob operands
/// (verified: `x'01' || x'02'` comes back TEXT from the engine).
///
/// [NOTE(concat-lossy)] C1 models TEXT as UTF-8 `String`; blob bytes that
/// are not valid UTF-8 (e.g. `x'ff'`) are replaced per
/// `String::from_utf8_lossy` rather than preserved verbatim. Exact byte
/// preservation would require widening C1 or returning BLOB here (which the
/// engine does not do either); deferred until a consumer needs it.
fn concat(l: &Value, r: &Value) -> Value {
    if l.is_null() || r.is_null() {
        return Value::Null;
    }
    let mut bytes = render_as_text(l).into_bytes();
    bytes.extend_from_slice(render_as_text(r).as_bytes());
    Value::Text(String::from_utf8_lossy(&bytes).into_owned())
}

/// Renders one non-NULL operand the way SQLite coerces it for `||`.
fn render_as_text(value: &Value) -> String {
    match value {
        Value::Null => String::new(), // unreachable: handled by `concat`
        Value::Integer(i) => i.to_string(),
        Value::Real(r) => render_real(*r),
        Value::Text(s) => s.clone(),
        // Blobs contribute their raw bytes interpreted as text.
        Value::Blob(b) => String::from_utf8_lossy(b).into_owned(),
        // `Value` is `#[non_exhaustive]`; later C1 variants fall back to
        // Display until this renderer learns their spelling.
        _ => value.to_string(),
    }
}

/// Renders a REAL the way SQLite's float→text conversion does for text
/// coercion (concatenation, CAST — probed against the bundled engine,
/// B13): round-trip digits (shortest form that re-reads exactly, extended
/// to 17 significant digits when 15 do not round-trip — `1.0/3.0` renders
/// `0.33333333333333332`), fixed notation while the decimal exponent
/// stays in `[-4, 16]` (`1e16` → `10000000000000000.0`; exponent-17 values
/// go scientific, `1.2345678901234568e+17`), scientific `d[.ddd]e±XX`
/// with at least one fractional digit otherwise, infinities as
/// `"Inf"`/`"-Inf"`.
///
/// [NOTE(real-render)] Fidelity boundary (probed, recorded in
/// `docs/conformance.md`): digit generation here is Rust's shortest
/// round-trip form, which matches SQLite's dtoa whenever 15 digits or
/// fewer round-trip but not for the 17-digit extension cases (SQLite
/// prints the exact extended decimal, e.g. `4.9406564584124654e-324`
/// for the smallest denormal); reproducing those exactly needs a port of
/// SQLite's progressive digit extension, owned by later oracle work.
fn render_real(r: f64) -> String {
    if r.is_nan() {
        return "NaN".to_string(); // SQLite never produces NaN; defensive
    }
    if r.is_infinite() {
        return if r > 0.0 { "Inf" } else { "-Inf" }.to_string();
    }
    // Rust's `{:e}` gives shortest round-trip digits: "2e0", "2.5e0",
    // "1e-1", "9.223372036854776e18".
    let rendered = format!("{r:e}");
    let (mantissa, exp) = rendered.split_once('e').expect("`{:e}` always has `e`");
    let exp: i32 = exp.parse().expect("`{:e}` exponent is an integer");
    let negative = mantissa.starts_with('-');
    let digits: String = mantissa.chars().filter(|c| c.is_ascii_digit()).collect();

    // Probed fixed/scientific cutoff (B13): SQLite keeps fixed notation
    // through decimal exponent 16 (`1e15`/`1e16` probe fixed,
    // `1.2345678901234568e+17` probe scientific) and never below -4
    // (`1.0e-05`, `1.0e-14` probe scientific, `0.0001` fixed).
    if (-4..=16).contains(&exp) {
        // Fixed notation: place the point after exp+1 digits.
        let point = exp + 1;
        let mut out = String::new();
        if negative {
            out.push('-');
        }
        if point <= 0 {
            out.push_str("0.");
            out.push_str(&"0".repeat((-point) as usize));
            out.push_str(&digits);
        } else if (point as usize) >= digits.len() {
            out.push_str(&digits);
            out.push_str(&"0".repeat(point as usize - digits.len()));
            out.push_str(".0");
        } else {
            out.push_str(&digits[..point as usize]);
            out.push('.');
            out.push_str(&digits[point as usize..]);
        }
        out
    } else {
        // Scientific: "1.0e+20" shape — mantissa keeps a fraction, exponent
        // signed and at least two digits (printf %g conventions).
        let sign = if negative { "-" } else { "" };
        let mantissa_out = if digits.len() == 1 {
            format!("{digits}.0")
        } else {
            format!("{}.{}", &digits[..1], &digits[1..])
        };
        format!("{sign}{mantissa_out}e{exp:+03}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::{BinaryOperator, Expr, UnaryOperator};
    use atlas_storage::engine::RowBatch;
    use atlas_storage::value::Affinity;

    fn col(name: &str) -> Column {
        Column {
            name: name.to_owned(),
            decl_type: String::new(),
            affinity: Affinity::Blob,
            not_null: false,
            primary_key: false,
            default_sql: None,
        }
    }

    /// Compiles `expr` against a schema of `columns` (no relations) and
    /// evaluates it over the single given row.
    fn eval_one(expr: &Expr, row: &[Value], columns: &[Column]) -> Value {
        let ctx = InputSchema {
            columns,
            relations: &[],
        };
        let compiled = CompiledExpr::compile(expr, &ctx).unwrap();
        compiled
            .eval_batch(&RowBatch {
                rows: vec![row.to_vec()],
            })
            .unwrap()
            .remove(0)
    }

    fn lit(v: Value) -> Expr {
        Expr::Literal(v)
    }

    fn bin(op: BinaryOperator, l: Expr, r: Expr) -> Expr {
        Expr::BinaryOp {
            op,
            lhs: Box::new(l),
            rhs: Box::new(r),
        }
    }

    fn not(e: Expr) -> Expr {
        Expr::UnaryOp {
            op: UnaryOperator::Not,
            expr: Box::new(e),
        }
    }

    fn neg(e: Expr) -> Expr {
        Expr::UnaryOp {
            op: UnaryOperator::Neg,
            expr: Box::new(e),
        }
    }

    fn text(s: &str) -> Expr {
        lit(Value::Text(s.to_owned()))
    }

    #[test]
    fn three_valued_logic_matches_sqlite_tables() {
        // Operands as expressions; NULL participates via literals.
        let t = || lit(Value::Integer(1));
        let f = || lit(Value::Integer(0));
        let n = || lit(Value::Null);

        // AND table (lhs, rhs, expected).
        for (l, r, expected) in [
            (t(), t(), Value::Integer(1)),
            (t(), n(), Value::Null),
            (n(), t(), Value::Null),
            (n(), n(), Value::Null),
            (f(), f(), Value::Integer(0)),
            (f(), n(), Value::Integer(0)), // FALSE AND unknown = FALSE
            (n(), f(), Value::Integer(0)),
        ] {
            assert_eq!(
                eval_one(&bin(BinaryOperator::And, l, r), &[], &[]),
                expected,
                "AND"
            );
        }
        // OR table.
        for (l, r, expected) in [
            (t(), t(), Value::Integer(1)),
            (t(), n(), Value::Integer(1)), // TRUE OR unknown = TRUE
            (n(), t(), Value::Integer(1)),
            (n(), n(), Value::Null),
            (f(), f(), Value::Integer(0)),
            (f(), n(), Value::Null),
            (n(), f(), Value::Null),
        ] {
            assert_eq!(
                eval_one(&bin(BinaryOperator::Or, l, r), &[], &[]),
                expected,
                "OR"
            );
        }
        // NOT: NOT unknown = unknown; truthiness is numeric-context
        // ('abc' → 0 → true-of-NOT, '-1' → truthy, '0.0' → falsy).
        for (operand, expected) in [
            (t(), Value::Integer(0)),
            (f(), Value::Integer(1)),
            (n(), Value::Null),
            (text("abc"), Value::Integer(1)),
            (text("-1"), Value::Integer(0)),
            (text("0.0"), Value::Integer(1)),
            (lit(Value::Blob(vec![0])), Value::Integer(1)),
            (lit(Value::Real(2.5)), Value::Integer(0)),
        ] {
            assert_eq!(eval_one(&not(operand), &[], &[]), expected, "NOT");
        }
    }

    #[test]
    fn comparisons_follow_storage_class_ordering() {
        let cases: Vec<(Expr, BinaryOperator, Expr, Value)> = vec![
            // NULL < numbers < text < blob; any comparison with NULL is NULL.
            (
                lit(Value::Null),
                BinaryOperator::Lt,
                lit(Value::Integer(1)),
                Value::Null,
            ),
            (
                lit(Value::Null),
                BinaryOperator::Eq,
                lit(Value::Null),
                Value::Null,
            ),
            // Numbers < text: 'z' > 100.
            (
                text("z"),
                BinaryOperator::Gt,
                lit(Value::Integer(100)),
                Value::Integer(1),
            ),
            // Text < blob: 'a' < x'ff'.
            (
                text("a"),
                BinaryOperator::Lt,
                lit(Value::Blob(vec![0xff])),
                Value::Integer(1),
            ),
            // Cross-class equality never coerces: 1 = '1' → false.
            (
                lit(Value::Integer(1)),
                BinaryOperator::Eq,
                text("1"),
                Value::Integer(0),
            ),
            // Numbers compare numerically across classes: 3 = 3.0.
            (
                lit(Value::Integer(3)),
                BinaryOperator::Eq,
                lit(Value::Real(3.0)),
                Value::Integer(1),
            ),
            // Text compares by memcmp (BINARY collation): 'B' < 'a', and a
            // longer string sorts after its prefix ('ab' < 'abc').
            (text("B"), BinaryOperator::Lt, text("a"), Value::Integer(1)),
            (
                text("ab"),
                BinaryOperator::Lt,
                text("abc"),
                Value::Integer(1),
            ),
            // Blobs compare by memcmp: x'00' < x'0000'.
            (
                lit(Value::Blob(vec![0])),
                BinaryOperator::Lt,
                lit(Value::Blob(vec![0, 0])),
                Value::Integer(1),
            ),
        ];
        for (l, op, r, expected) in cases {
            assert_eq!(
                eval_one(&bin(op, l.clone(), r.clone()), &[], &[]),
                expected,
                "{l:?} {op:?} {r:?}"
            );
        }
    }

    #[test]
    fn int_vs_real_comparison_is_exact_past_53_bits() {
        // Pinned against the bundled engine; naive `as f64` casts get the
        // first two wrong.
        let cases = [
            (
                9_007_199_254_740_993_i64,
                9_007_199_254_740_992.0_f64,
                false,
            ), // equal!
            (
                9_223_372_036_854_775_806_i64,
                9_223_372_036_854_775_808.0,
                true,
            ),
            (i64::MIN, -9_223_372_036_854_775_808.0, false), // equal!
            (0, 0.5, true),
            (1, 0.5, false),
        ];
        for (i, r, lt) in cases {
            let got = eval_one(
                &bin(
                    BinaryOperator::Lt,
                    lit(Value::Integer(i)),
                    lit(Value::Real(r)),
                ),
                &[],
                &[],
            );
            assert_eq!(got, Value::Integer(i64::from(lt)), "{i} < {r}");
        }
    }

    #[test]
    fn division_truncates_and_nulls_on_zero_divisors() {
        let div =
            |l: Value, r: Value| eval_one(&bin(BinaryOperator::Div, lit(l), lit(r)), &[], &[]);
        assert_eq!(div(Value::Integer(7), Value::Integer(2)), Value::Integer(3));
        assert_eq!(
            div(Value::Integer(-7), Value::Integer(2)),
            Value::Integer(-3)
        );
        assert_eq!(
            div(Value::Integer(-7), Value::Integer(-2)),
            Value::Integer(3)
        );
        // Division by zero is NULL for every operand mix
        // (https://sqlite.org/lang_expr.html#binaryops).
        assert_eq!(div(Value::Integer(1), Value::Integer(0)), Value::Null);
        assert_eq!(div(Value::Real(1.0), Value::Real(0.0)), Value::Null);
        assert_eq!(div(Value::Real(0.0), Value::Real(0.0)), Value::Null);
        assert_eq!(
            div(Value::Real(-7.5), Value::Integer(2)),
            Value::Real(-3.75)
        );
    }

    #[test]
    fn integer_overflow_promotes_to_real_per_engine_oracle() {
        let two_pow_63 = 9_223_372_036_854_775_808.0_f64;
        let run =
            |op: BinaryOperator, l: Value, r: Value| eval_one(&bin(op, lit(l), lit(r)), &[], &[]);
        // Controller ruling B9: overflow promotes to REAL (bundled-engine
        // behavior), superseding the brief's pre-3.47 "overflow errors".
        assert_eq!(
            run(
                BinaryOperator::Add,
                Value::Integer(i64::MAX),
                Value::Integer(1)
            ),
            Value::Real(two_pow_63)
        );
        assert_eq!(
            run(
                BinaryOperator::Sub,
                Value::Integer(i64::MIN),
                Value::Integer(1)
            ),
            Value::Real(-two_pow_63)
        );
        assert_eq!(
            run(
                BinaryOperator::Mul,
                Value::Integer(i64::MAX),
                Value::Integer(2)
            ),
            Value::Real(18_446_744_073_709_551_616.0)
        );
        assert_eq!(
            run(
                BinaryOperator::Div,
                Value::Integer(i64::MIN),
                Value::Integer(-1)
            ),
            Value::Real(two_pow_63)
        );
        // Unary negation of MIN promotes likewise (engine probe:
        // typeof(-(-9223372036854775808)) == real).
        assert_eq!(
            eval_one(&neg(lit(Value::Integer(i64::MIN))), &[], &[]),
            Value::Real(two_pow_63)
        );
        // Float overflow stays silent ±Inf, like the engine.
        assert_eq!(
            run(BinaryOperator::Mul, Value::Real(1e300), Value::Real(1e300)),
            Value::Real(f64::INFINITY)
        );
        // Mixed INTEGER/REAL runs in floating point: 2.5 + 1 = 3.5 REAL.
        assert_eq!(
            run(BinaryOperator::Add, Value::Real(2.5), Value::Integer(1)),
            Value::Real(3.5)
        );
    }

    #[test]
    fn nan_arithmetic_results_normalize_to_null_like_sqlite() {
        let run =
            |op: BinaryOperator, l: Value, r: Value| eval_one(&bin(op, lit(l), lit(r)), &[], &[]);
        // Float overflow keeps ±Inf (see the overflow test above)...
        assert_eq!(
            run(BinaryOperator::Mul, Value::Real(1e308), Value::Real(10.0)),
            Value::Real(f64::INFINITY)
        );
        // ...but SQLite has no NaN: Inf - Inf and 0 * Inf surface as NULL
        // (probe-verified against the engine:
        // SELECT (1e308*10) - (1e308*10) IS NULL → 1).
        assert_eq!(
            run(
                BinaryOperator::Sub,
                Value::Real(f64::INFINITY),
                Value::Real(f64::INFINITY)
            ),
            Value::Null
        );
        assert_eq!(
            run(
                BinaryOperator::Mul,
                Value::Real(0.0),
                Value::Real(f64::INFINITY)
            ),
            Value::Null
        );
        // A stray NaN compares like NULL — the comparison itself is NULL
        // on every operator (previously inconsistent across numeric paths).
        for op in [
            BinaryOperator::Eq,
            BinaryOperator::NotEq,
            BinaryOperator::Lt,
            BinaryOperator::Gt,
        ] {
            assert_eq!(
                run(op, Value::Integer(1), Value::Real(f64::NAN)),
                Value::Null
            );
            assert_eq!(
                run(op, Value::Real(f64::NAN), Value::Real(1.0)),
                Value::Null
            );
        }
        // Truthiness treats NaN as unknown too: NOT NaN is NULL, so WHERE
        // masks drop such rows instead of keeping them.
        assert_eq!(
            eval_one(&not(lit(Value::Real(f64::NAN))), &[], &[]),
            Value::Null
        );
    }

    #[test]
    fn modulo_intifies_operands_and_nulls_on_zero() {
        let m = |l: Value, r: Value| eval_one(&bin(BinaryOperator::Mod, lit(l), lit(r)), &[], &[]);
        // Integer modulo truncates toward zero (sign follows dividend).
        assert_eq!(m(Value::Integer(7), Value::Integer(3)), Value::Integer(1));
        assert_eq!(m(Value::Integer(7), Value::Integer(-2)), Value::Integer(1));
        assert_eq!(m(Value::Integer(-7), Value::Integer(2)), Value::Integer(-1));
        // C leaves MIN % -1 undefined; SQLite defines it as 0 (verified).
        assert_eq!(
            m(Value::Integer(i64::MIN), Value::Integer(-1)),
            Value::Integer(0)
        );
        // REAL operands intify first but surface a REAL result class.
        assert_eq!(m(Value::Real(7.5), Value::Integer(2)), Value::Real(1.0));
        assert_eq!(m(Value::Real(-7.5), Value::Real(-2.0)), Value::Real(-1.0));
        assert_eq!(m(Value::Integer(5), Value::Real(2.0)), Value::Real(1.0));
        // Saturation on intification: 1e20 → i64::MAX; MAX % 3 = 1.
        assert_eq!(m(Value::Real(1e20), Value::Integer(3)), Value::Real(1.0));
        // Zero divisor is NULL before intification...
        assert_eq!(m(Value::Integer(7), Value::Integer(0)), Value::Null);
        assert_eq!(m(Value::Real(7.5), Value::Real(0.0)), Value::Null);
        // ...and after (0.5 intifies to 0).
        assert_eq!(m(Value::Integer(7), Value::Real(0.5)), Value::Null);
    }

    #[test]
    fn text_and_blob_operands_coerce_in_arithmetic() {
        // Pinned against the bundled engine via query_sql probes.
        let tv = |s: &str| Value::Text(s.to_owned());
        let add1 = |v: Value| {
            eval_one(
                &bin(BinaryOperator::Add, lit(v), lit(Value::Integer(1))),
                &[],
                &[],
            )
        };
        assert_eq!(add1(tv("abc")), Value::Integer(1)); // no number → 0
        assert_eq!(add1(tv("12abc")), Value::Integer(13)); // longest prefix
        assert_eq!(add1(tv(" 42xyz")), Value::Integer(43)); // leading ws ok
        assert_eq!(add1(tv(".5")), Value::Real(1.5));
        assert_eq!(add1(tv("5.")), Value::Real(6.0));
        assert_eq!(add1(tv("+3")), Value::Integer(4));
        assert_eq!(add1(tv("1e3")), Value::Real(1001.0));
        assert_eq!(add1(tv("  +12.5e-1")), Value::Real(2.25));
        assert_eq!(add1(tv("")), Value::Integer(1));
        assert_eq!(add1(Value::Blob(vec![0x31])), Value::Integer(1)); // blob → 0
    }

    #[test]
    fn concat_renders_operands_and_propagates_null() {
        let s = |v: &str| Value::Text(v.to_owned());
        let cc =
            |l: Value, r: Value| eval_one(&bin(BinaryOperator::Concat, lit(l), lit(r)), &[], &[]);
        assert_eq!(cc(s("a"), s("b")), s("ab"));
        assert_eq!(cc(Value::Null, s("x")), Value::Null);
        assert_eq!(cc(s("x"), Value::Null), Value::Null);
        assert_eq!(cc(Value::Integer(1), Value::Null), Value::Null);
        assert_eq!(cc(s("a"), Value::Integer(1)), s("a1"));
        assert_eq!(cc(Value::Real(2.0), s("")), s("2.0"));
        assert_eq!(cc(Value::Real(0.1), s("")), s("0.1"));
        assert_eq!(cc(Value::Real(-2.5), s("")), s("-2.5"));
        assert_eq!(cc(Value::Real(1e20), s("")), s("1.0e+20"));
        // Blob operands contribute raw bytes; result stays TEXT-class
        // (verified against the engine for valid UTF-8 byte content;
        // invalid bytes go through lossy replacement per NOTE(concat-lossy)).
        assert_eq!(
            cc(Value::Blob(vec![0x01]), Value::Blob(vec![0x02])),
            s("\u{1}\u{2}")
        );
        assert_eq!(
            cc(Value::Integer(1), Value::Blob(vec![0xff])),
            s("1\u{fffd}")
        );
    }

    /// B13 float→text pins (probed against the bundled SQLite 3.53.2 via
    /// `SELECT ?1 || ''`): the fixed/scientific cutoff runs through decimal
    /// exponent 16, and integral reals keep `.0`. Digit generation is
    /// Rust's shortest round-trip form; the 17-significant-digit extension
    /// SQLite uses for non-terminating fractions (`1.0/3.0` →
    /// `0.33333333333333332`) is the recorded fidelity boundary in
    /// `docs/conformance.md`.
    #[test]
    fn render_real_matches_sqlite_text_conversion_pinned() {
        let r = |v: f64| render_real(v);
        // Integral reals — fixed, always `.0`.
        assert_eq!(r(2.0), "2.0");
        assert_eq!(r(100.0), "100.0");
        assert_eq!(r(1234567.0), "1234567.0");
        assert_eq!(r(999999999999999.0), "999999999999999.0");
        assert_eq!(r(1e15), "1000000000000000.0");
        assert_eq!(r(1e16), "10000000000000000.0");
        // Fractional — fixed while exponent ≥ -4.
        assert_eq!(r(0.1), "0.1");
        assert_eq!(r(0.5), "0.5");
        assert_eq!(r(-2.5), "-2.5");
        assert_eq!(r(0.0001), "0.0001");
        assert_eq!(r(0.00012345678901234567), "0.00012345678901234567");
        assert_eq!(r(123456789012.34567), "123456789012.34567");
        // Scientific below -4 and above 16.
        assert_eq!(r(1e-5), "1.0e-05");
        assert_eq!(r(1e-14), "1.0e-14");
        assert_eq!(r(1e20), "1.0e+20");
        assert_eq!(r(1e21), "1.0e+21");
        assert_eq!(r(1.2345678901234568e17), "1.2345678901234568e+17");
        assert_eq!(r(1.7976931348623157e308), "1.7976931348623157e+308");
        // Boundary straddle: exponent-16 values with digits still fixed.
        assert_eq!(r(1234567890123456.0), "1234567890123456.0");
        // Fidelity boundary (documented): Rust prints the 16-digit shortest
        // form; SQLite extends to the exact 17-digit decimal.
        assert_eq!(r(1.0 / 3.0), "0.3333333333333333");
    }

    #[test]
    fn column_resolution_rules() {
        let columns = vec![col("A"), col("b")];
        let relations_owned = ["t".to_owned(), "u".to_owned()];
        let relations: Vec<&str> = relations_owned.iter().map(String::as_str).collect();
        let ctx = InputSchema {
            columns: &columns,
            relations: &relations,
        };
        let resolve = |table: Option<&str>, name: &str| -> Result<usize> {
            match CompiledExpr::compile(
                &Expr::ColumnRef {
                    table: table.map(str::to_owned),
                    name: name.to_owned(),
                },
                &ctx,
            )?
            .root
            {
                Node::Column(i) => Ok(i),
                _ => panic!("expected column node"),
            }
        };
        // Case-insensitive bare lookup.
        assert_eq!(resolve(None, "a").unwrap(), 0);
        assert_eq!(resolve(None, "B").unwrap(), 1);
        // Either relation qualifies.
        assert_eq!(resolve(Some("T"), "a").unwrap(), 0);
        assert_eq!(resolve(Some("u"), "b").unwrap(), 1);
        // Unknown qualifier / unknown name.
        assert!(matches!(
            resolve(Some("other"), "a"),
            Err(Error::UndefinedColumn(_))
        ));
        assert!(matches!(
            resolve(None, "zzz"),
            Err(Error::UndefinedColumn(_))
        ));
        // INSERT VALUES context: nothing resolves.
        assert!(
            CompiledExpr::compile(
                &Expr::ColumnRef {
                    table: None,
                    name: "a".to_owned(),
                },
                &InputSchema::EMPTY,
            )
            .is_err()
        );
    }

    #[test]
    fn eval_mask_keeps_truthy_rows_only() {
        let columns = vec![col("a")];
        let expr = CompiledExpr::compile(
            &Expr::ColumnRef {
                table: None,
                name: "a".to_owned(),
            },
            &InputSchema {
                columns: &columns,
                relations: &[],
            },
        )
        .unwrap();
        let batch = RowBatch {
            rows: vec![
                vec![Value::Integer(5)],
                vec![Value::Integer(0)],
                vec![Value::Null],
                vec![Value::Integer(-1)],
                vec![Value::Text("abc".to_owned())],
            ],
        };
        assert_eq!(
            expr.eval_mask(&batch).unwrap(),
            vec![true, false, false, true, false]
        );
        // Batch-grain eval mirrors row order one value per row.
        assert_eq!(
            expr.eval_batch(&batch).unwrap(),
            vec![
                Value::Integer(5),
                Value::Integer(0),
                Value::Null,
                Value::Integer(-1),
                Value::Text("abc".to_owned()),
            ]
        );
    }

    #[test]
    fn eval_const_runs_literal_trees_without_a_row() {
        let expr = bin(
            BinaryOperator::Add,
            lit(Value::Integer(1)),
            lit(Value::Integer(2)),
        );
        let ctx = InputSchema::EMPTY;
        let compiled = CompiledExpr::compile(&expr, &ctx).unwrap();
        assert_eq!(compiled.eval_const().unwrap(), Value::Integer(3));
    }
}
