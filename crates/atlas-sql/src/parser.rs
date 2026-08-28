//! Recursive-descent parser for the Atlas SQL subset (SQLite dialect).
//!
//! Milestone 2.7, batch B4 (`docs/BATCHES.md`). Consumes the token stream
//! from [`crate::lexer`] and produces the contract-C3 [`crate::ast`].
//! Hand-written, no parser crates (controller ruling); std only.
//!
//! # Supported grammar
//!
//! ```text
//! statement   := create_table | insert | select
//! create      := CREATE [IF NOT EXISTS] TABLE name ( coldef [, coldef]* )
//! coldef      := name [type-words [(num [, num])]] [constraint]*
//! constraint  := PRIMARY KEY | NOT NULL | NULL | DEFAULT expr
//! insert      := INSERT INTO name [(col [, col]*)] VALUES row [, row]*
//! row         := ( expr [, expr]* )
//! select      := SELECT item [, item]* FROM name [[AS] alias] [WHERE expr]
//! item        := * | expr [[AS] alias]
//! ```
//!
//! Expressions follow SQLite precedence (`NOT` looser than comparisons;
//! `||` tighter than `*`); parentheses are pure grouping and desugared at
//! parse time (see `crate::ast` module docs).
//!
//! # Keyword leniency (documented limits)
//!
//! Keywords match case-insensitively on bare words. Following SQLite,
//! most keywords stay usable as bare identifiers (`key`, `value`,
//! `default`, … all work as column names); only a conservative structural
//! set ([`crate::lexer::is_reserved_keyword`]) is refused in identifier
//! position — quote those when they are meant as names.
//!
//! Recognized-but-unsupported constructs (table-level constraints,
//! `AUTOINCREMENT`, `DISTINCT`, function calls, `INSERT OR …`) fail with
//! [`Error::Unsupported`] so callers can distinguish "bad SQL" from "SQL we
//! do not take yet"; everything malformed fails with [`Error::Parse`]. Per
//! ADR-0006 this crate never evaluates anything.

use atlas_storage::value::Value;

use crate::ast::{BinaryOperator, ColumnDef, Expr, SelectItem, Statement, TableRef, UnaryOperator};
use crate::error::{Error, Result};
use crate::lexer::{Punct, Token, TokenKind, is_reserved_keyword, tokenize};

/// Parses exactly one SQL statement; input must end after it, optionally
/// followed by a single `;`. Trailing tokens are a parse error, as is an
/// empty input.
pub fn parse_statement(sql: &str) -> Result<Statement> {
    let tokens = tokenize(sql)?;
    let mut parser = Parser { tokens, idx: 0 };
    parser.statement()
}

/// Parses a standalone expression (used to re-parse persisted `DEFAULT`
/// SQL text back into an [`Expr`] at insert time; milestone 3.11 preview,
/// B13). The full text must be exactly one expression.
pub fn parse_expr(sql: &str) -> Result<crate::ast::Expr> {
    let tokens = tokenize(sql)?;
    let mut parser = Parser { tokens, idx: 0 };
    let expr = parser.expr()?;
    if !matches!(parser.cur_kind(), TokenKind::Eof) {
        return parser.parse_error("unexpected trailing input after expression");
    }
    Ok(expr)
}

struct Parser {
    tokens: Vec<Token>,
    idx: usize,
}

/// Words that open an unsupported column-constraint form.
const UNSUPPORTED_COLUMN_CONSTRAINTS: [&str; 7] = [
    "UNIQUE",
    "CHECK",
    "COLLATE",
    "CONSTRAINT",
    "FOREIGN",
    "REFERENCES",
    "GENERATED",
];

/// Words that terminate a declared-type word list.
const CONSTRAINT_STARTERS: [&str; 11] = [
    "PRIMARY",
    "NOT",
    "NULL",
    "DEFAULT",
    "UNIQUE",
    "CHECK",
    "COLLATE",
    "CONSTRAINT",
    "FOREIGN",
    "REFERENCES",
    "GENERATED",
];

impl Parser {
    // ---- token plumbing -------------------------------------------------

    fn cur(&self) -> &Token {
        &self.tokens[self.idx.min(self.tokens.len() - 1)]
    }

    fn cur_kind(&self) -> &TokenKind {
        &self.cur().kind
    }

    fn pos(&self) -> usize {
        self.cur().pos
    }

    fn advance(&mut self) -> Token {
        let token = self.cur().clone();
        if !matches!(token.kind, TokenKind::Eof) {
            self.idx += 1;
        }
        token
    }

    fn parse_error<T>(&self, msg: impl Into<String>) -> Result<T> {
        Err(Error::Parse {
            pos: self.pos(),
            msg: msg.into(),
        })
    }

    fn unsupported<T>(&self, what: impl Into<String>) -> Result<T> {
        Err(Error::Unsupported(what.into()))
    }

    fn at_punct(&self, punct: Punct) -> bool {
        matches!(self.cur_kind(), TokenKind::Punct(p) if *p == punct)
    }

    fn eat_punct(&mut self, punct: Punct) -> bool {
        if self.at_punct(punct) {
            self.advance();
            true
        } else {
            false
        }
    }

    fn expect_punct(&mut self, punct: Punct, what: &str) -> Result<()> {
        if self.eat_punct(punct) {
            Ok(())
        } else {
            self.parse_error(format!("expected {what}"))
        }
    }

    /// True when the current token is a *bare* word matching `keyword`
    /// case-insensitively (quoted words are never keywords).
    fn at_keyword(&self, keyword: &str) -> bool {
        matches!(
            self.cur_kind(),
            TokenKind::Ident { value, quoted: false } if value.eq_ignore_ascii_case(keyword)
        )
    }

    fn peek2_is_lparen(&self) -> bool {
        self.tokens
            .get(self.idx + 1)
            .is_some_and(|t| matches!(t.kind, TokenKind::Punct(Punct::LParen)))
    }

    fn eat_keyword(&mut self, keyword: &str) -> bool {
        if self.at_keyword(keyword) {
            self.advance();
            true
        } else {
            false
        }
    }

    fn expect_keyword(&mut self, keyword: &str) -> Result<()> {
        if self.eat_keyword(keyword) {
            Ok(())
        } else {
            self.parse_error(format!("expected keyword {keyword}"))
        }
    }

    // ---- identifiers ----------------------------------------------------

    /// Parses an identifier; bare words that are reserved keywords are
    /// rejected (quote them instead). Quoted words of any content pass.
    fn ident(&mut self) -> Result<String> {
        match self.cur_kind().clone() {
            TokenKind::Ident { value, quoted } => {
                if !quoted && is_reserved_keyword(&value) {
                    return self.parse_error(format!(
                        "keyword {value} cannot be used as an identifier here; quote it"
                    ));
                }
                self.advance();
                Ok(value)
            }
            _ => self.parse_error("expected identifier"),
        }
    }

    /// Parses the identifier after an explicit `AS`: SQLite accepts nearly
    /// any word there, including reserved ones, so leniency is safe — the
    /// alias slot is unambiguous.
    fn alias_after_as(&mut self) -> Result<String> {
        match self.cur_kind().clone() {
            TokenKind::Ident { value, .. } => {
                self.advance();
                Ok(value)
            }
            _ => self.parse_error("expected alias after AS"),
        }
    }

    /// Parses an optional `[AS] alias`.
    fn optional_alias(&mut self) -> Result<Option<String>> {
        if self.eat_keyword("AS") {
            Ok(Some(self.alias_after_as()?))
        } else if matches!(
            self.cur_kind(),
            TokenKind::Ident { value, quoted: false } if !is_reserved_keyword(value)
        ) {
            match self.cur_kind().clone() {
                TokenKind::Ident { value, .. } => {
                    self.advance();
                    Ok(Some(value))
                }
                _ => unreachable!("guarded above"),
            }
        } else {
            Ok(None)
        }
    }

    // ---- statements -----------------------------------------------------

    fn statement(&mut self) -> Result<Statement> {
        let stmt = match self.cur_kind().clone() {
            TokenKind::Ident {
                value,
                quoted: false,
            } => {
                if value.eq_ignore_ascii_case("CREATE") {
                    self.create_table()?
                } else if value.eq_ignore_ascii_case("INSERT") {
                    self.insert()?
                } else if value.eq_ignore_ascii_case("SELECT") {
                    self.select()?
                } else {
                    return self.parse_error("expected CREATE TABLE, INSERT, or SELECT");
                }
            }
            TokenKind::Eof => return self.parse_error("empty statement"),
            _ => return self.parse_error("expected a SQL statement"),
        };
        // One optional terminating semicolon, then end of input.
        self.eat_punct(Punct::Semi);
        if !matches!(self.cur_kind(), TokenKind::Eof) {
            return self.parse_error("unexpected trailing input after statement");
        }
        Ok(stmt)
    }

    fn create_table(&mut self) -> Result<Statement> {
        self.advance(); // CREATE
        // CREATE TABLE [IF NOT EXISTS] name (...) — note the IF NOT EXISTS
        // clause sits between TABLE and the name.
        match self.cur_kind().clone() {
            TokenKind::Ident {
                value,
                quoted: false,
            } if value.eq_ignore_ascii_case("TABLE") => {
                self.advance();
            }
            TokenKind::Ident {
                value,
                quoted: false,
            } if matches!(
                value.to_ascii_uppercase().as_str(),
                "INDEX" | "VIEW" | "TRIGGER" | "DATABASE" | "VIRTUAL"
            ) =>
            {
                return self.unsupported(format!("CREATE {}", value.to_ascii_uppercase()));
            }
            _ => return self.parse_error("expected TABLE after CREATE"),
        }
        let mut if_not_exists = false;
        if self.eat_keyword("IF") {
            self.expect_keyword("NOT")?;
            self.expect_keyword("EXISTS")?;
            if_not_exists = true;
        }
        let name = self.ident()?;
        self.expect_punct(Punct::LParen, "'(' to start the column list")?;
        // Table-level constraints (`PRIMARY KEY (…)`, `UNIQUE (…)`, …) are
        // recognized but land with later milestones.
        const TABLE_CONSTRAINT_STARTERS: [&str; 5] =
            ["PRIMARY", "UNIQUE", "CHECK", "FOREIGN", "CONSTRAINT"];
        if matches!(
            self.cur_kind(),
            TokenKind::Ident { value, quoted: false } if TABLE_CONSTRAINT_STARTERS
                .iter()
                .any(|kw| value.eq_ignore_ascii_case(kw))
        ) {
            let word = match self.cur_kind() {
                TokenKind::Ident { value, .. } => value.to_ascii_uppercase(),
                _ => unreachable!("guarded above"),
            };
            return self.unsupported(format!("{word} table constraint"));
        }
        let mut columns = vec![self.column_def()?];
        while self.eat_punct(Punct::Comma) {
            if matches!(
                self.cur_kind(),
                TokenKind::Ident { value, quoted: false } if TABLE_CONSTRAINT_STARTERS
                    .iter()
                    .any(|kw| value.eq_ignore_ascii_case(kw))
            ) {
                let word = match self.cur_kind() {
                    TokenKind::Ident { value, .. } => value.to_ascii_uppercase(),
                    _ => unreachable!("guarded above"),
                };
                return self.unsupported(format!("{word} table constraint"));
            }
            columns.push(self.column_def()?);
        }
        self.expect_punct(Punct::RParen, "')' to close the column list")?;
        Ok(Statement::CreateTable {
            name,
            columns,
            if_not_exists,
        })
    }

    fn column_def(&mut self) -> Result<ColumnDef> {
        let name = self.ident()?;
        let decltype = self.decltype()?;
        let mut def = ColumnDef {
            name,
            decltype,
            not_null: false,
            primary_key: false,
            default: None,
        };
        loop {
            if self.at_keyword("PRIMARY") {
                if def.primary_key {
                    return self.parse_error("PRIMARY KEY specified more than once");
                }
                self.advance();
                self.expect_keyword("KEY")?;
                def.primary_key = true;
                if self.at_keyword("AUTOINCREMENT") {
                    return self.unsupported("AUTOINCREMENT");
                }
            } else if self.at_keyword("NOT") {
                self.advance();
                self.expect_keyword("NULL")?;
                def.not_null = true;
            } else if self.eat_keyword("NULL") {
                // Explicitly nullable; a no-op we accept like SQLite.
            } else if self.eat_keyword("DEFAULT") {
                def.default = Some(self.expr()?);
            } else if matches!(
                self.cur_kind(),
                TokenKind::Ident { value, quoted: false } if UNSUPPORTED_COLUMN_CONSTRAINTS
                    .iter()
                    .any(|kw| value.eq_ignore_ascii_case(kw))
            ) {
                let word = match self.cur_kind() {
                    TokenKind::Ident { value, .. } => value.to_ascii_uppercase(),
                    _ => unreachable!("guarded above"),
                };
                return self.unsupported(format!("{word} column constraint"));
            } else {
                break;
            }
        }
        Ok(def)
    }

    /// Collects the declared type: one or more identifier words plus an
    /// optional parenthesized size/precision suffix, preserved as written
    /// (normalized spacing) for `Affinity::from_decltype`.
    fn decltype(&mut self) -> Result<Option<String>> {
        let mut words: Vec<String> = Vec::new();
        while let TokenKind::Ident { value, quoted } = self.cur_kind().clone() {
            let stop = !quoted
                && (is_reserved_keyword(&value)
                    || CONSTRAINT_STARTERS
                        .iter()
                        .any(|kw| value.eq_ignore_ascii_case(kw)));
            if stop {
                break;
            }
            words.push(value);
            self.advance();
        }
        if words.is_empty() {
            return Ok(None);
        }
        let mut text = words.join(" ");
        if self.eat_punct(Punct::LParen) {
            text.push('(');
            loop {
                let negative = self.eat_punct(Punct::Minus);
                match self.cur_kind() {
                    TokenKind::Number { text: num, is_hex } if !*is_hex => {
                        if negative {
                            text.push('-');
                        }
                        text.push_str(num);
                        self.advance();
                    }
                    _ => return self.parse_error("expected number in type arguments"),
                }
                if self.eat_punct(Punct::Comma) {
                    text.push_str(", ");
                } else {
                    break;
                }
            }
            self.expect_punct(Punct::RParen, "')' to close the type arguments")?;
            text.push(')');
        }
        Ok(Some(text))
    }

    fn insert(&mut self) -> Result<Statement> {
        self.advance(); // INSERT
        if self.at_keyword("OR") {
            return self.unsupported("INSERT conflict clause");
        }
        self.expect_keyword("INTO")?;
        let table = self.ident()?;
        let columns = if self.eat_punct(Punct::LParen) {
            let mut cols = vec![self.ident()?];
            while self.eat_punct(Punct::Comma) {
                cols.push(self.ident()?);
            }
            self.expect_punct(Punct::RParen, "')' to close the column list")?;
            Some(cols)
        } else {
            None
        };
        if self.at_keyword("SELECT") || self.at_keyword("WITH") {
            return self.unsupported("INSERT … SELECT");
        }
        self.expect_keyword("VALUES")?;
        let mut rows = Vec::new();
        loop {
            self.expect_punct(Punct::LParen, "'(' to start a values row")?;
            let mut row = vec![self.expr()?];
            while self.eat_punct(Punct::Comma) {
                row.push(self.expr()?);
            }
            self.expect_punct(Punct::RParen, "')' to close a values row")?;
            rows.push(row);
            if !self.eat_punct(Punct::Comma) {
                break;
            }
        }
        Ok(Statement::Insert {
            table,
            columns,
            rows,
        })
    }

    fn select(&mut self) -> Result<Statement> {
        self.advance(); // SELECT
        if self.at_keyword("DISTINCT") {
            return self.unsupported("SELECT DISTINCT");
        }
        self.eat_keyword("ALL");
        let mut items = Vec::new();
        loop {
            if self.eat_punct(Punct::Star) {
                items.push(SelectItem::Wildcard);
            } else {
                let expr = self.expr()?;
                let alias = self.optional_alias()?;
                items.push(SelectItem::Expr { expr, alias });
            }
            if !self.eat_punct(Punct::Comma) {
                break;
            }
        }
        self.expect_keyword("FROM")?;
        let name = self.ident()?;
        let alias = self.optional_alias()?;
        let where_ = if self.eat_keyword("WHERE") {
            Some(self.expr()?)
        } else {
            None
        };
        // Better diagnostics than "trailing input" for clauses that land
        // with later milestones.
        if matches!(
            self.cur_kind(),
            TokenKind::Ident { value, quoted: false } if matches!(
                value.to_ascii_uppercase().as_str(),
                "GROUP" | "ORDER" | "LIMIT" | "HAVING" | "OFFSET" | "WINDOW"
            )
        ) {
            let word = match self.cur_kind() {
                TokenKind::Ident { value, .. } => value.to_ascii_uppercase(),
                _ => unreachable!("guarded above"),
            };
            return self.unsupported(format!("{word} clause"));
        }
        Ok(Statement::Select {
            columns: items,
            from: TableRef { name, alias },
            where_,
        })
    }

    // ---- expressions ----------------------------------------------------
    //
    // Precedence ladder, loosest at the top, mirroring SQLite
    // (https://sqlite.org/lang_expr.html):
    //   OR           (loosest)
    //   AND
    //   NOT
    //   comparisons  = != < <= > >=
    //   additive     + -
    //   multiplicative * / %
    //   concat       ||
    //   unary - +    atoms (tightest)

    fn expr(&mut self) -> Result<Expr> {
        let mut lhs = self.and_expr()?;
        while self.eat_keyword("OR") {
            let rhs = self.and_expr()?;
            lhs = Expr::BinaryOp {
                op: BinaryOperator::Or,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    fn and_expr(&mut self) -> Result<Expr> {
        let mut lhs = self.not_expr()?;
        while self.eat_keyword("AND") {
            let rhs = self.not_expr()?;
            lhs = Expr::BinaryOp {
                op: BinaryOperator::And,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    fn not_expr(&mut self) -> Result<Expr> {
        if self.eat_keyword("NOT") {
            let inner = self.not_expr()?;
            Ok(Expr::UnaryOp {
                op: UnaryOperator::Not,
                expr: Box::new(inner),
            })
        } else {
            self.comparison()
        }
    }

    fn comparison(&mut self) -> Result<Expr> {
        let mut lhs = self.additive()?;
        loop {
            let op = match self.cur_kind() {
                TokenKind::Punct(Punct::Eq) => BinaryOperator::Eq,
                TokenKind::Punct(Punct::NotEq) => BinaryOperator::NotEq,
                TokenKind::Punct(Punct::Lt) => BinaryOperator::Lt,
                TokenKind::Punct(Punct::LtEq) => BinaryOperator::LtEq,
                TokenKind::Punct(Punct::Gt) => BinaryOperator::Gt,
                TokenKind::Punct(Punct::GtEq) => BinaryOperator::GtEq,
                _ => break,
            };
            self.advance();
            let rhs = self.additive()?;
            lhs = Expr::BinaryOp {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    fn additive(&mut self) -> Result<Expr> {
        let mut lhs = self.multiplicative()?;
        loop {
            let op = match self.cur_kind() {
                TokenKind::Punct(Punct::Plus) => BinaryOperator::Add,
                TokenKind::Punct(Punct::Minus) => BinaryOperator::Sub,
                _ => break,
            };
            self.advance();
            let rhs = self.multiplicative()?;
            lhs = Expr::BinaryOp {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    fn multiplicative(&mut self) -> Result<Expr> {
        let mut lhs = self.concat()?;
        loop {
            let op = match self.cur_kind() {
                TokenKind::Punct(Punct::Star) => BinaryOperator::Mul,
                TokenKind::Punct(Punct::Slash) => BinaryOperator::Div,
                TokenKind::Punct(Punct::Percent) => BinaryOperator::Mod,
                _ => break,
            };
            self.advance();
            let rhs = self.concat()?;
            lhs = Expr::BinaryOp {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    fn concat(&mut self) -> Result<Expr> {
        let mut lhs = self.unary()?;
        while self.eat_punct(Punct::Concat) {
            let rhs = self.unary()?;
            lhs = Expr::BinaryOp {
                op: BinaryOperator::Concat,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    fn unary(&mut self) -> Result<Expr> {
        if self.eat_punct(Punct::Minus) {
            let inner = self.unary()?;
            return Ok(Expr::UnaryOp {
                op: UnaryOperator::Neg,
                expr: Box::new(inner),
            });
        }
        if self.eat_punct(Punct::Plus) {
            // Unary plus is the identity; keep the operand unwrapped.
            return self.unary();
        }
        self.primary()
    }

    fn primary(&mut self) -> Result<Expr> {
        match self.cur_kind().clone() {
            TokenKind::StringLit(s) => {
                self.advance();
                Ok(Expr::Literal(Value::Text(s)))
            }
            TokenKind::BlobLit(bytes) => {
                self.advance();
                Ok(Expr::Literal(Value::Blob(bytes)))
            }
            TokenKind::Number { text, is_hex } => {
                self.advance();
                let value = number_to_value(&text, is_hex, self.pos())?;
                Ok(Expr::Literal(value))
            }
            TokenKind::Punct(Punct::LParen) => {
                self.advance();
                let inner = self.expr()?;
                self.expect_punct(Punct::RParen, "')'")?;
                // Grouping is implicit in operator precedence; see the ast
                // module docs for why parens are desugared here.
                Ok(inner)
            }
            TokenKind::Ident { ref value, quoted } => {
                if !quoted && value.eq_ignore_ascii_case("NULL") {
                    self.advance();
                    return Ok(Expr::Literal(Value::Null));
                }
                if self.peek2_is_lparen() {
                    return self.unsupported(format!("function call {value}()"));
                }
                let first = self.ident()?;
                if self.eat_punct(Punct::Dot) {
                    let second = self.ident()?;
                    if self.at_punct(Punct::Dot) {
                        return self.parse_error("three-part names are outside the v0.1 subset");
                    }
                    Ok(Expr::ColumnRef {
                        table: Some(first),
                        name: second,
                    })
                } else {
                    Ok(Expr::ColumnRef {
                        table: None,
                        name: first,
                    })
                }
            }
            _ => self.parse_error("expected expression"),
        }
    }
}

/// Converts a scanned numeric literal into its C1 `Value`, following
/// SQLite's numeral rules:
///
/// * hexadecimal `0x…` literals are integers folded into 64 bits
///   (two's-complement wrap); more than 16 hex digits become REAL;
/// * decimal literals with `.` or an exponent are REAL;
/// * out-of-range decimal integers become REAL ("integer too large turns
///   into a real"), per https://sqlite.org/lang_expr.html#literal_values.
fn number_to_value(text: &str, is_hex: bool, pos: usize) -> Result<Value> {
    const PARSE_FAIL: &str = "malformed numeric literal";
    if is_hex {
        let digits = text
            .strip_prefix("0x")
            .or_else(|| text.strip_prefix("0X"))
            .unwrap_or(text);
        if digits.is_empty() {
            return Err(Error::Parse {
                pos,
                msg: "hexadecimal literal requires digits after 0x".to_string(),
            });
        }
        if digits.len() <= 16 {
            let mut acc: u64 = 0;
            for d in digits.bytes() {
                let v = (d as char).to_digit(16).unwrap_or(0) as u64;
                acc = acc.wrapping_mul(16).wrapping_add(v);
            }
            Ok(Value::Integer(acc as i64))
        } else {
            let mut acc: f64 = 0.0;
            for d in digits.bytes() {
                let v = (d as char).to_digit(16).unwrap_or(0) as f64;
                acc = acc * 16.0 + v;
            }
            Ok(Value::Real(acc))
        }
    } else if text.contains('.') || text.contains('e') || text.contains('E') {
        // Normalize scanner spellings Rust's float parser rejects
        // (`1.` → `1.0`, `1.e5` → `1.0e5`).
        let normalized = match text.find(['e', 'E']) {
            Some(split) => {
                let (mantissa, exponent) = text.split_at(split);
                let mantissa = if mantissa.ends_with('.') {
                    format!("{mantissa}0")
                } else {
                    mantissa.to_string()
                };
                format!("{mantissa}{exponent}")
            }
            None => {
                if text.ends_with('.') {
                    format!("{text}0")
                } else {
                    text.to_string()
                }
            }
        };
        normalized
            .parse::<f64>()
            .map(Value::Real)
            .map_err(|_| Error::Parse {
                pos,
                msg: PARSE_FAIL.to_string(),
            })
    } else {
        match text.parse::<i64>() {
            Ok(v) => Ok(Value::Integer(v)),
            Err(_) => text
                .parse::<f64>()
                .map(Value::Real)
                .map_err(|_| Error::Parse {
                    pos,
                    msg: PARSE_FAIL.to_string(),
                }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::DOMAIN;

    fn parse(sql: &str) -> Statement {
        parse_statement(sql).unwrap_or_else(|e| panic!("{sql:?}: {e}"))
    }

    fn rejects(sql: &str) -> Error {
        parse_statement(sql).expect_err("must reject")
    }

    fn rejects_parse(sql: &str) {
        let err = rejects(sql);
        assert!(matches!(err, Error::Parse { .. }), "{sql:?}: {err}");
    }

    #[test]
    fn create_table_full_shape() {
        let stmt = parse(
            "CREATE TABLE IF NOT EXISTS users (\n\
             \x20 id INTEGER PRIMARY KEY,\n\
             \x20 name TEXT NOT NULL DEFAULT 'anon',\n\
             \x20 score REAL DEFAULT -1.5,\n\
             \x20 avatar BLOB\n\
             )",
        );
        assert_eq!(
            stmt,
            Statement::CreateTable {
                name: "users".into(),
                if_not_exists: true,
                columns: vec![
                    ColumnDef {
                        name: "id".into(),
                        decltype: Some("INTEGER".into()),
                        not_null: false,
                        primary_key: true,
                        default: None,
                    },
                    ColumnDef {
                        name: "name".into(),
                        decltype: Some("TEXT".into()),
                        not_null: true,
                        primary_key: false,
                        default: Some(Expr::Literal(Value::Text("anon".into()))),
                    },
                    ColumnDef {
                        name: "score".into(),
                        decltype: Some("REAL".into()),
                        not_null: false,
                        primary_key: false,
                        default: Some(Expr::UnaryOp {
                            op: UnaryOperator::Neg,
                            expr: Box::new(Expr::Literal(Value::Real(1.5))),
                        }),
                    },
                    ColumnDef {
                        name: "avatar".into(),
                        decltype: Some("BLOB".into()),
                        not_null: false,
                        primary_key: false,
                        default: None,
                    },
                ],
            }
        );
    }

    #[test]
    fn keyword_case_insensitive_everywhere() {
        let lower = parse("create table t (a int)");
        let mixed = parse("CrEaTe TaBlE iF nOt ExIsTs t (a InT pRiMaRy KeY)");
        assert!(matches!(
            lower,
            Statement::CreateTable {
                if_not_exists: false,
                ..
            }
        ));
        assert!(matches!(
            mixed,
            Statement::CreateTable {
                if_not_exists: true,
                ..
            }
        ));
    }

    #[test]
    fn non_reserved_keywords_work_as_identifiers() {
        let stmt = parse("CREATE TABLE key (value TEXT DEFAULT 'v', row INT, main INT)");
        let Statement::CreateTable { name, columns, .. } = stmt else {
            panic!("expected create table");
        };
        assert_eq!(name, "key");
        assert_eq!(
            columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
            ["value", "row", "main"]
        );
    }

    #[test]
    fn decltype_multiword_and_size_args_preserved() {
        let stmt = parse("CREATE TABLE t (a UNSIGNED BIG INT, b VARCHAR(10), c DECIMAL(10, 2), d)");
        let Statement::CreateTable { columns, .. } = stmt else {
            panic!("expected create table");
        };
        let types: Vec<Option<&str>> = columns.iter().map(|c| c.decltype.as_deref()).collect();
        assert_eq!(
            types,
            [
                Some("UNSIGNED BIG INT"),
                Some("VARCHAR(10)"),
                Some("DECIMAL(10, 2)"),
                None,
            ]
        );
    }

    #[test]
    fn explicit_null_constraint_is_a_no_op() {
        let stmt = parse("CREATE TABLE t (a INT NULL)");
        let Statement::CreateTable { columns, .. } = stmt else {
            panic!("expected create table");
        };
        assert!(!columns[0].not_null);
        assert!(!columns[0].primary_key);
    }

    #[test]
    fn duplicate_primary_key_on_one_column_rejected() {
        rejects_parse("CREATE TABLE t (a INT PRIMARY KEY PRIMARY KEY)");
    }

    #[test]
    fn insert_shapes() {
        let stmt = parse("INSERT INTO logs VALUES (1, 'x'), (2, NULL)");
        assert_eq!(
            stmt,
            Statement::Insert {
                table: "logs".into(),
                columns: None,
                rows: vec![
                    vec![
                        Expr::Literal(Value::Integer(1)),
                        Expr::Literal(Value::Text("x".into())),
                    ],
                    vec![Expr::Literal(Value::Integer(2)), Expr::Literal(Value::Null),],
                ],
            }
        );
        let with_cols = parse("insert into logs (level, msg) values ('info', 'hi')");
        let Statement::Insert { columns, .. } = with_cols else {
            panic!("expected insert");
        };
        assert_eq!(columns, Some(vec!["level".into(), "msg".into()]));
    }

    #[test]
    fn numeric_literal_conversion_follows_sqlite_rules() {
        // Hex folds into 64 bits (two's complement wrap).
        let stmt = parse("INSERT INTO t VALUES (0xFFFFFFFFFFFFFFFF)");
        let Statement::Insert { rows, .. } = stmt else {
            panic!("expected insert");
        };
        assert_eq!(rows[0][0], Expr::Literal(Value::Integer(-1)));
        // Out-of-range decimal integers become REAL.
        let big = parse("INSERT INTO t VALUES (9223372036854775808)");
        let Statement::Insert { rows, .. } = big else {
            panic!("expected insert");
        };
        assert_eq!(rows[0][0], Expr::Literal(Value::Real((1u64 << 63) as f64)));
        // >16 hex digits become REAL.
        let wide = parse("INSERT INTO t VALUES (0x10000000000000000)");
        let Statement::Insert { rows, .. } = wide else {
            panic!("expected insert");
        };
        assert_eq!(rows[0][0], Expr::Literal(Value::Real((1u128 << 64) as f64)));
    }

    #[test]
    fn select_precedence_builds_expected_trees() {
        // NOT binds looser than comparison: NOT (a = 1).
        let stmt = parse("SELECT * FROM t WHERE NOT a = 1");
        let Statement::Select { where_, .. } = stmt else {
            panic!("expected select");
        };
        assert_eq!(
            where_,
            Some(Expr::UnaryOp {
                op: UnaryOperator::Not,
                expr: Box::new(Expr::BinaryOp {
                    op: BinaryOperator::Eq,
                    lhs: Box::new(Expr::ColumnRef {
                        table: None,
                        name: "a".into(),
                    }),
                    rhs: Box::new(Expr::Literal(Value::Integer(1))),
                }),
            })
        );
        // || binds tighter than *: (-a || b) * c.
        let stmt = parse("SELECT * FROM t WHERE -a || b * c < 3");
        let Statement::Select { where_, .. } = stmt else {
            panic!("expected select");
        };
        let Some(Expr::BinaryOp {
            op: BinaryOperator::Lt,
            lhs,
            ..
        }) = where_
        else {
            panic!("expected comparison");
        };
        assert_eq!(
            *lhs,
            Expr::BinaryOp {
                op: BinaryOperator::Mul,
                lhs: Box::new(Expr::BinaryOp {
                    op: BinaryOperator::Concat,
                    lhs: Box::new(Expr::UnaryOp {
                        op: UnaryOperator::Neg,
                        expr: Box::new(Expr::ColumnRef {
                            table: None,
                            name: "a".into(),
                        }),
                    }),
                    rhs: Box::new(Expr::ColumnRef {
                        table: None,
                        name: "b".into(),
                    }),
                }),
                rhs: Box::new(Expr::ColumnRef {
                    table: None,
                    name: "c".into(),
                }),
            }
        );
    }

    #[test]
    fn qualified_column_refs_parse() {
        let stmt = parse("SELECT u.name FROM users AS u WHERE users.age >= 21");
        let Statement::Select { columns, from, .. } = stmt else {
            panic!("expected select");
        };
        assert_eq!(
            from,
            TableRef {
                name: "users".into(),
                alias: Some("u".into()),
            }
        );
        let SelectItem::Expr { expr, .. } = &columns[0] else {
            panic!("expected expr item");
        };
        assert_eq!(
            *expr,
            Expr::ColumnRef {
                table: Some("u".into()),
                name: "name".into(),
            }
        );
    }

    #[test]
    fn rejection_empty_and_trailing_garbage() {
        rejects_parse("");
        rejects_parse("   -- just a comment\n");
        rejects_parse(";");
        rejects_parse(";;");
        // A bare word after a table is a valid implicit alias in SQLite,
        // so real trailing garbage needs non-alias junk:
        rejects_parse("SELECT * FROM t WHERE 1 = 1 1");
        rejects_parse("SELECT * FROM t; SELECT 1"); // one statement per parse
        rejects_parse("DELETE FROM t");
        rejects_parse("42");
    }

    #[test]
    fn rejection_malformed_statements() {
        rejects_parse("SELECT"); // missing FROM/items
        rejects_parse("SELECT 1"); // FROM required in this subset
        rejects_parse("SELECT * FROM");
        rejects_parse("SELECT t.* FROM t"); // qualified wildcard out of scope
        rejects_parse("CREATE TABLE t ()"); // needs one column
        rejects_parse("CREATE TABLE t (a INT,)");
        rejects_parse("CREATE TABLE t (a INT");
        rejects_parse("CREATE TABLE t (from TEXT)"); // reserved bare ident
        rejects_parse("INSERT INTO t VALUES ()"); // empty row
        rejects_parse("INSERT INTO t VALUES"); // no rows
        rejects_parse("INSERT INTO t () VALUES (1)"); // empty column list
        rejects_parse("INSERT INTO t VALUES (1) extra");
        rejects_parse("INSERT t VALUES (1)"); // missing INTO
        rejects_parse("UPDATE t SET a = 1");
    }

    #[test]
    fn rejection_lex_errors_propagate_with_lex_code() {
        let err = rejects("SELECT * FROM t WHERE a = 'unterminated");
        assert_eq!(err.code(), (DOMAIN, 0x0001));
        let err = rejects("CREATE TABLE t (a x'123')");
        assert_eq!(err.code(), (DOMAIN, 0x0001));
    }

    #[test]
    fn recognized_but_unsupported_constructs_use_unsupported_code() {
        let cases = [
            ("CREATE INDEX i ON t (a)", "CREATE INDEX"),
            ("CREATE VIEW v AS SELECT 1", "CREATE VIEW"),
            ("CREATE TABLE t (a INT UNIQUE)", "UNIQUE"),
            ("CREATE TABLE t (a INT CHECK (a > 0))", "CHECK"),
            (
                "CREATE TABLE t (a INTEGER PRIMARY KEY AUTOINCREMENT)",
                "AUTOINCREMENT",
            ),
            (
                "CREATE TABLE t (a INT, PRIMARY KEY (a))",
                "PRIMARY table constraint",
            ),
            ("INSERT OR REPLACE INTO t VALUES (1)", "conflict clause"),
            ("SELECT DISTINCT a FROM t", "DISTINCT"),
            ("SELECT count(*) FROM t", "function call"),
            ("SELECT * FROM t ORDER BY a", "ORDER clause"),
            ("SELECT abs(a) FROM t", "function call"),
        ];
        for (sql, needle) in cases {
            let err = rejects(sql);
            assert!(
                matches!(err, Error::Unsupported(_)),
                "{sql:?} should be Unsupported, got {err}"
            );
            assert_eq!(err.code(), (DOMAIN, 0x0003), "{sql:?}");
            assert!(
                err.to_string().contains(needle),
                "{sql:?}: message {:?} missing {needle:?}",
                err.to_string()
            );
        }
    }

    #[test]
    fn parse_errors_carry_byte_positions() {
        let err = rejects("SELECT * FROM t WHERE");
        let Error::Parse { pos, .. } = err else {
            panic!("expected Parse");
        };
        assert_eq!(pos, 21); // EOF offset == source length
        let err = rejects("CREATE TABLE t (a INT PRIMARY KEY PRIMARY KEY)");
        let Error::Parse { pos, msg } = err else {
            panic!("expected Parse");
        };
        assert!(msg.contains("more than once"));
        assert_eq!(pos, 34); // start of the second PRIMARY
    }

    #[test]
    fn three_part_names_rejected() {
        rejects_parse("SELECT db.t.col FROM t");
    }

    #[test]
    fn boolean_operators_parse_with_sqlite_precedence() {
        // OR is loosest, AND next; NOT binds tighter than comparisons.
        // Shape checks pin the tree each spelling must produce.
        let or_tree = |sql: &str| match parse(sql) {
            Statement::Select {
                where_: Some(Expr::BinaryOp { op, lhs, rhs }),
                ..
            } => (op, *lhs, *rhs),
            other => panic!("expected select with binary WHERE, got {other:?}"),
        };
        let col = |name: &str| Expr::ColumnRef {
            table: None,
            name: name.to_owned(),
        };

        // a OR b AND c  ==  a OR (b AND c)
        let (op, lhs, rhs) = or_tree("SELECT * FROM t WHERE a OR b AND c");
        assert_eq!(op, BinaryOperator::Or);
        assert_eq!(lhs, col("a"));
        assert_eq!(
            rhs,
            Expr::BinaryOp {
                op: BinaryOperator::And,
                lhs: Box::new(col("b")),
                rhs: Box::new(col("c")),
            }
        );

        // (a OR b) AND c keeps the explicit grouping.
        let (op, lhs, rhs) = or_tree("SELECT * FROM t WHERE (a OR b) AND c");
        assert_eq!(op, BinaryOperator::And);
        assert_eq!(
            lhs,
            Expr::BinaryOp {
                op: BinaryOperator::Or,
                lhs: Box::new(col("a")),
                rhs: Box::new(col("b")),
            }
        );
        assert_eq!(rhs, col("c"));

        // AND chains left-associate: a AND b AND c.
        let (_, lhs, _) = or_tree("SELECT * FROM t WHERE a AND b AND c");
        assert_eq!(
            lhs,
            Expr::BinaryOp {
                op: BinaryOperator::And,
                lhs: Box::new(col("a")),
                rhs: Box::new(col("b")),
            }
        );

        // NOT binds tighter than AND: NOT a = 1 AND b  ==  (NOT (a = 1)) AND b.
        let (op, lhs, _) = or_tree("SELECT * FROM t WHERE NOT a = 1 AND b");
        assert_eq!(op, BinaryOperator::And);
        assert_eq!(
            lhs,
            Expr::UnaryOp {
                op: UnaryOperator::Not,
                expr: Box::new(Expr::BinaryOp {
                    op: BinaryOperator::Eq,
                    lhs: Box::new(col("a")),
                    rhs: Box::new(Expr::Literal(Value::Integer(1))),
                }),
            }
        );
    }

    #[test]
    fn boolean_operator_statements_round_trip() {
        let stmt = parse_statement("INSERT INTO t VALUES (1 AND 2), (a OR NOT b)").expect("parses");
        let printed = stmt.to_string();
        assert_eq!(printed, "INSERT INTO t VALUES (1 AND 2), (a OR NOT b)");
        assert_eq!(parse_statement(&printed).expect("re-parses"), stmt);
    }
}
