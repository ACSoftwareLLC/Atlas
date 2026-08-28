//! Statement execution glue (milestone steps 2.8 / 2.9, batch B9).
//!
//! [`execute`] is the single entry point from a parsed [`Statement`] to an
//! outcome: DDL and DML become engine-trait calls; `SELECT` plans the
//! trivial chain — sequential scan ([`ScanExec`] over
//! [`Engine::scan`]) → filter → projection —
//! and drains it to a materialized [`ResultSet`]. The operators themselves
//! are sync pull sources per [ADR-0010](
//! ../../../docs/adr/0010-executor-concurrency-model.md); per [ADR-0006](
//! ../../../docs/adr/0006-query-execution-boundary.md) this in-process path
//! *is* the Atlas-executor route for managed tables in milestone 2 (the
//! server routes SELECTs through it; the passthrough fast path remains
//! future work, owned by milestone 3).
//!
//! # Database addressing
//!
//! Statements in the v0.1 subset carry unqualified table names, while every
//! engine call addresses a logical database; [`execute`] targets
//! [`DEFAULT_DATABASE`] and [`execute_in`] accepts an explicit one.
//!
//! Milestone: 2.8, 2.9 (batch B9).

use atlas_storage::engine::{Column, Engine, InputRow, RowSource, TableSchema};
use atlas_storage::value::{Affinity, Value};

use crate::ast::{ColumnDef, Expr, SelectItem, Statement, TableRef};
use crate::error::{Error, Result};
use crate::eval::{CompiledExpr, InputSchema};
use crate::executor::{FilterExec, ProjectExec, ProjectItem, ScanExec};

/// Database used by [`execute`] when no explicit database is given —
/// SQLite's conventional default schema name.
pub const DEFAULT_DATABASE: &str = "main";

/// Outcome of executing one statement.
#[derive(Debug, Clone, PartialEq)]
pub enum ExecOut {
    /// A `CREATE TABLE` completed (including `IF NOT EXISTS` no-ops).
    Created,
    /// An `INSERT` committed; carries the inserted row count as reported by
    /// the engine (durable before this returns, per the storage half of
    /// milestone step 2.14) plus SQLite's `last_insert_rowid()` for the
    /// final inserted row (milestone 3.11 preview, B13).
    Inserted {
        /// Number of rows the engine committed.
        rows: usize,
        /// Rowid of the last row this INSERT assigned (explicit or
        /// autoassigned); 0 when the backend tracks none.
        last_rowid: i64,
    },
    /// A `SELECT` drained into a materialized result.
    Rows(ResultSet),
}

/// Materialized query result: output columns plus rows in that order.
///
/// Mirrors the shape of the engine trait's passthrough result; column
/// metadata follows SQLite conventions (declared type present for direct
/// column references, empty for computed expressions).
#[derive(Debug, Clone, PartialEq)]
pub struct ResultSet {
    /// Result columns in order.
    pub columns: Vec<Column>,
    /// Rows, each column-ordered per `columns`.
    pub rows: Vec<Vec<Value>>,
}

/// Executes `stmt` against [`DEFAULT_DATABASE`].
pub fn execute(engine: &mut dyn Engine, stmt: Statement) -> Result<ExecOut> {
    execute_in(engine, DEFAULT_DATABASE, stmt)
}

/// Executes `stmt` against logical `database`.
pub fn execute_in(engine: &mut dyn Engine, database: &str, stmt: Statement) -> Result<ExecOut> {
    match stmt {
        Statement::CreateTable {
            name,
            columns,
            if_not_exists,
        } => create_table(engine, database, &name, &columns, if_not_exists),
        Statement::Insert {
            table,
            columns,
            rows,
        } => insert(engine, database, &table, columns.as_deref(), &rows),
        Statement::Select {
            columns,
            from,
            where_,
        } => select(engine, database, columns, &from, where_.as_ref()),
    }
}

fn create_table(
    engine: &mut dyn Engine,
    database: &str,
    name: &str,
    defs: &[ColumnDef],
    if_not_exists: bool,
) -> Result<ExecOut> {
    let schema = table_schema(defs)?;
    match engine.create_table(database, name, &schema) {
        Ok(()) => Ok(ExecOut::Created),
        // CREATE TABLE IF NOT EXISTS tolerates an existing table, exactly
        // like SQLite (the statement is a success, not a no-op error).
        Err(atlas_storage::Error::DuplicateTable(_)) if if_not_exists => Ok(ExecOut::Created),
        Err(e) => Err(e.into()),
    }
}

/// Builds the engine [`TableSchema`] for parsed column definitions.
///
/// Composition seam extracted for batch B10's engine-first DDL (ADR-0009):
/// the server applies this schema to the engine *before* refreshing the
/// catalog projection, so both entry paths share one affinity/constraint
/// mapping and one `DEFAULT` policy.
///
/// Fails with [`Error::Unsupported`] when a `DEFAULT` expression is not a
/// constant (it references a column): defaults are evaluated once per
/// omitted-column at insert time against no input row, so a column
/// reference could never resolve — a clean rejection at CREATE TABLE beats
/// a per-insert failure (milestone 3.11 preview, B13).
pub fn table_schema(defs: &[ColumnDef]) -> Result<TableSchema> {
    for def in defs {
        if let Some(default) = &def.default
            && !is_constant_expr(default)
        {
            return Err(Error::Unsupported(format!(
                "column {} DEFAULT {} is not a constant expression; \
                 only literal and constant-expression defaults are supported",
                def.name,
                crate::ast::expr_sql(default)
            )));
        }
    }
    Ok(TableSchema {
        columns: defs.iter().map(engine_column).collect(),
    })
}

/// True when `expr` mentions no column reference (literal trees, unary
/// and binary operations over literals). This subset's only named operand
/// is [`Expr::ColumnRef`]; future name-carrying variants must join here.
fn is_constant_expr(expr: &Expr) -> bool {
    match expr {
        Expr::Literal(_) => true,
        Expr::ColumnRef { .. } => false,
        Expr::BinaryOp { lhs, rhs, .. } => is_constant_expr(lhs) && is_constant_expr(rhs),
        Expr::UnaryOp { expr, .. } => is_constant_expr(expr),
    }
}

/// Maps a parsed column definition onto the engine schema column; affinity
/// derives from the declared type via SQLite's table (empty declaration →
/// BLOB affinity). `DEFAULT` expressions are carried as canonical SQL text
/// (milestone 3.11 preview, B13): literal defaults ride bare; non-literal
/// constant expressions ride parenthesized (SQLite's DDL grammar only
/// accepts parenthesized expression defaults — probed against the bundled
/// engine: `DEFAULT 1+2` is a syntax error, `DEFAULT (1+2)` is not), and
/// the same text is what the executor re-evaluates for omitted columns.
fn engine_column(def: &ColumnDef) -> Column {
    let decl_type = def.decltype.clone().unwrap_or_default();
    let affinity = Affinity::from_decltype(&decl_type);
    let default_sql = def.default.as_ref().map(|expr| {
        let text = crate::ast::expr_sql(expr);
        match expr {
            Expr::Literal(_) => text,
            // Parenthesized expression default (SQLite DDL grammar).
            _ => format!("({text})"),
        }
    });
    Column {
        name: def.name.clone(),
        decl_type,
        affinity,
        not_null: def.not_null,
        primary_key: def.primary_key,
        default_sql,
    }
}

/// Evaluates persisted `DEFAULT` SQL text to a constant value (milestone
/// 3.11 preview, B13). Returns `None` for unparseable or non-constant
/// text — the caller leaves the column NULL in that case (matching
/// SQLite's tolerance of literal-only defaults in this subset).
fn eval_default_text(default_sql: &str) -> Option<Value> {
    let expr = crate::parser::parse_expr(default_sql).ok()?;
    let compiled = CompiledExpr::compile(&expr, &InputSchema::EMPTY).ok()?;
    compiled.eval_const().ok()
}

fn insert(
    engine: &mut dyn Engine,
    database: &str,
    table: &str,
    column_list: Option<&[String]>,
    value_rows: &[Vec<Expr>],
) -> Result<ExecOut> {
    // Peek the table schema through a throwaway scan: the engine trait has
    // no dedicated schema accessor in M2 (deliberate post-M2 follow-up),
    // and scans surface it from the authoritative partition file. Also
    // raises TableNotFound for unknown tables before any evaluation.
    let schema: Vec<Column> = engine.scan(database, table, None)?.schema().to_vec();

    // Target positions: identity for positional inserts, resolved names
    // otherwise; omitted columns receive NULL (see NOTE(defaults)).
    let target: Vec<usize> = match column_list {
        None => (0..schema.len()).collect(),
        Some(names) => {
            let mut seen: Vec<String> = Vec::with_capacity(names.len());
            names
                .iter()
                .map(|name| {
                    let hit = schema
                        .iter()
                        .position(|c| c.name.eq_ignore_ascii_case(name))
                        .ok_or_else(|| Error::UndefinedColumn(name.clone()))?;
                    let fold = name.to_ascii_lowercase();
                    if seen.contains(&fold) {
                        return Err(Error::Unsupported(format!(
                            "duplicate column name {name} in INSERT column list"
                        )));
                    }
                    seen.push(fold);
                    Ok(hit)
                })
                .collect::<Result<Vec<usize>>>()?
        }
    };

    let mut input_rows = Vec::with_capacity(value_rows.len());
    for row in value_rows {
        if row.len() != target.len() {
            return Err(Error::Other(format!(
                "table {table} has {} target columns but {} values were supplied",
                target.len(),
                row.len()
            )));
        }
        let mut values = vec![Value::Null; schema.len()];
        let mut supplied = vec![false; schema.len()];
        for (expr, &position) in row.iter().zip(&target) {
            // INSERT VALUES see no input row: only literals and constant
            // sub-expressions compile here (column refs are rejected at
            // resolution time, matching SQLite's "no such column").
            let value = CompiledExpr::compile(expr, &InputSchema::EMPTY)?.eval_const()?;
            // B10 coercion point: apply the target column's affinity per
            // SQLite's datatype3 rules before handing rows over. The
            // embedded SQLite engine re-applies store-time affinity
            // natively (application is idempotent); doing it here keeps
            // the contract explicit at the trait boundary for any
            // backend.
            values[position] = schema[position].affinity.apply(value);
            supplied[position] = true;
        }
        // Omitted columns take their DEFAULT when declared (milestone
        // 3.11 preview, B13): the default's SQL text is evaluated as a
        // constant expression — the same "evaluate at insert" rule
        // SQLite applies — with affinity coercion matching. Explicitly
        // supplied values (including explicit NULLs) are never touched;
        // SQLite distinguishes omitted from NULL.
        for (position, col) in schema.iter().enumerate() {
            if !supplied[position]
                && let Some(default_sql) = &col.default_sql
                && let Some(v) = eval_default_text(default_sql)
            {
                values[position] = col.affinity.apply(v);
            }
        }
        input_rows.push(InputRow {
            rowid: None,
            values,
        });
    }

    let count = engine.insert_batch(database, table, &input_rows)?;
    let last_rowid = engine.last_insert_rowid(database, table).unwrap_or(0);
    Ok(ExecOut::Inserted {
        rows: count,
        last_rowid,
    })
}

fn select(
    engine: &mut dyn Engine,
    database: &str,
    items: Vec<SelectItem>,
    from: &TableRef,
    where_: Option<&Expr>,
) -> Result<ExecOut> {
    let source = engine.scan(database, &from.name, None)?;
    let src_schema: Vec<Column> = source.schema().to_vec();

    // Qualifiers visible to column references. SQLite semantics: an alias
    // REPLACES the table name for the rest of the query — under
    // `FROM people AS u`, only `u.col` is addressable and `people.col`
    // fails resolution ("no such column"), so when an alias is present it
    // alone forms the relation list.
    let relations_owned: Vec<String> =
        vec![from.alias.clone().unwrap_or_else(|| from.name.clone())];
    let relation_refs: Vec<&str> = relations_owned.iter().map(String::as_str).collect();
    let ctx = InputSchema {
        columns: &src_schema,
        relations: &relation_refs,
    };

    // WHERE compiles first so unresolved references fail before any rows
    // flow. v0 evaluates the predicate executor-side; pushing it down into
    // the engine's Predicate vocabulary is a later optimization on the same
    // seam (ADR-0006 keeps both legal).
    let filter = match where_ {
        Some(expr) => Some(CompiledExpr::compile(expr, &ctx)?),
        None => None,
    };

    // Expand the SELECT list. Wildcards and bare column references pass
    // engine metadata through unchanged; other expressions produce
    // typeless columns named by their SQL text (SQLite names expression
    // results the same way when no alias is given).
    let mut plan_items: Vec<ProjectItem> = Vec::new();
    let mut out_schema: Vec<Column> = Vec::new();
    for item in items {
        match item {
            SelectItem::Wildcard => {
                for (index, col) in src_schema.iter().enumerate() {
                    plan_items.push(ProjectItem::Direct(index));
                    out_schema.push(col.clone());
                }
            }
            SelectItem::Expr { expr, alias } => {
                if let Expr::ColumnRef { table, name } = &expr {
                    let index = crate::eval::resolve_column(table.as_deref(), name, &ctx)?;
                    let mut col = src_schema[index].clone();
                    if let Some(alias) = alias {
                        col.name = alias;
                    }
                    plan_items.push(ProjectItem::Direct(index));
                    out_schema.push(col);
                } else {
                    // SQLite names unaliased expression results by their SQL
                    // text; render through SelectItem's printer (Expr itself
                    // has no standalone Display).
                    let label = alias.unwrap_or_else(|| {
                        SelectItem::Expr {
                            expr: expr.clone(),
                            alias: None,
                        }
                        .to_string()
                    });
                    let compiled = CompiledExpr::compile(&expr, &ctx)?;
                    plan_items.push(ProjectItem::Expr { expr: compiled });
                    out_schema.push(Column {
                        name: label,
                        decl_type: String::new(),
                        affinity: Affinity::Blob,
                        not_null: false,
                        primary_key: false,
                        default_sql: None,
                    });
                }
            }
        }
    }

    let scan = ScanExec::new(source);
    let filtered: Box<dyn RowSource> = match filter {
        Some(predicate) => Box::new(FilterExec::new(Box::new(scan), predicate)),
        None => Box::new(scan),
    };
    let mut project = ProjectExec::new(filtered, plan_items, out_schema)?;

    // Drain to a materialized result (v0 has no streaming consumer; chunked
    // streaming lands with the server wiring of ADR-0008).
    let mut rows = Vec::new();
    while let Some(batch) = project.next_batch()? {
        rows.extend(batch.rows);
    }
    Ok(ExecOut::Rows(ResultSet {
        columns: project.schema().to_vec(),
        rows,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_database_is_sqlite_conventional_main() {
        assert_eq!(DEFAULT_DATABASE, "main");
    }
}
