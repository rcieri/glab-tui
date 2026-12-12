use crate::TestSession;
use std::time::{Duration, Instant};

/// Whether the app's process has ended. Leaves it unreaped (`WNOWAIT`), so
/// its pid is still the app's when `Pty::drop` kills and reaps it.
fn has_exited(session: &TestSession) -> bool {
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    let res = unsafe {
        libc::waitid(
            libc::P_PID,
            session.pty.child_pid as libc::id_t,
            &mut info,
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        )
    };
    res == 0 && unsafe { info.si_pid() } != 0
}

/// With `quit` remapped to `x`, `q` leaves the app running and `x` ends it.
/// The app reads keys in order, so the tab switch from `l` after `q` shows
/// that `q` did not quit.
#[test]
fn test_custom_quit_keybinding() {
    let config_toml = r#"
icons = "ascii"

[keybindings.global]
quit = "x"
"#;
    let mut session = TestSession::with_config(false, 24, 140, Some(config_toml));
    session
        .wait_for_screen_contains("Worktree for seven", 30000)
        .expect("app should list the issues");

    session.press_keys(b"ql");
    session
        .wait_for_screen_contains("Feature: Add pagination support", 15000)
        .expect("`q` still quits after `quit` was remapped to `x`");

    session.send_input(b"x");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !has_exited(&session) {
        assert!(
            Instant::now() < deadline,
            "`x` did not quit the app:\n{}",
            session.emulator.get_text()
        );
        session.settle(50);
    }
}

/// `z` alone is bound to nothing, so the first `z` only waits for the second
/// one. The MR list proves the sequence reached `next_tab`.
#[test]
fn test_multi_key_sequence_keybinding() {
    let config_toml = r#"
icons = "ascii"

[keybindings.global]
next_tab = "zz"
"#;
    let mut session = TestSession::with_config(false, 24, 140, Some(config_toml));
    session
        .wait_for_screen_contains("Worktree for seven", 30000)
        .expect("app should list the issues");

    session.press_keys(b"zz");

    session
        .wait_for_screen_contains("Feature: Add pagination support", 15000)
        .expect("`zz` should switch to the MRs tab");
}

#[test]
fn remapped_action_no_longer_answers_to_its_default_keys() {
    let config_toml = r#"
icons = "ascii"

[keybindings.global]
next_tab = "z"
"#;
    let mut session = TestSession::with_config(false, 24, 140, Some(config_toml));
    session
        .wait_for_screen_contains("Worktree for seven", 30000)
        .expect("app should list the issues");

    session.send_input(b"l");
    session.send_input(b"\x1b[C");
    session.settle(1_000);
    let screen = session.emulator.get_text();
    assert!(
        !screen.contains("Feature: Add pagination support"),
        "a default key of the remapped next_tab still switched tabs:\n{screen}"
    );

    session.send_input(b"z");
    session
        .wait_for_screen_contains("Feature: Add pagination support", 15000)
        .expect("`z` should switch to the MRs tab");
}

/// `scroll_top = "gg"` makes `g` wait, so `jump_to_id` on `g` only runs once
/// `keybinding_timeout_ms` passes without another key.
#[test]
fn test_single_key_that_starts_a_sequence_fires_after_the_timeout() {
    let config_toml = r#"
icons = "ascii"
keybinding_timeout_ms = 300

[keybindings.global]
scroll_top = "gg"
"#;
    let mut session = TestSession::with_config(false, 24, 140, Some(config_toml));
    session
        .wait_for_screen_contains("Worktree for seven", 30000)
        .expect("app should list the issues");

    session.send_input(b"g");

    session
        .wait_for_screen_contains("Jump to Issue/MR", 5000)
        .expect("the waiting `g` should run `jump_to_id` once the timeout passes");
}
