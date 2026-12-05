//! Filter presets (`F`): switching to a preset from `config.toml` and saving
//! the current view as a new one, through the real binary.

use crate::TestSession;

const CONFIG: &str = r#"
[[filter_presets.issues]]
name = "only eight"
search = "eight"
"#;

fn issues_list(session: &TestSession) -> String {
    session
        .emulator
        .get_text()
        .lines()
        .take_while(|line| !line.contains("Terminal"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn a_preset_from_the_config_narrows_the_list_and_the_view_saves_as_a_new_one() {
    let mut session = TestSession::with_config(false, 30, 120, Some(CONFIG));
    session
        .wait_for_screen_contains("Worktree for seven", 30000)
        .unwrap();

    session.press_keys(b"F");
    session
        .wait_for_screen_contains("+ Save current view as", 5000)
        .unwrap();
    session.press_keys(b"j\r");
    session.wait_for_screen_contains("FILTERED", 5000).unwrap();
    session.settle(300);
    let list = issues_list(&session);
    assert!(list.contains("Worktree for eight"), "screen:\n{list}");
    assert!(!list.contains("Worktree for seven"), "screen:\n{list}");

    session.press_keys(b"F\r");
    session
        .wait_for_screen_contains("Save Filter Preset As", 5000)
        .unwrap();
    session.press_keys(b"copy\r");
    session
        .wait_for_screen_contains("Saved filter preset \"copy\"", 5000)
        .unwrap();

    let saved = std::fs::read_to_string(
        session
            .sandbox
            .config_dir
            .join("glab-tui")
            .join("config.toml"),
    )
    .unwrap();
    assert_eq!(
        saved,
        "[[filter_presets.issues]]\nname = \"only eight\"\nsearch = \"eight\"\n\n\
         [[filter_presets.issues]]\nname = \"copy\"\nsearch = \"eight\"\n"
    );
}
