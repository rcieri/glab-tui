//! End-to-end coverage for the Keys tab on both hosts: both sections list
//! with their fingerprints, a key of `~/.ssh` or of the GPG keyring is added
//! with its title prefilled, and a delete asks with the fingerprint.
//!
//! The sandbox HOME holds `.ssh/id_work.pub`, the key the server lists as
//! `work-laptop`, and `.ssh/id_new.pub`, one it lacks (comment
//! `rc@example.com`). The mock `gpg` lists the keyring (`3AA5C343...`, which
//! the server has, and `0F0F0F0F...`, which it lacks). The mocks keep the key
//! file an add was given in `<log>.added.ssh` / `<log>.added.gpg`.
//!
//! GitHub lists two authentication keys and one signing key, GitLab three keys
//! with one usage each. Both hosts show three SSH rows and one GPG row.

use crate::{Sandbox, TestSession};

const WORK_KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIHzlhNEe/cI2qV2NKWnq5nIFBBz+8uVIw4vA1EFys22L work-laptop\n";
const NEW_KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIImL2q9YoKLUuF7pHajCMw+pLEL9ZPWqFwxWs0pDJNuq rc@example.com\n";
const WORK_FINGERPRINT_ABBREVIATED: &str = "SHA256:Lh3yz…wvj0";
const HOME_FINGERPRINT: &str = "SHA256:NsSenJJQgNFdsSPsBvfFZV7TPFmGQUaNpBCDF61tQD8";
const LOCAL_LINE: &str = "Local: id_new.pub missing · id_work.pub = work-laptop · gpg AAAABBBB…7BD2 present · gpg 12345678…0F0F missing";

/// Waits until one screen holds every string of `needles`. A frame reaches
/// the PTY in several reads on some platforms, so waiting for one string and
/// then reading another cell of the same frame can find it undrawn.
fn wait_for_all(session: &mut TestSession, needles: &[&str]) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let screen = session.emulator.get_text();
        if needles.iter().all(|needle| screen.contains(needle)) {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the screen never held {needles:?}:\n{screen}"
        );
        session.settle(10);
    }
}

/// The key file the mock was given, once its add ran.
fn uploaded_key(session: &mut TestSession, kind: &str) -> String {
    let added = session
        .sandbox
        .log_path
        .with_extension(format!("log.added.{kind}"));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !added.exists() && std::time::Instant::now() < deadline {
        session.settle(20);
    }
    std::fs::read_to_string(&added).expect("the mock kept the uploaded file")
}

fn keys_session(is_github: bool) -> TestSession {
    keys_session_with_env(is_github, &[])
}

fn keys_session_with_env(is_github: bool, env: &[(&str, &str)]) -> TestSession {
    let sandbox = Sandbox::new(is_github).unwrap();
    let ssh_dir = sandbox.home_dir.join(".ssh");
    std::fs::create_dir_all(&ssh_dir).unwrap();
    std::fs::write(ssh_dir.join("id_work.pub"), WORK_KEY).unwrap();
    std::fs::write(ssh_dir.join("id_new.pub"), NEW_KEY).unwrap();
    std::fs::write(
        ssh_dir.join("id_new"),
        "-----BEGIN OPENSSH PRIVATE KEY-----\n",
    )
    .unwrap();
    let mut session = TestSession::launch_with_args(sandbox, 44, 200, &["--tab", "keys"], env);
    wait_for_all(
        &mut session,
        &["home-desktop", "ci-", LOCAL_LINE, "valid", "Enter show key"],
    );
    session
}

#[test]
fn github_reads_every_page_of_a_long_key_list() {
    let mut session = keys_session_with_env(true, &[("TEST_GH_FULL_GPG_PAGE", "1")]);

    wait_for_all(&mut session, &["GPG keys 101"]);
    session
        .wait_for_cli_call("gh api user/gpg_keys?per_page=100&page=2\n", 10_000)
        .expect("a full first page is followed by the next one");
}

fn line_with<'a>(screen: &'a str, needle: &str) -> &'a str {
    screen
        .lines()
        .find(|line| line.contains(needle))
        .unwrap_or_else(|| panic!("no line contains {needle:?}:\n{screen}"))
}

/// Waits for the delete dialog, whole: its title and the line naming the
/// key's identifier, `label` (`Fingerprint:`, `Key ID:`) then `identity`.
fn confirm_dialog(session: &mut TestSession, title: &str, label: &str, identity: &str) {
    wait_for_all(session, &[title, label, identity, "[ Cancel ]"]);
}

/// Checks what both hosts show alike and returns the screen for the checks
/// of one host.
fn lists_both_sections_with_fingerprints_and_the_local_line(
    is_github: bool,
    account: &str,
) -> String {
    let session = keys_session(is_github);
    let screen = session.emulator.get_text();

    assert!(screen.contains(account), "{screen}");
    assert!(screen.contains("SSH keys 3"), "{screen}");
    let work = line_with(&screen, "work-laptop");
    assert!(work.contains("ed25519"), "{work}");
    assert!(work.contains(WORK_FINGERPRINT_ABBREVIATED), "{work}");
    assert!(line_with(&screen, "ci-").contains("rsa-2048"), "{screen}");
    assert!(screen.contains("GPG keys 1"), "{screen}");
    let gpg = line_with(&screen, "3AA5C34371567BD2");
    assert!(gpg.contains("rc@example.com"), "{gpg}");
    assert!(gpg.contains("valid"), "{gpg}");
    assert!(screen.contains(LOCAL_LINE), "{screen}");
    screen
}

#[test]
fn github_lists_both_sections_with_fingerprints_and_the_local_line() {
    let screen =
        lists_both_sections_with_fingerprints_and_the_local_line(true, "octocat@github.com");
    assert!(
        line_with(&screen, "ci-signing").contains("sign"),
        "{screen}"
    );
    assert!(
        line_with(&screen, "rc@example.com").contains("verified"),
        "{screen}"
    );
}

#[test]
fn gitlab_lists_both_sections_with_fingerprints_and_the_local_line() {
    let screen =
        lists_both_sections_with_fingerprints_and_the_local_line(false, "test-user@gitlab.com");
    assert!(
        line_with(&screen, "ci-deploy").contains("expired"),
        "{screen}"
    );
    assert!(
        line_with(&screen, "home-desktop").contains("never"),
        "{screen}"
    );
    assert!(
        line_with(&screen, "work-laptop").contains("auth+sign"),
        "{screen}"
    );
}

fn adds_a_key_of_ssh_dir_with_the_comment_as_title(is_github: bool, host_cli: &str) {
    let mut session = keys_session(is_github);
    let key_path = session.sandbox.home_dir.join(".ssh").join("id_new.pub");

    session.press_keys(b"a");
    wait_for_all(
        &mut session,
        &[
            "Add SSH key from file",
            "id_new.pub",
            "(on the server as work-laptop)",
        ],
    );
    let screen = session.emulator.get_text();
    assert!(
        line_with(&screen, "id_work.pub").contains("(on the server as work-laptop)"),
        "{screen}"
    );
    assert!(
        !screen.contains("id_new  "),
        "a private key is offered:\n{screen}"
    );

    session.press_keys(b"\r");
    wait_for_all(&mut session, &["SSH key title"]);
    let screen = session.emulator.get_text();
    let title_line = screen
        .lines()
        .skip_while(|line| !line.contains("SSH key title"))
        .find(|line| line.contains("rc@example.com"));
    assert!(
        title_line.is_some(),
        "the title is prefilled from the key comment:\n{screen}"
    );
    session.press_keys(b"\r");

    session
        .wait_for_cli_call(
            &format!(
                "{host_cli} ssh-key add {} --title rc@example.com\n",
                key_path.display()
            ),
            10_000,
        )
        .expect("the key is added by path with its title");
    let calls = session.get_cli_calls();
    assert!(
        !calls.contains(NEW_KEY.trim()),
        "key material in a call:\n{calls}"
    );
}

#[test]
fn github_adds_a_key_of_ssh_dir_with_the_comment_as_title() {
    adds_a_key_of_ssh_dir_with_the_comment_as_title(true, "gh");
}

#[test]
fn gitlab_adds_a_key_of_ssh_dir_with_the_comment_as_title() {
    adds_a_key_of_ssh_dir_with_the_comment_as_title(false, "glab");
}

/// Linux only: macOS refuses such file names.
#[cfg(target_os = "linux")]
fn adds_a_key_whose_file_name_is_not_utf8(is_github: bool) {
    use std::os::unix::ffi::OsStrExt;

    let sandbox = Sandbox::new(is_github).unwrap();
    let ssh_dir = sandbox.home_dir.join(".ssh");
    std::fs::create_dir_all(&ssh_dir).unwrap();
    std::fs::write(
        ssh_dir.join(std::ffi::OsStr::from_bytes(b"id_\xff.pub")),
        NEW_KEY,
    )
    .unwrap();
    let mut session = TestSession::launch_with_args(sandbox, 44, 200, &["--tab", "keys"], &[]);
    wait_for_all(&mut session, &[".pub missing", "Enter show key"]);

    session.press_keys(b"a");
    wait_for_all(&mut session, &["Add SSH key from file"]);
    session.press_keys(b"\r");
    wait_for_all(&mut session, &["SSH key title"]);
    session.press_keys(b"\r");

    assert_eq!(uploaded_key(&mut session, "ssh"), NEW_KEY);
}

#[cfg(target_os = "linux")]
#[test]
fn github_adds_a_key_whose_file_name_is_not_utf8() {
    adds_a_key_whose_file_name_is_not_utf8(true);
}

#[cfg(target_os = "linux")]
#[test]
fn gitlab_adds_a_key_whose_file_name_is_not_utf8() {
    adds_a_key_whose_file_name_is_not_utf8(false);
}

#[test]
fn a_key_the_account_already_has_is_not_added_again() {
    let mut session = keys_session(false);

    session.press_keys(b"aj\r");

    session
        .wait_for_screen_contains("already on the account (work-laptop)", 5_000)
        .expect("the duplicate is refused");
    session.settle(300);
    assert!(
        !session.get_cli_calls().contains("ssh-key add"),
        "{}",
        session.get_cli_calls()
    );
}

fn deletes_after_a_confirmation_showing_the_fingerprint(is_github: bool, delete_call: &str) {
    let mut session = keys_session(is_github);

    session.press_keys(b"jd");
    confirm_dialog(
        &mut session,
        "Delete SSH key 'home-desktop'",
        "Fingerprint:",
        HOME_FINGERPRINT,
    );

    session.press_keys(b"\x1b");
    session.settle(500);
    assert!(
        !session.get_cli_calls().contains("DELETE"),
        "cancelling deleted the key:\n{}",
        session.get_cli_calls()
    );

    session.press_keys(b"d");
    confirm_dialog(
        &mut session,
        "Delete SSH key 'home-desktop'",
        "Fingerprint:",
        HOME_FINGERPRINT,
    );
    session.press_keys(b"h\r");
    session
        .wait_for_cli_call(delete_call, 10_000)
        .expect("confirming deletes the highlighted key");
}

#[test]
fn github_deletes_after_a_confirmation_showing_the_fingerprint() {
    deletes_after_a_confirmation_showing_the_fingerprint(true, "gh api -X DELETE user/keys/102\n");
}

#[test]
fn gitlab_deletes_after_a_confirmation_showing_the_fingerprint() {
    deletes_after_a_confirmation_showing_the_fingerprint(
        false,
        "glab api -X DELETE user/keys/12\n",
    );
}

/// GitHub keeps signing keys apart from authentication keys.
#[test]
fn github_deletes_a_signing_key_through_its_own_endpoint() {
    let mut session = keys_session(true);

    session.press_keys(b"jjd");
    confirm_dialog(
        &mut session,
        "Delete SSH key 'ci-signing'",
        "Fingerprint:",
        "SHA256:TopYQ",
    );
    session.press_keys(b"h\r");

    session
        .wait_for_cli_call("gh api -X DELETE user/ssh_signing_keys/201\n", 10_000)
        .expect("a signing key is deleted through user/ssh_signing_keys");
}

fn adds_a_key_of_the_keyring_through_a_file(is_github: bool) {
    let mut session = keys_session(is_github);

    session.press_keys(b"Ja");
    wait_for_all(
        &mut session,
        &[
            "Add GPG key from keyring",
            "0F0F0F0F0F0F0F0F",
            "(on the server)",
        ],
    );
    let screen = session.emulator.get_text();
    assert!(
        line_with(&screen, "3AA5C34371567BD2").contains("(on the server)"),
        "{screen}"
    );
    session.press_keys(b"j\r");

    session
        .wait_for_cli_call("gpg-key add ", 10_000)
        .expect("the exported key is added");
    let content = uploaded_key(&mut session, "gpg");
    assert!(
        content.contains("exported-1234567890ABCDEF12340F0F0F0F0F0F0F0F"),
        "{content}"
    );
    assert!(
        !session.get_cli_calls().contains("exported-"),
        "key material in a call:\n{}",
        session.get_cli_calls()
    );

    session.press_keys(b"l");
    wait_for_all(&mut session, &["┌ Terminal ─", "gpg-key add"]);
    let log = session.emulator.get_text();
    assert!(
        !log.contains("--export"),
        "the export, whose output is the key, is logged:\n{log}"
    );
}

#[test]
fn github_adds_a_key_of_the_keyring_through_a_file() {
    adds_a_key_of_the_keyring_through_a_file(true);
}

#[test]
fn gitlab_adds_a_key_of_the_keyring_through_a_file() {
    adds_a_key_of_the_keyring_through_a_file(false);
}

#[test]
fn github_deletes_a_gpg_key_after_a_confirmation_naming_its_key_id() {
    let mut session = keys_session(true);

    session.press_keys(b"Jd");
    confirm_dialog(
        &mut session,
        "Delete GPG key '3AA5C34371567BD2'",
        "Key ID:",
        "3AA5C34371567BD2",
    );
    session.press_keys(b"h\r");

    session
        .wait_for_cli_call("gh api -X DELETE user/gpg_keys/301\n", 10_000)
        .expect("confirming deletes the key by its server id");
}

#[test]
fn gitlab_deletes_a_gpg_key_after_a_confirmation_showing_its_fingerprint() {
    let mut session = keys_session(false);

    session.press_keys(b"Jd");
    confirm_dialog(
        &mut session,
        "Delete GPG key '3AA5C34371567BD2'",
        "Fingerprint:",
        "AAAABBBBCCCCDDDDEEEE3AA5C34371567BD2",
    );
    session.press_keys(b"h\r");

    session
        .wait_for_cli_call("glab api -X DELETE user/gpg_keys/7\n", 10_000)
        .expect("confirming deletes the key by its server id");
}
