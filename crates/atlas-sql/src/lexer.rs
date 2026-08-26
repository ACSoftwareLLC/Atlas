//! SQL tokenizer for the Atlas dialect (SQLite lexical rules).
//!
//! Milestone 2.6, batch B4 (`docs/BATCHES.md`). The scanner is hand-written
//! — no lexer crates, per controller ruling — so the dialect stays fully in
//! this repo. It recognizes:
//!
//! * keywords as bare words, matched case-insensitively by the parser
//!   ([`is_reserved_keyword`] marks the subset that may not stand in as a
//!   bare identifier);
//! * identifiers in all four SQLite quoting styles: bare, `"double"` (with
//!   `""` escape), `[bracket]`, and `` `backtick` `` (with ``` `` ``` escape);
//! * literals: `'string'` (with `''` escape), integer and float numerals
//!   (including `.5`, `1.`, `1e5`, and hex `0x1A`), and blob literals
//!   `x'414243'` (even number of hex digits);
//! * operators `= == != <> < <= > >= + - * / % || ( ) , ; .`
//!   (`==` normalizes to [`Punct::Eq`] and `!=`/`<>` to [`Punct::NotEq`]);
//! * `-- line` comments (unterminated at EOF is fine) and `/* block */
//!   comments (unterminated is an error).
//!
//! Positions are byte offsets into the source text; they feed the `pos`
//! field of [`crate::error::Error::Lex`] and
//! [`crate::error::Error::Parse`]. Execution boundary per ADR-0006: the
//! lexer only produces tokens; it never evaluates.

use crate::error::{Error, Result};

/// A lexical token with its starting byte offset in the source text.
#[derive(Debug, Clone, PartialEq)]
pub struct Token {
    /// What kind of token this is.
    pub kind: TokenKind,
    /// Byte offset of the token's first character.
    pub pos: usize,
}

/// The kind of a [`Token`].
///
/// Plain enum on purpose: the AST/token vocabulary is internal to the
/// atlas crate family and versioned by releases, not `#[non_exhaustive]`
/// (controller ruling, contract C3 stability note).
#[derive(Debug, Clone, PartialEq)]
pub enum TokenKind {
    /// An identifier: a bare word or one of the three quoted styles.
    /// Keywords are bare identifiers matched case-insensitively downstream;
    /// `quoted == true` means the word is always an identifier, never a
    /// keyword.
    Ident {
        /// The unescaped identifier text (quotes stripped, escapes folded).
        value: String,
        /// True when the identifier was quoted (`"x"`, `[x]`, or `` `x` ``).
        quoted: bool,
    },
    /// A string literal `'x'`; escapes (`''`) already folded.
    StringLit(String),
    /// A blob literal `x'4142'`; hex pairs already decoded to bytes.
    BlobLit(Vec<u8>),
    /// A numeric literal kept in source form; the parser converts it to an
    /// integer or real [`atlas_storage::value::Value`] (SQLite turns
    /// out-of-range integers into reals). `is_hex` marks `0x…` literals.
    Number {
        /// The numeral exactly as scanned (e.g. `"1."`, `".5"`, `"1e5"`).
        text: String,
        /// True when the numeral was hexadecimal (`0x1A`).
        is_hex: bool,
    },
    /// An operator or punctuation symbol.
    Punct(Punct),
    /// End of input; always the final token produced by [`tokenize`].
    Eof,
}

/// Operators and punctuation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Punct {
    /// `=` or `==`.
    Eq,
    /// `!=` or `<>`.
    NotEq,
    /// `<`.
    Lt,
    /// `<=`.
    LtEq,
    /// `>`.
    Gt,
    /// `>=`.
    GtEq,
    /// `+`.
    Plus,
    /// `-`.
    Minus,
    /// `*`.
    Star,
    /// `/`.
    Slash,
    /// `%`.
    Percent,
    /// `||` (string concatenation).
    Concat,
    /// `(`.
    LParen,
    /// `)`.
    RParen,
    /// `,`.
    Comma,
    /// `;`.
    Semi,
    /// `.` (qualified-name separator).
    Dot,
}

/// Keywords that may not be used as a *bare* identifier anywhere in the
/// grammar this crate parses. Deliberately conservative: everything else —
/// including SQLite non-reserved quirks like `key`, `value`, `default`,
/// and `row` — works as a bare column/table name, matching SQLite's lenient
/// keyword rules. Quoted forms (`"key"`, `[key]`, `` `key` ``) bypass this
/// set entirely.
pub fn is_reserved_keyword(word: &str) -> bool {
    matches!(
        word.to_ascii_uppercase().as_str(),
        "AND"
            | "AS"
            | "ASC"
            | "BETWEEN"
            | "BY"
            | "CASE"
            | "CAST"
            | "CHECK"
            | "COLLATE"
            | "COLUMN"
            | "CONSTRAINT"
            | "CREATE"
            | "CROSS"
            | "DESC"
            | "DISTINCT"
            | "ELSE"
            | "END"
            | "ESCAPE"
            | "EXCEPT"
            | "EXISTS"
            | "FOREIGN"
            | "FROM"
            | "FULL"
            | "GLOB"
            | "GROUP"
            | "HAVING"
            | "IF"
            | "IN"
            | "INNER"
            | "INSERT"
            | "INTERSECT"
            | "INTO"
            | "IS"
            | "JOIN"
            | "LEFT"
            | "LIKE"
            | "LIMIT"
            | "MATCH"
            | "NATURAL"
            | "NOT"
            | "NULL"
            | "OFFSET"
            | "ON"
            | "OR"
            | "ORDER"
            | "OUTER"
            | "PRIMARY"
            | "REFERENCES"
            | "REGEXP"
            | "RIGHT"
            | "SELECT"
            | "SET"
            | "TABLE"
            | "THEN"
            | "TO"
            | "UNION"
            | "UNIQUE"
            | "UPDATE"
            | "USING"
            | "VALUES"
            | "WHEN"
            | "WHERE"
            | "WITH"
            | "WITHOUT"
    )
}

/// Tokenizes a whole SQL source string, ending with [`TokenKind::Eof`].
///
/// Per milestone 2.6; errors are [`crate::error::Error::Lex`] carrying the
/// failing byte offset.
pub fn tokenize(sql: &str) -> Result<Vec<Token>> {
    let mut lexer = Lexer::new(sql);
    let mut tokens = Vec::new();
    loop {
        let token = lexer.next_token()?;
        let done = matches!(token.kind, TokenKind::Eof);
        tokens.push(token);
        if done {
            return Ok(tokens);
        }
    }
}

/// Incremental scanner over a SQL source string.
pub struct Lexer<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Lexer<'a> {
    /// Creates a scanner positioned at the start of `sql`.
    pub fn new(sql: &'a str) -> Self {
        Self {
            src: sql,
            bytes: sql.as_bytes(),
            pos: 0,
        }
    }

    fn byte_at(&self, at: usize) -> Option<u8> {
        self.bytes.get(at).copied()
    }

    fn peek(&self) -> Option<u8> {
        self.byte_at(self.pos)
    }

    fn peek2(&self) -> Option<u8> {
        self.byte_at(self.pos + 1)
    }

    fn lex_error(&self, pos: usize, msg: impl Into<String>) -> Error {
        Error::Lex {
            pos,
            msg: msg.into(),
        }
    }

    /// Produces the next token, or [`TokenKind::Eof`] at end of input.
    pub fn next_token(&mut self) -> Result<Token> {
        self.skip_trivia()?;
        let start = self.pos;
        let Some(b) = self.peek() else {
            return Ok(Token {
                kind: TokenKind::Eof,
                pos: start,
            });
        };
        let kind = match b {
            b'"' => self.scan_quoted_ident(start, QuoteStyle::Double)?,
            b'[' => self.scan_quoted_ident(start, QuoteStyle::Bracket)?,
            b'`' => self.scan_quoted_ident(start, QuoteStyle::Backtick)?,
            b'\'' => TokenKind::StringLit(self.scan_string(start)?),
            b'x' | b'X' if self.peek2() == Some(b'\'') => {
                TokenKind::BlobLit(self.scan_blob(start)?)
            }
            b'0'..=b'9' => self.scan_number(start),
            b'.' if self.peek2().is_some_and(|n| n.is_ascii_digit()) => self.scan_number(start),
            b'A'..=b'Z' | b'a'..=b'z' | b'_' | b'$' | 0x80..=u8::MAX => self.scan_bare_ident(),
            _ => self.scan_punct(start, b)?,
        };
        Ok(Token { kind, pos: start })
    }

    /// Skips whitespace and both comment styles. Unterminated `--` at EOF
    /// is fine (SQLite behavior); unterminated `/*` is an error.
    fn skip_trivia(&mut self) -> Result<()> {
        loop {
            match self.peek() {
                Some(b' ') | Some(b'\t') | Some(b'\r') | Some(b'\n') | Some(0x0C) => self.pos += 1,
                Some(b'-') if self.peek2() == Some(b'-') => {
                    self.pos += 2;
                    while let Some(b) = self.peek() {
                        self.pos += 1;
                        if b == b'\n' {
                            break;
                        }
                    }
                }
                Some(b'/') if self.peek2() == Some(b'*') => {
                    let start = self.pos;
                    self.pos += 2;
                    loop {
                        match self.peek() {
                            None => return Err(self.lex_error(start, "unterminated block comment")),
                            Some(b'*') if self.peek2() == Some(b'/') => {
                                self.pos += 2;
                                break;
                            }
                            // Consume one byte; multibyte UTF-8 sequences are
                            // skipped byte-wise but never sliced here.
                            Some(_) => self.pos += 1,
                        }
                    }
                }
                _ => return Ok(()),
            }
        }
    }

    fn scan_quoted_ident(&mut self, start: usize, style: QuoteStyle) -> Result<TokenKind> {
        let (close, name) = match style {
            QuoteStyle::Double => (b'"', "quoted identifier"),
            QuoteStyle::Bracket => (b']', "[identifier]"),
            QuoteStyle::Backtick => (b'`', "`identifier`"),
        };
        self.pos += 1; // opening quote
        let mut value = String::new();
        loop {
            match self.peek() {
                None => return Err(self.lex_error(start, format!("unterminated {name}"))),
                Some(b) if b == close => {
                    if style != QuoteStyle::Bracket && self.peek2() == Some(close) {
                        // Doubled closing quote is an escaped literal quote.
                        value.push(close as char);
                        self.pos += 2;
                    } else {
                        self.pos += 1;
                        return Ok(TokenKind::Ident {
                            value,
                            quoted: true,
                        });
                    }
                }
                // Copy the raw slice for this run; ASCII delimiters above are
                // the only places we stop, so slicing stays on char bounds.
                Some(_) => {
                    let run_start = self.pos;
                    while self.peek().is_some_and(|b| b != close) {
                        self.pos += 1;
                    }
                    value.push_str(&self.src[run_start..self.pos]);
                }
            }
        }
    }

    /// Scans a single-quoted string literal, folding `''` into `'`.
    fn scan_string(&mut self, start: usize) -> Result<String> {
        self.pos += 1; // opening quote
        let mut value = String::new();
        loop {
            match self.peek() {
                None => return Err(self.lex_error(start, "unterminated string literal")),
                Some(b'\'') => {
                    if self.peek2() == Some(b'\'') {
                        value.push('\'');
                        self.pos += 2;
                    } else {
                        self.pos += 1;
                        return Ok(value);
                    }
                }
                Some(_) => {
                    let run_start = self.pos;
                    while !matches!(self.peek(), None | Some(b'\'')) {
                        self.pos += 1;
                    }
                    value.push_str(&self.src[run_start..self.pos]);
                }
            }
        }
    }

    /// Scans a blob literal `x'HEXHEX'` (opening `x`/`X` already peeked),
    /// requiring an even count of hex digits per SQLite.
    fn scan_blob(&mut self, start: usize) -> Result<Vec<u8>> {
        self.pos += 1; // x/X
        self.pos += 1; // opening quote
        let digits_start = self.pos;
        while let Some(b) = self.peek() {
            if b.is_ascii_hexdigit() {
                self.pos += 1;
            } else {
                break;
            }
        }
        let digits = &self.src[digits_start..self.pos];
        if self.peek() != Some(b'\'') {
            return Err(self.lex_error(self.pos, "unterminated blob literal"));
        }
        self.pos += 1; // closing quote
        if !digits.len().is_multiple_of(2) {
            return Err(self.lex_error(
                start,
                "blob literal must contain an even number of hex digits",
            ));
        }
        let mut bytes = Vec::with_capacity(digits.len() / 2);
        let raw = digits.as_bytes();
        for pair in raw.chunks_exact(2) {
            // Both digits were checked with `is_ascii_hexdigit` in the loop
            // above; a None here would be a scanner bug, surfaced as an error.
            let hi = (pair[0] as char).to_digit(16).ok_or_else(|| {
                self.lex_error(start, format!("invalid hex digit {}", pair[0] as char))
            })?;
            let lo = (pair[1] as char).to_digit(16).ok_or_else(|| {
                self.lex_error(start, format!("invalid hex digit {}", pair[1] as char))
            })?;
            bytes.push((hi * 16 + lo) as u8);
        }
        Ok(bytes)
    }

    /// Scans a decimal or hexadecimal numeric literal. The sign is *not*
    /// part of the literal (it is a unary operator, like SQLite); the text
    /// is converted to a `Value` by the parser. Trailing junk such as
    /// `123abc` scans as two tokens so the parser can reject it, and an
    /// exponent with no digits (`1e`) leaves `e` for the next token.
    fn scan_number(&mut self, start: usize) -> TokenKind {
        if self.peek() == Some(b'0') && matches!(self.peek2(), Some(b'x') | Some(b'X')) {
            self.pos += 2;
            while self.peek().is_some_and(|b| b.is_ascii_hexdigit()) {
                self.pos += 1;
            }
            // `0x` with no digits stays in the token text; the parser's
            // radix conversion rejects it there.
            return TokenKind::Number {
                text: self.src[start..self.pos].to_string(),
                is_hex: true,
            };
        }
        while self.peek().is_some_and(|b| b.is_ascii_digit()) {
            self.pos += 1;
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            while self.peek().is_some_and(|b| b.is_ascii_digit()) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e') | Some(b'E')) {
            let mut lookahead = self.pos + 1;
            if matches!(self.byte_at(lookahead), Some(b'+') | Some(b'-')) {
                lookahead += 1;
            }
            if self.byte_at(lookahead).is_some_and(|b| b.is_ascii_digit()) {
                self.pos = lookahead;
                while self.peek().is_some_and(|b| b.is_ascii_digit()) {
                    self.pos += 1;
                }
            }
        }
        TokenKind::Number {
            text: self.src[start..self.pos].to_string(),
            is_hex: false,
        }
    }

    /// Scans a bare identifier/keyword: `[A-Za-z_$]` or any byte ≥ 0x80 to
    /// start, then also digits (so multibyte UTF-8 letters work wholesale).
    fn scan_bare_ident(&mut self) -> TokenKind {
        let start = self.pos;
        while self
            .peek()
            .is_some_and(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'$' || b >= 0x80)
        {
            self.pos += 1;
        }
        TokenKind::Ident {
            value: self.src[start..self.pos].to_string(),
            quoted: false,
        }
    }

    /// Scans an operator or punctuation symbol; `b` is the byte at `start`.
    fn scan_punct(&mut self, start: usize, b: u8) -> Result<TokenKind> {
        let two = self.peek2();
        self.pos += 1;
        let punct = match b {
            b'=' if two == Some(b'=') => {
                self.pos += 1;
                Punct::Eq
            }
            b'=' => Punct::Eq,
            b'!' if two == Some(b'=') => {
                self.pos += 1;
                Punct::NotEq
            }
            b'<' if two == Some(b'>') => {
                self.pos += 1;
                Punct::NotEq
            }
            b'<' if two == Some(b'=') => {
                self.pos += 1;
                Punct::LtEq
            }
            b'<' => Punct::Lt,
            b'>' if two == Some(b'=') => {
                self.pos += 1;
                Punct::GtEq
            }
            b'>' => Punct::Gt,
            b'|' if two == Some(b'|') => {
                self.pos += 1;
                Punct::Concat
            }
            b'+' => Punct::Plus,
            b'-' => Punct::Minus,
            b'*' => Punct::Star,
            b'/' => Punct::Slash,
            b'%' => Punct::Percent,
            b'(' => Punct::LParen,
            b')' => Punct::RParen,
            b',' => Punct::Comma,
            b';' => Punct::Semi,
            b'.' => Punct::Dot,
            other => {
                self.pos -= 1;
                return Err(
                    self.lex_error(start, format!("unexpected character '{}'", other as char))
                );
            }
        };
        Ok(TokenKind::Punct(punct))
    }
}

/// Internal marker describing which quoting style opened an identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum QuoteStyle {
    Double,
    Bracket,
    Backtick,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(sql: &str) -> Vec<TokenKind> {
        let mut tokens: Vec<TokenKind> = tokenize(sql)
            .expect("lexes")
            .into_iter()
            .map(|t| t.kind)
            .collect();
        tokens.pop(); // drop the trailing EOF token
        tokens
    }

    fn ident(value: &str, quoted: bool) -> TokenKind {
        TokenKind::Ident {
            value: value.to_string(),
            quoted,
        }
    }

    fn num(text: &str) -> TokenKind {
        TokenKind::Number {
            text: text.to_string(),
            is_hex: false,
        }
    }

    fn punct(p: Punct) -> TokenKind {
        TokenKind::Punct(p)
    }

    #[test]
    fn keywords_are_case_insensitive_bare_idents() {
        assert_eq!(
            kinds("SeLeCt fRoM"),
            vec![ident("SeLeCt", false), ident("fRoM", false)]
        );
    }

    #[test]
    fn all_four_quoting_styles() {
        assert_eq!(
            kinds(r#"col "col" [col] `col`"#),
            vec![
                ident("col", false),
                ident("col", true),
                ident("col", true),
                ident("col", true),
            ]
        );
    }

    #[test]
    fn double_quote_escape_folds() {
        assert_eq!(kinds(r#""a""b""#), vec![ident(r#"a"b"#, true)]);
    }

    #[test]
    fn backtick_escape_folds() {
        assert_eq!(kinds("`a``b`"), vec![ident("a`b", true)]);
    }

    #[test]
    fn bracket_has_no_escape_sequence() {
        assert_eq!(kinds("[a[b]"), vec![ident("a[b", true)]);
    }

    #[test]
    fn quoted_reserved_word_is_an_identifier() {
        assert_eq!(
            kinds(r#"SELECT "select" FROM t"#),
            vec![
                ident("SELECT", false),
                ident("select", true),
                ident("FROM", false),
                ident("t", false),
            ]
        );
    }

    #[test]
    fn unicode_bare_identifier() {
        assert_eq!(kinds("café_1"), vec![ident("café_1", false)]);
    }

    #[test]
    fn string_literal_with_quote_escape() {
        assert_eq!(kinds("'it''s'"), vec![TokenKind::StringLit("it's".into())]);
        assert_eq!(
            kinds("'multi word'"),
            vec![TokenKind::StringLit("multi word".into())]
        );
    }

    #[test]
    fn blob_literals_decode_hex_pairs() {
        assert_eq!(
            kinds("x'48656c6c6f'"),
            vec![TokenKind::BlobLit(b"Hello".to_vec())]
        );
        assert_eq!(kinds("X''"), vec![TokenKind::BlobLit(Vec::new())]);
        assert_eq!(kinds("x'00ff'"), vec![TokenKind::BlobLit(vec![0x00, 0xff])]);
    }

    #[test]
    fn numeric_literal_shapes() {
        assert_eq!(
            kinds("42 .5 1. 1e5 1.5E-3 007 0x1A"),
            vec![
                num("42"),
                num(".5"),
                num("1."),
                num("1e5"),
                num("1.5E-3"),
                num("007"),
                TokenKind::Number {
                    text: "0x1A".into(),
                    is_hex: true
                },
            ]
        );
    }

    #[test]
    fn dot_operator_vs_fraction() {
        // Like SQLite's tokenizer, a '.' immediately followed by a digit
        // always scans as a fractional literal — even after an identifier.
        assert_eq!(kinds("t.5"), vec![ident("t", false), num(".5")]);
        assert_eq!(
            kinds("t.col"),
            vec![ident("t", false), punct(Punct::Dot), ident("col", false)]
        );
    }

    #[test]
    fn operators_normalize_aliases() {
        use Punct::*;
        assert_eq!(
            kinds("= == != <> < <= > >= + - * / % || ( ) , ; ."),
            vec![
                punct(Eq),
                punct(Eq),
                punct(NotEq),
                punct(NotEq),
                punct(Lt),
                punct(LtEq),
                punct(Gt),
                punct(GtEq),
                punct(Plus),
                punct(Minus),
                punct(Star),
                punct(Slash),
                punct(Percent),
                punct(Concat),
                punct(LParen),
                punct(RParen),
                punct(Comma),
                punct(Semi),
                punct(Dot),
            ]
        );
    }

    #[test]
    fn comments_are_skipped() {
        assert_eq!(
            kinds("-- leading line comment\n42 /* inline */ 's' -- eof no newline"),
            vec![num("42"), TokenKind::StringLit("s".into())]
        );
    }

    #[test]
    fn multiline_block_comment() {
        assert_eq!(kinds("/* one\ntwo\nthree */ 7"), vec![num("7")]);
    }

    #[test]
    fn positions_are_byte_offsets() {
        let tokens = tokenize("ab 'c'").expect("lexes");
        assert_eq!(tokens[0].pos, 0);
        assert_eq!(tokens[1].pos, 3);
        assert_eq!(tokens[2].pos, 6); // EOF after trailing space
    }

    #[test]
    fn unterminated_string_errors_at_opening_quote() {
        let err = tokenize("'oops").expect_err("must fail");
        assert_eq!(err.code(), (crate::error::DOMAIN, 0x0001));
        assert!(err.to_string().contains("byte 0"));
    }

    #[test]
    fn unterminated_quoted_idents_error() {
        assert!(tokenize("\"oops").is_err());
        assert!(tokenize("[oops").is_err());
        assert!(tokenize("`oops").is_err());
    }

    #[test]
    fn unterminated_block_comment_errors_but_line_comment_does_not() {
        let err = tokenize("/* never closed").expect_err("must fail");
        assert_eq!(err.code().1, 0x0001);
        assert!(tokenize("-- runs to end").is_ok());
    }

    #[test]
    fn odd_hex_blob_rejected() {
        let err = tokenize("x'123'").expect_err("odd digit count");
        assert!(err.to_string().contains("even number of hex digits"));
    }

    #[test]
    fn invalid_blob_digit_rejected() {
        assert!(tokenize("x'12g3'").is_err());
    }

    #[test]
    fn bare_x_not_followed_by_quote_is_an_identifier() {
        assert_eq!(
            kinds("xyz x y"),
            vec![ident("xyz", false), ident("x", false), ident("y", false)]
        );
    }

    #[test]
    fn unexpected_characters_error() {
        for bad in ["@", "#", "~", "^", "&", "?"] {
            let err = tokenize(bad).expect_err("must fail");
            assert_eq!(err.code().1, 0x0001, "for {bad}");
        }
    }

    #[test]
    fn empty_input_yields_eof_only() {
        let tokens = tokenize("").expect("lexes");
        assert_eq!(tokens.len(), 1);
        assert_eq!(tokens[0].kind, TokenKind::Eof);
        let tokens = tokenize("  \n\t-- only a comment\n").expect("lexes");
        assert_eq!(tokens.len(), 1);
        assert_eq!(tokens[0].kind, TokenKind::Eof);
    }

    #[test]
    fn reserved_word_table_is_complete_for_printing() {
        // Words the printer must quote; spot-check members of both sides.
        for reserved in ["SELECT", "from", "Values", "NOT"] {
            assert!(is_reserved_keyword(reserved), "{reserved}");
        }
        for plain in ["key", "VALUE", "default", "row", "user_count"] {
            assert!(!is_reserved_keyword(plain), "{plain}");
        }
    }
}
