//! `$EDITOR` and the terminal handoff.
//!
//! Every child process that needs the terminal runs through `suspend_and_run`, or
//! `suspend_while` for several in one handoff: they pause glab-tui's own input,
//! restore the screen afterwards and, on Unix, make Ctrl+C stop only the child.

use crate::AppTerminal;
use std::ffi::OsString;
use std::io::Write;
use std::path::Path;

pub fn try_push_keyboard_enhancement_flags<W: Write>(w: &mut W) {
    if crossterm::terminal::supports_keyboard_enhancement().unwrap_or(false) {
        let _ = crossterm::execute!(
            w,
            crossterm::event::PushKeyboardEnhancementFlags(
                crossterm::event::KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
            ),
        );
    }
}

pub fn try_pop_keyboard_enhancement_flags<W: Write>(w: &mut W) {
    if crossterm::terminal::supports_keyboard_enhancement().unwrap_or(false) {
        let _ = crossterm::execute!(w, crossterm::event::PopKeyboardEnhancementFlags);
    }
}

/// `$EDITOR` opening `file_path`, at `line` when given, in the line syntax
/// of the editor's program (see [`LineSyntax`]).
pub fn editor_command(file_path: &Path, line: Option<u32>) -> std::process::Command {
    let editor = editor_command_string();
    let arguments = editor_arguments(&editor, file_path, line);
    editor_process(&editor, &arguments)
}

/// How an editor's command line names the line to open a file at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LineSyntax {
    /// `+<line> <file>`: vi, Vim, Neovim, Emacs, nano, Kakoune, micro and
    /// most other terminal editors, so it is also the fallback.
    PlusLine,
    /// `<file>:<line>`.
    PathSuffix,
    /// `--goto <file>:<line>`: VS Code and its forks.
    GotoFlag,
}

const PATH_SUFFIX_EDITORS: &[&str] = &["hx", "helix", "subl", "sublime_text", "zed", "zeditor"];
const GOTO_FLAG_EDITORS: &[&str] = &[
    "code",
    "code-insiders",
    "codium",
    "vscodium",
    "cursor",
    "windsurf",
];

impl LineSyntax {
    /// The syntax of the program `editor` (a whole `$EDITOR` value) starts.
    fn of(editor: &str) -> Self {
        let program = editor_program_name(editor);
        if PATH_SUFFIX_EDITORS.contains(&program.as_str()) {
            LineSyntax::PathSuffix
        } else if GOTO_FLAG_EDITORS.contains(&program.as_str()) {
            LineSyntax::GotoFlag
        } else {
            LineSyntax::PlusLine
        }
    }
}

/// The lowercase file stem of the program an `$EDITOR` value runs:
/// `nvim` for `/usr/bin/nvim -u x.lua`, `code` for
/// `"C:\Program Files\VS Code\bin\code.cmd" --wait` or `'code' --wait`.
fn editor_program_name(editor: &str) -> String {
    let editor = editor.trim_start();
    let program = match editor.chars().next() {
        Some(quote @ ('"' | '\'')) => editor[1..].split(quote).next().unwrap_or_default(),
        _ => editor.split_whitespace().next().unwrap_or_default(),
    };
    let file_name = program.rsplit(['/', '\\']).next().unwrap_or_default();
    let stem = match file_name.rsplit_once('.') {
        Some((stem, _extension)) if !stem.is_empty() => stem,
        _ => file_name,
    };
    stem.to_ascii_lowercase()
}

fn editor_arguments(editor: &str, file_path: &Path, line: Option<u32>) -> Vec<OsString> {
    let Some(line) = line else {
        return vec![file_path.into()];
    };
    let path_with_line = || {
        let mut argument = OsString::from(file_path);
        argument.push(format!(":{line}"));
        argument
    };
    match LineSyntax::of(editor) {
        LineSyntax::PlusLine => vec![format!("+{line}").into(), file_path.into()],
        LineSyntax::PathSuffix => vec![path_with_line()],
        LineSyntax::GotoFlag => vec!["--goto".into(), path_with_line()],
    }
}

pub fn editor_command_string() -> String {
    std::env::var("EDITOR")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            std::env::var("VISUAL")
                .ok()
                .filter(|s| !s.trim().is_empty())
        })
        .unwrap_or_else(|| "helix".to_string())
}

/// Backwards compatibility helper for callers expecting the raw editor command string.
///
/// Deprecated: prefer [`editor_command_string`] (returns a full shell command, not
/// just a binary name). This shim exists to avoid breaking any downstream callers
/// and will be removed in a future cleanup.
#[deprecated(since = "0.9.3", note = "use `editor_command_string()` instead")]
pub fn editor_name() -> String {
    editor_command_string()
}

/// Formats the raw command string passed to `cmd /S /C` on Windows.
///
/// Wraps the entire command line in an outer pair of quotes:
/// `cmd.exe /S /C "<command>"`
/// Under `cmd /S /C`, `cmd.exe` strips exactly the outermost pair of quotes,
/// leaving all inner quotes (around `$EDITOR` and around each argument) intact,
/// without inserting backslashes that corrupt file paths or fail argument parsing.
#[cfg(any(windows, test))]
pub(crate) fn windows_editor_command_string(editor: &str, arguments: &[OsString]) -> String {
    let quoted: String = arguments
        .iter()
        .map(|argument| format!(" \"{}\"", argument.to_string_lossy()))
        .collect();
    format!("\"{editor}{quoted}\"")
}

/// Creates a shell command that executes the editor string, passing the
/// arguments as positional arguments (`"$@"` on Unix, raw `/S /C` command line
/// on Windows) so arguments in `$EDITOR` (e.g. `code --wait`, `nvim -u
/// minimal.lua`, `omarchy-launch-editor --inline`) are honored without
/// breaking path escaping.
///
/// Prefer [`editor_command`] for normal use; this is exposed as `pub(crate)` for
/// unit testing of the command-building logic.
#[cfg(windows)]
pub(crate) fn editor_process(editor: &str, arguments: &[OsString]) -> std::process::Command {
    use std::os::windows::process::CommandExt;
    let mut cmd = std::process::Command::new("cmd");
    cmd.args(["/S", "/C"]);
    cmd.raw_arg(windows_editor_command_string(editor, arguments));
    cmd
}

#[cfg(not(windows))]
pub(crate) fn editor_process(editor: &str, arguments: &[OsString]) -> std::process::Command {
    let mut cmd = std::process::Command::new("sh");
    cmd.arg("-c")
        .arg(format!("{editor} \"$@\""))
        .arg("sh")
        .args(arguments);
    cmd
}

pub fn edit_in_editor(current_val: &str, terminal: &mut AppTerminal) -> Option<String> {
    edit_in_editor_with_suffix(current_val, ".md", terminal)
}

pub fn edit_in_editor_with_suffix(
    current_val: &str,
    suffix: &str,
    terminal: &mut AppTerminal,
) -> Option<String> {
    let content = edited_contents(current_val, suffix, terminal)?;
    let trimmed = content.trim().to_string();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

/// Edits a value that must come back as written: only the line breaks an
/// editor appends on save are dropped, spaces at either end are kept.
pub fn edit_value_in_editor(
    current_val: &str,
    suffix: &str,
    terminal: &mut AppTerminal,
) -> Option<String> {
    edited_contents(current_val, suffix, terminal).and_then(without_trailing_line_breaks)
}

fn without_trailing_line_breaks(mut content: String) -> Option<String> {
    let kept = content.trim_end_matches(['\r', '\n']).len();
    content.truncate(kept);
    if content.is_empty() {
        None
    } else {
        Some(content)
    }
}

/// What the editor saved over `current_val`, or `None` when it failed.
fn edited_contents(current_val: &str, suffix: &str, terminal: &mut AppTerminal) -> Option<String> {
    let mut tmp = tempfile::Builder::new().suffix(suffix).tempfile().ok()?;
    std::io::Write::write_all(&mut tmp, current_val.as_bytes()).ok()?;
    let file_path = tmp.into_temp_path();

    let mut editor = editor_command(&file_path, None);
    let status = suspend_and_run(&mut editor, terminal).ok()?;
    if !status.success() {
        return None;
    }
    std::fs::read_to_string(&file_path).ok()
}

/// Shows `content` in the editor through a temp file named after `prefix`.
/// The file is left in place: an editor that returns before reading it
/// (`code` without `--wait`) would otherwise find it gone.
pub fn view_in_editor(
    content: &str,
    prefix: &str,
    terminal: &mut AppTerminal,
) -> std::io::Result<()> {
    let mut tmp = tempfile::Builder::new()
        .prefix(prefix)
        .suffix(".txt")
        .tempfile()?;
    tmp.write_all(content.as_bytes())?;
    let file_path = tmp.into_temp_path().keep()?;
    open_in_editor(&file_path, None, terminal)
}

/// Opens `file_path` in the editor, at `line` when given. A non-zero exit is
/// reported as an error so a missing editor binary does not fail silently.
pub fn open_in_editor(
    file_path: &Path,
    line: Option<u32>,
    terminal: &mut AppTerminal,
) -> std::io::Result<()> {
    let status = suspend_and_run(&mut editor_command(file_path, line), terminal)?;
    if status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other(format!(
            "`{}` exited with {status}",
            editor_command_string()
        )))
    }
}

/// Hands the terminal to `command` until it exits, with inherited stdio.
pub fn suspend_and_run(
    command: &mut std::process::Command,
    terminal: &mut AppTerminal,
) -> std::io::Result<std::process::ExitStatus> {
    suspend_while(terminal, || {
        command
            .stdin(std::process::Stdio::inherit())
            .stdout(std::process::Stdio::inherit())
            .stderr(std::process::Stdio::inherit())
            .status()
    })?
}

/// Runs `foreground` with the terminal handed over: pauses the event reader,
/// leaves the alternate screen and raw mode, then restores the TUI and drops
/// keypresses typed meanwhile. One handoff can cover several processes.
pub fn suspend_while<T>(
    terminal: &mut AppTerminal,
    foreground: impl FnOnce() -> T,
) -> std::io::Result<T> {
    crate::event::PAUSED.store(true, std::sync::atomic::Ordering::Relaxed);
    std::thread::sleep(std::time::Duration::from_millis(50));

    let result = leave_tui().map(|()| {
        let _interrupts = InterruptGuard::install();
        foreground()
    });

    // Restore terminal for the TUI. Each operation is best-effort: even if one
    // fails we attempt the next — all three are independent raw-mode gates.
    let mut stdout = std::io::stdout();
    let _ = crossterm::terminal::enable_raw_mode();
    let _ = crossterm::execute!(
        stdout,
        crossterm::terminal::EnterAlternateScreen,
        crossterm::event::EnableMouseCapture,
    );
    try_push_keyboard_enhancement_flags(&mut stdout);
    while crossterm::event::poll(std::time::Duration::from_secs(0)).unwrap_or(false) {
        let _ = crossterm::event::read();
    }
    let _ = terminal.clear();
    crate::event::PAUSED.store(false, std::sync::atomic::Ordering::Relaxed);

    result
}

/// Keeps Ctrl+C and Ctrl+\ from killing the TUI while a foreground child
/// has the terminal: leaving raw mode re-enables ISIG, and the TUI shares the
/// child's process group. A no-op handler rather than SIG_IGN, because exec
/// resets handlers to the default, so the child still gets the signal.
#[cfg(unix)]
struct InterruptGuard {
    previous: Vec<(libc::c_int, libc::sigaction)>,
}

#[cfg(unix)]
impl InterruptGuard {
    fn install() -> Self {
        extern "C" fn ignore(_: libc::c_int) {}
        let mut previous = Vec::new();
        for signal in [libc::SIGINT, libc::SIGQUIT] {
            // SAFETY: both structs are fully initialised before use, and the
            // handler does nothing, so it is async-signal-safe.
            unsafe {
                let mut action: libc::sigaction = std::mem::zeroed();
                action.sa_sigaction = ignore as extern "C" fn(libc::c_int) as usize;
                libc::sigemptyset(&mut action.sa_mask);
                let mut old: libc::sigaction = std::mem::zeroed();
                if libc::sigaction(signal, &action, &mut old) == 0 {
                    previous.push((signal, old));
                }
            }
        }
        Self { previous }
    }
}

#[cfg(unix)]
impl Drop for InterruptGuard {
    fn drop(&mut self) {
        for (signal, old) in &self.previous {
            // SAFETY: restores a disposition previously returned by sigaction.
            unsafe {
                libc::sigaction(*signal, old, std::ptr::null_mut());
            }
        }
    }
}

#[cfg(not(unix))]
struct InterruptGuard;

#[cfg(not(unix))]
impl InterruptGuard {
    fn install() -> Self {
        Self
    }
}

fn leave_tui() -> std::io::Result<()> {
    crossterm::terminal::disable_raw_mode()?;
    let mut stdout = std::io::stdout();
    try_pop_keyboard_enhancement_flags(&mut stdout);
    crossterm::execute!(
        stdout,
        crossterm::terminal::LeaveAlternateScreen,
        crossterm::event::DisableMouseCapture,
        crossterm::cursor::Show,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn editor_process_preserves_arguments_and_passes_file_as_positional_arg() {
        let file_path = Path::new("/tmp/test note.md");
        let cmd = editor_process("nvim -u minimal.lua --clean", &[file_path.into()]);
        if cfg!(windows) {
            assert_eq!(cmd.get_program(), "cmd");
            let args: Vec<&std::ffi::OsStr> = cmd.get_args().collect();
            assert_eq!(args[0], "/S");
            assert_eq!(args[1], "/C");
            assert_eq!(
                args[2],
                "\"nvim -u minimal.lua --clean \"/tmp/test note.md\"\""
            );
            assert_eq!(args.len(), 3, "raw /S /C command line on Windows");
        } else {
            assert_eq!(cmd.get_program(), "sh");
            let args: Vec<&std::ffi::OsStr> = cmd.get_args().collect();
            assert_eq!(args[0], "-c");
            assert_eq!(args[1], "nvim -u minimal.lua --clean \"$@\"");
            assert_eq!(args[2], "sh");
            assert_eq!(args[3], file_path.as_os_str());
        }
    }

    #[test]
    fn an_edited_value_keeps_its_edge_spaces_and_loses_only_the_appended_line_breaks() {
        let kept = |saved: &str| without_trailing_line_breaks(saved.to_string());
        assert_eq!(kept(" token \n").as_deref(), Some(" token "));
        assert_eq!(
            kept("\tline one\nline two\r\n\n").as_deref(),
            Some("\tline one\nline two")
        );
        assert_eq!(kept("   ").as_deref(), Some("   "));
        assert_eq!(kept("\r\n"), None);
    }

    #[test]
    fn windows_editor_command_string_preserves_inner_quotes_under_cmd_s_c() {
        let file_path = Path::new(r"C:\Users\User Name\AppData\Local\Temp\test note.md");
        let raw = windows_editor_command_string("code --wait", &[file_path.into()]);
        assert_eq!(
            raw,
            "\"code --wait \"C:\\Users\\User Name\\AppData\\Local\\Temp\\test note.md\"\""
        );

        let quoted_editor = windows_editor_command_string(
            "\"C:\\Program Files\\Microsoft VS Code\\bin\\code.cmd\" --wait",
            &["--goto".into(), file_path.into()],
        );
        assert_eq!(
            quoted_editor,
            "\"\"C:\\Program Files\\Microsoft VS Code\\bin\\code.cmd\" --wait \"--goto\" \"C:\\Users\\User Name\\AppData\\Local\\Temp\\test note.md\"\""
        );
    }

    #[test]
    fn editor_arguments_name_the_line_in_each_editors_syntax() {
        let file = Path::new("/repo/src/lib.rs");
        let arguments = |editor: &str| -> Vec<String> {
            editor_arguments(editor, file, Some(12))
                .into_iter()
                .map(|argument| argument.to_string_lossy().into_owned())
                .collect()
        };

        assert_eq!(arguments("nvim"), ["+12", "/repo/src/lib.rs"]);
        assert_eq!(
            arguments("/usr/bin/vim -u NONE"),
            ["+12", "/repo/src/lib.rs"]
        );
        assert_eq!(arguments("emacsclient -t"), ["+12", "/repo/src/lib.rs"]);
        assert_eq!(
            arguments("my-launcher --inline"),
            ["+12", "/repo/src/lib.rs"]
        );
        assert_eq!(arguments("hx"), ["/repo/src/lib.rs:12"]);
        assert_eq!(arguments("helix"), ["/repo/src/lib.rs:12"]);
        assert_eq!(arguments("zed --wait"), ["/repo/src/lib.rs:12"]);
        assert_eq!(arguments("code --wait"), ["--goto", "/repo/src/lib.rs:12"]);
        assert_eq!(
            arguments("\"C:\\Program Files\\Microsoft VS Code\\bin\\Code.cmd\" --wait"),
            ["--goto", "/repo/src/lib.rs:12"]
        );
        assert_eq!(
            arguments("'/opt/VS Code/bin/code' --wait"),
            ["--goto", "/repo/src/lib.rs:12"]
        );
        assert_eq!(arguments("'hx'"), ["/repo/src/lib.rs:12"]);
    }

    #[test]
    fn editor_arguments_without_a_line_are_the_file_alone() {
        let file = Path::new("/repo/notes.md");
        assert_eq!(
            editor_arguments("code --wait", file, None),
            [OsString::from("/repo/notes.md")]
        );
    }

    #[test]
    fn editor_command_string_falls_back_when_editor_is_empty() {
        let _guard = crate::config::lock_test_env();
        let prev_editor = std::env::var("EDITOR").ok();
        let prev_visual = std::env::var("VISUAL").ok();

        // 1. When EDITOR is whitespace, fall back to VISUAL
        unsafe {
            std::env::set_var("EDITOR", "   ");
            std::env::set_var("VISUAL", "code --wait");
        }
        assert_eq!(editor_command_string(), "code --wait");

        // 2. When both are empty/whitespace, fall back to default "helix"
        unsafe {
            std::env::set_var("EDITOR", "");
            std::env::set_var("VISUAL", " ");
        }
        assert_eq!(editor_command_string(), "helix");

        // 3. When EDITOR has a command with flags, it is returned
        unsafe {
            std::env::set_var("EDITOR", "omarchy-launch-editor --inline");
        }
        assert_eq!(editor_command_string(), "omarchy-launch-editor --inline");

        // Restore original env
        unsafe {
            match prev_editor {
                Some(v) => std::env::set_var("EDITOR", v),
                None => std::env::remove_var("EDITOR"),
            }
            match prev_visual {
                Some(v) => std::env::set_var("VISUAL", v),
                None => std::env::remove_var("VISUAL"),
            }
        }
    }
}
