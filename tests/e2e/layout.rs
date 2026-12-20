use crate::TestSession;

fn row_of(screen: &str, text: &str) -> usize {
    screen
        .lines()
        .position(|line| line.contains(text))
        .unwrap_or_else(|| panic!("no {text:?} on screen:\n{screen}"))
}

#[test]
fn tab_list_orders_the_sidebar_and_the_tab_keys_and_hides_the_tabs_it_leaves_out() {
    let config = "[layout]\ntabs = [\"mrs\", \"issues\", \"todos\"]\n";
    let mut session = TestSession::with_config(false, 24, 120, Some(config));
    session
        .wait_for_screen_contains("Navigation", 5000)
        .expect("app starts");
    session.settle(300);

    let screen = session.emulator.get_text();
    assert!(
        row_of(&screen, "MRS") < row_of(&screen, "ISSUES"),
        "{screen}"
    );
    assert!(
        row_of(&screen, "ISSUES") < row_of(&screen, "TODOS"),
        "{screen}"
    );
    assert!(!screen.contains("PIPELINES"), "{screen}");

    session.press_keys(b"l");
    session
        .wait_for_screen_contains("Unread", 5000)
        .expect("l from Issues lands on Todos, the next listed tab");
}

#[test]
fn unknown_tab_name_is_reported_and_the_rest_of_the_list_applies() {
    let config = "[layout]\ntabs = [\"mrs\", \"pipeline\"]\n";
    let mut session = TestSession::with_config(false, 24, 120, Some(config));
    session
        .wait_for_screen_contains("1 config problem(s)", 5000)
        .expect("the unknown name is reported");

    session.settle(300);
    let screen = session.emulator.get_text();
    assert!(screen.contains("MRS"), "{screen}");
    assert!(!screen.contains("ISSUES"), "{screen}");
    assert!(!screen.contains("PIPELINES"), "{screen}");
}

#[test]
fn alt_n_toggles_the_navigation_sidebar() {
    let mut session = TestSession::new(false, 24, 120);
    session
        .wait_for_screen_contains("Navigation", 5000)
        .expect("app starts with the sidebar");

    session.send_input(b"\x1bn");
    session
        .wait_for_screen_without("Navigation", 5000)
        .expect("Alt+n hides the sidebar");

    session.send_input(b"\x1bn");
    session
        .wait_for_screen_contains("Navigation", 5000)
        .expect("Alt+n shows it again");
}
