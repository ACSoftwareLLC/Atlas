//! Interactive read-eval-print loop (milestone 2.13, batch B8).
//!
//! Line editing, multiline buffering, and file-backed history come from
//! [`reedline`] (controller ruling over rustyline: actively maintained,
//! SQL-friendly keybindings). Statement dispatch is factored into two pure,
//! testable pieces so the terminal-facing loop stays thin:
//!
//! - [`plan_line`] classifies one input line against the pending buffer into
//!   an [`Action`] (dot-command, statement ready to send, keep accumulating).
//! - [`execute_action`] performs an [`Action`] against a [`Connection`],
//!   rendering result sets via [`crate::render`] and printing server errors
//!   in coded `ERROR (domain/subcode): msg` form (contract C5).
//!
//! **Line semantics (documented v0 limits):** input accumulates until a line
//! ends with `;`, which submits exactly *one* statement per submission —
//! multi-statement text is never split. A bare Enter on an empty line
//! discards any pending partial statement. Dot-commands are recognized only
//! at the start of a fresh statement and are case-sensitive lowercase.
//!
//! History is reedline's `FileBackedHistory` at
//! `$XDG_DATA_HOME/atlas/history`, defaulting to `~/.local/share/atlas/history`
//! per the XDG base-directory spec; when neither variable is set the session
//! runs with in-memory history only.

use crate::client::Connection;
use crate::error::{Error, Result};
use crate::render::render_table;
use reedline::{FileBackedHistory, Prompt, PromptEditMode, PromptHistorySearch, Reedline, Signal};
use std::borrow::Cow;
use std::io::Write;
use std::path::{Path, PathBuf};

/// Primary prompt, exactly as specified for B8.
pub const PRIMARY_PROMPT: &str = "atlas> ";

/// Continuation prompt shown while a statement spans multiple lines.
pub const CONTINUATION_PROMPT: &str = "   ..> ";

/// SQL issued by `.tables`.
///
/// This is the canonical SQLite catalog listing, so the same text works
/// unchanged once real execution lands in B10. Against the B5 stub executor
/// every accepted request is *echoed* back as a single TEXT column named
/// `result` (see `EchoExecutor`) — i.e. the stub accepts any SQL text and
/// returns it verbatim as one row; `.tables` therefore renders the query
/// text itself until real wiring exists.
pub const LIST_TABLES_SQL: &str =
    "select name from sqlite_master where type = 'table' order by name";

/// Capacity of the file-backed history ring, in entries.
pub const HISTORY_CAPACITY: usize = 10_000;

/// What [`plan_line`] decided to do with one input line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Send this accumulated text as one [`SqlRequest`](atlas_server::proto::message::SqlRequest).
    ExecSql(String),
    /// Run the `.tables` dot-command (issues [`LIST_TABLES_SQL`]).
    ListTables,
    /// Leave the REPL (`​.quit` / `.exit`).
    Quit,
    /// Discard any pending partial statement (bare Enter on empty line).
    Reset,
    /// Extend the pending buffer with this fragment; keep reading lines.
    Accumulate(String),
    /// An unrecognized dot-command; the REPL prints the known set.
    UnknownCommand(String),
}

/// Whether the REPL should keep looping after an [`Action`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flow {
    /// Keep reading input.
    Continue,
    /// Exit the loop.
    Exit,
}

/// Classify one input line against the current pending buffer.
///
/// `pending` is the accumulated (not yet submitted) partial statement; empty
/// or all-whitespace means a fresh statement may start and dot-commands are
/// recognized.
pub fn plan_line(pending: &str, line: &str) -> Action {
    let trimmed = line.trim();

    // Bare Enter resets: clears a pending fragment, no-ops when idle.
    if trimmed.is_empty() {
        return Action::Reset;
    }

    if pending.trim().is_empty()
        && let Some(command) = trimmed.strip_prefix('.')
    {
        return match command {
            "quit" | "exit" => Action::Quit,
            "tables" => Action::ListTables,
            _ => Action::UnknownCommand(trimmed.to_string()),
        };
    }

    // Preserve interior spacing, drop trailing whitespace noise; fragments
    // join with single spaces across continuation lines. An all-whitespace
    // buffer counts as empty (fresh statement).
    let mut next = String::with_capacity(pending.len() + line.len() + 1);
    if !pending.trim().is_empty() {
        next.push_str(pending);
        next.push(' ');
    }
    next.push_str(line.trim_end());

    if trimmed.ends_with(';') {
        Action::ExecSql(next)
    } else {
        Action::Accumulate(next)
    }
}

/// Perform `action`, writing output to `out`.
///
/// Server-side failures ([`Error::ServerResponse`]) and transport losses are
/// printed in coded form and *do not* end the session — the shell keeps its
/// prompt like any interactive client. Returns whether to keep looping.
pub fn execute_action(
    conn: &mut Connection,
    action: &Action,
    out: &mut impl Write,
) -> Result<Flow> {
    match action {
        Action::Quit => Ok(Flow::Exit),
        Action::Reset | Action::Accumulate(_) => Ok(Flow::Continue),
        Action::UnknownCommand(command) => {
            writeln!(
                out,
                "unknown dot-command: {command} -- known commands: .tables, .quit, .exit"
            )
            .map_err(Error::Io)?;
            Ok(Flow::Continue)
        }
        Action::ListTables => {
            print_sql_outcome(conn, LIST_TABLES_SQL, out)?;
            Ok(Flow::Continue)
        }
        Action::ExecSql(sql) => {
            print_sql_outcome(conn, sql, out)?;
            Ok(Flow::Continue)
        }
    }
}

/// Send one statement and render whatever comes back: an aligned table for
/// result sets, a rows-affected note for empty schemas, or the server's
/// coded error.
fn print_sql_outcome(conn: &mut Connection, sql: &str, out: &mut impl Write) -> Result<()> {
    match conn.sql(sql) {
        Ok(result) => {
            writeln!(out, "{}", render_table(&result.columns, &result.rows)).map_err(Error::Io)?;
            if result.complete.rows_affected != 0 {
                writeln!(out, "(rows affected: {})", result.complete.rows_affected)
                    .map_err(Error::Io)?;
            }
            Ok(())
        }
        // Errors are output, not fatal: report and stay in the loop.
        Err(e @ Error::ServerResponse { .. }) | Err(e @ Error::ConnectionFailed(_)) => {
            writeln!(out, "{}", e.display_coded()).map_err(Error::Io)?;
            Ok(())
        }
        Err(e) => Err(e),
    }
}

/// History location plus capacity for [`run`].
#[derive(Debug, Clone)]
pub struct ReplConfig {
    /// Where the file-backed history lives; `None` keeps history in memory
    /// only for this session.
    pub history_path: Option<PathBuf>,
    /// Ring capacity in entries.
    pub history_capacity: usize,
}

impl Default for ReplConfig {
    fn default() -> Self {
        Self {
            history_path: default_history_path(),
            history_capacity: HISTORY_CAPACITY,
        }
    }
}

/// `$XDG_DATA_HOME/atlas/history`, falling back to
/// `$HOME/.local/share/atlas/history`; `None` when neither is set.
///
/// See the XDG base-directory specification: an explicit `XDG_DATA_HOME`
/// must be absolute to count.
pub fn default_history_path() -> Option<PathBuf> {
    let data_home = match std::env::var_os("XDG_DATA_HOME") {
        Some(dir) if Path::new(&dir).is_absolute() => PathBuf::from(dir),
        _ => PathBuf::from(std::env::var_os("HOME")?)
            .join(".local")
            .join("share"),
    };
    Some(history_path_under(&data_home))
}

/// Join the Atlas history filename under a data-home directory (pure helper
/// so the XDG fallback logic above stays env-free and testable).
fn history_path_under(data_home: &Path) -> PathBuf {
    data_home.join("atlas").join("history")
}

/// Prompt rendering: `atlas> ` when idle, `   ..> ` on continuations.
struct AtlasPrompt {
    primary: bool,
}

impl Prompt for AtlasPrompt {
    fn render_prompt_left(&self) -> Cow<'_, str> {
        if self.primary {
            Cow::Borrowed(PRIMARY_PROMPT)
        } else {
            Cow::Borrowed(CONTINUATION_PROMPT)
        }
    }

    fn render_prompt_right(&self) -> Cow<'_, str> {
        Cow::Borrowed("")
    }

    fn render_prompt_indicator(&self, _prompt_mode: PromptEditMode) -> Cow<'_, str> {
        // The full prompt lives in `render_prompt_left`; no mode suffix.
        Cow::Borrowed("")
    }

    fn render_prompt_multiline_indicator(&self) -> Cow<'_, str> {
        Cow::Borrowed(CONTINUATION_PROMPT)
    }

    fn render_prompt_history_search_indicator(&self, search: PromptHistorySearch) -> Cow<'_, str> {
        Cow::Owned(format!("search({}) ", search.term))
    }
}

/// Run the interactive loop until `.quit`/`.exit`, Ctrl-C discard semantics,
/// or Ctrl-D (EOF).
///
/// Output goes to the locked stdout; editing is reedline's. History persists
/// per [`ReplConfig::history_path`] when available.
pub fn run(conn: &mut Connection, config: ReplConfig) -> Result<()> {
    let mut editor = Reedline::create();
    if let Some(path) = &config.history_path {
        if let Some(parent) = path.parent() {
            // Guard against relative bare filenames whose parent is "".
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let history = FileBackedHistory::with_file(config.history_capacity, path.clone())
            .map_err(|e| Error::Io(std::io::Error::other(format!("history file: {e}"))))?;
        editor = editor.with_history(Box::new(history));
    }

    let stdout = std::io::stdout();
    let mut pending = String::new();
    loop {
        let prompt = AtlasPrompt {
            primary: pending.is_empty(),
        };
        match editor.read_line(&prompt) {
            Ok(Signal::Success(line)) => {
                let flow = match plan_line(&pending, &line) {
                    Action::Accumulate(next) => {
                        pending = next;
                        Flow::Continue
                    }
                    Action::Reset => {
                        pending.clear();
                        Flow::Continue
                    }
                    action => {
                        let mut out = stdout.lock();
                        execute_action(conn, &action, &mut out)?
                    }
                };
                if flow == Flow::Exit {
                    return Ok(());
                }
            }
            Ok(Signal::CtrlC) => pending.clear(), // discard the partial statement
            Ok(Signal::CtrlD) => return Ok(()),   // EOF: exit like .quit
            // Future reedline signals are unknown to this build; keep looping.
            Ok(_) => {}
            Err(err) => {
                return Err(Error::Io(std::io::Error::other(format!(
                    "line editor: {err}"
                ))));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quit_exit_and_tables_classify_as_commands_when_buffer_is_fresh() {
        assert_eq!(plan_line("", ".quit"), Action::Quit);
        assert_eq!(plan_line("", ".exit"), Action::Quit);
        assert_eq!(plan_line("", ".tables"), Action::ListTables);
    }

    /// Whitespace around commands does not change classification, but
    /// commands only apply to fresh statements — mid-accumulation they are
    /// ordinary SQL fragments.
    #[test]
    fn commands_need_leading_dot_at_statement_start_only() {
        assert_eq!(plan_line("   ", "  .quit "), Action::Quit);
        assert_eq!(
            plan_line("select 1", ".quit"),
            Action::Accumulate("select 1 .quit".to_string())
        );
    }

    #[test]
    fn unknown_dot_commands_are_reported_verbatim() {
        assert_eq!(
            plan_line("", ".frobnicate"),
            Action::UnknownCommand(".frobnicate".to_string())
        );
    }

    #[test]
    fn statements_submit_on_trailing_semicolon() {
        assert_eq!(
            plan_line("", "select 1;"),
            Action::ExecSql("select 1;".to_string())
        );
        assert_eq!(
            plan_line("", "  select 'a' ; "),
            Action::ExecSql("  select 'a' ;".to_string())
        );
    }

    #[test]
    fn unterminated_statements_accumulate_across_lines() {
        assert_eq!(
            plan_line("", "select 1,"),
            Action::Accumulate("select 1,".to_string())
        );
        assert_eq!(
            plan_line("select 1,", "2;"),
            Action::ExecSql("select 1, 2;".to_string())
        );
    }

    #[test]
    fn bare_enter_resets_pending_fragment_and_noops_when_idle() {
        assert_eq!(plan_line("select 1,", ""), Action::Reset);
        assert_eq!(plan_line("", ""), Action::Reset);
        assert_eq!(plan_line("", "   "), Action::Reset);
    }

    /// A semicolon only submits when it ends the whole accumulated input;
    /// interior semicolons keep accumulating (one submission = one
    /// statement).
    #[test]
    fn interior_semicolon_keeps_accumulating_until_final_one() {
        assert_eq!(
            plan_line("", "select 1; select"),
            Action::Accumulate("select 1; select".to_string())
        );
        // Trailing whitespace after the final ';' still submits.
        assert_eq!(
            plan_line("", "values (1); "),
            Action::ExecSql("values (1);".to_string())
        );
    }

    #[test]
    fn history_filename_joins_under_any_data_home() {
        let path = history_path_under(Path::new("/tmp/data"));
        assert_eq!(path, PathBuf::from("/tmp/data/atlas/history"));
    }
}
