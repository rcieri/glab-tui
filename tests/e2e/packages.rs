//! End-to-end coverage for the Packages tab on both hosts: the list, opening
//! a package's versions, copying an install command, deleting a version
//! after a confirmation and, on GitLab, downloading a generic version.
//!
//! The mock `glab` serves `tests/fixtures/packages.json` (GitLab lists a
//! package per version: the generic `glab-tui` 0.9.2 and 0.9.3, and the npm
//! `app-frontend` 2.14.0), the files of generic packages 10 and 11
//! (`package_files_<id>.json`, 0.9.3 has two) and one container repository
//! with the tags `latest` and `v2`. The package rows are newest first:
//! `glab-tui`, `app-frontend`, then the container `app/runner`.
//!
//! The mock `gh` serves the packages of `test-owner` by type: the npm
//! `tool` (1.1.0 and 1.0.0) and the container `image` of this repository,
//! and an npm package of another repository the tab must leave out.

use crate::custom_keybindings::wait_for_file_to_exist;
use crate::{Sandbox, TestSession};

const REDRAW_WINDOW_MS: u64 = 500;

const GITLAB_LIST_CALL: &str = "glab api /projects/test-owner%2Ftest-repo/packages?order_by=created_at&sort=desc&per_page=100&page=1";
const GITLAB_CONTAINER_CALL: &str = "glab api /projects/test-owner%2Ftest-repo/registry/repositories?tags=true&tags_count=true&per_page=100";

/// The Packages tab opened first, with the mocks steered by `envs`, before
/// anything is listed.
fn launch_packages_tab(is_github: bool, envs: &[(&str, &str)]) -> TestSession {
    launch_packages_tab_with_config(is_github, "", envs)
}

/// `launch_packages_tab` with `config` added to the config file.
fn launch_packages_tab_with_config(
    is_github: bool,
    config: &str,
    envs: &[(&str, &str)],
) -> TestSession {
    let sandbox = Sandbox::new(is_github).expect("sandbox");
    let config_dir = sandbox.config_dir.join("glab-tui");
    std::fs::create_dir_all(&config_dir).expect("config dir");
    std::fs::write(
        config_dir.join("config.toml"),
        format!("active_tab = \"packages\"\n{config}"),
    )
    .expect("config");
    TestSession::launch(sandbox, 40, 160, envs)
}

/// The Packages tab opened first, with the mocks steered by `envs`.
fn packages_session_with_envs(is_github: bool, envs: &[(&str, &str)]) -> TestSession {
    let mut session = launch_packages_tab(is_github, envs);
    let first_package = if is_github { "tool" } else { "glab-tui" };
    session
        .wait_for_screen_contains(first_package, 30000)
        .expect("the Packages tab lists the fixture packages");
    session.settle(REDRAW_WINDOW_MS);
    session
}

fn packages_session(is_github: bool) -> TestSession {
    packages_session_with_envs(is_github, &[])
}

fn confirm_dialog(session: &mut TestSession, title: &str) {
    session
        .wait_for_screen_contains(title, 5000)
        .expect("deleting asks for confirmation");
    session.press_keys(b"h\r");
}

fn row_of<'a>(screen: &'a str, name: &str) -> &'a str {
    screen
        .lines()
        .find(|line| line.contains(name))
        .unwrap_or_else(|| panic!("no row names {name}:\n{screen}"))
}

#[test]
fn gitlab_lists_a_row_per_package_with_its_latest_version() {
    let session = packages_session(false);

    let screen = session.emulator.get_text();
    let generic = row_of(&screen, "glab-tui");
    assert!(
        generic.contains("generic") && generic.contains("0.9.3"),
        "the generic package shows its newest version:\n{screen}"
    );
    assert!(
        generic.split_whitespace().any(|word| word == "2"),
        "the generic package counts its two versions:\n{screen}"
    );
    let npm = row_of(&screen, "app-frontend");
    assert!(
        npm.contains("npm") && npm.contains("2.14.0"),
        "the npm package shows its version:\n{screen}"
    );
    let container = row_of(&screen, "app/runner");
    assert!(
        container.contains("container") && container.contains("latest"),
        "a container repository shows its latest tag as its version:\n{screen}"
    );
    let calls = session.get_cli_calls();
    assert!(calls.contains(GITLAB_LIST_CALL), "calls:\n{calls}");
    assert!(calls.contains(GITLAB_CONTAINER_CALL), "calls:\n{calls}");
}

#[test]
fn gitlab_lists_the_packages_of_a_project_whose_container_registry_is_off() {
    let session = packages_session_with_envs(false, &[("TEST_GLAB_REGISTRY_DISABLED", "1")]);

    let screen = session.emulator.get_text();
    assert!(
        screen.contains("app-frontend") && !screen.contains("app/runner"),
        "the packages list without containers:\n{screen}"
    );
    assert!(
        !screen.contains("Failed to fetch packages"),
        "a turned-off registry is no error:\n{screen}"
    );
}

#[test]
fn gitlab_lists_the_containers_of_a_project_whose_package_registry_is_off() {
    let mut session = launch_packages_tab(false, &[("TEST_GLAB_PACKAGES_DISABLED", "1")]);

    session
        .wait_for_screen_contains("app/runner", 30000)
        .expect("the container repositories are still listed");
    session.settle(REDRAW_WINDOW_MS);
    let screen = session.emulator.get_text();
    assert!(
        !screen.contains("app-frontend") && !screen.contains("Failed to fetch packages"),
        "a turned-off package registry lists no packages and is no error:\n{screen}"
    );
}

#[test]
fn gitlab_container_registry_failure_fails_the_packages_fetch() {
    let mut session = launch_packages_tab(
        false,
        &[("TEST_GLAB_FAIL_MATCH", "/registry/repositories?")],
    );

    session
        .wait_for_screen_contains("Failed to fetch packages", 30000)
        .expect("a registry failure other than a turned-off registry is reported");
    assert!(
        !session.emulator.get_text().contains("app-frontend"),
        "no partial list is shown as complete"
    );
}

#[test]
fn gitlab_enter_opens_versions_with_the_files_of_a_generic_package() {
    let mut session = packages_session(false);

    session.send_input(b"\r");
    session
        .wait_for_screen_contains("glab-tui-aarch64-darwin.tar.gz", 15000)
        .expect("Enter lists the files of the newest versions");

    let screen = session.emulator.get_text();
    let newest_file = row_of(&screen, "glab-tui-x86_64-linux.tar.gz");
    assert!(
        newest_file.contains("4.1 MB"),
        "the newest version's file shows its size:\n{screen}"
    );
    assert!(
        screen.contains("0.9.2"),
        "the older version is listed:\n{screen}"
    );
    for package_id in [11, 10] {
        session
            .wait_for_cli_call(
                &format!(
                    "glab api /projects/test-owner%2Ftest-repo/packages/{package_id}/package_files?per_page=100&page=1"
                ),
                5000,
            )
            .expect("the files of each drawn version are listed");
    }

    session.send_input(b"\r");
    session
        .wait_for_screen_without("glab-tui-aarch64-darwin.tar.gz", 5000)
        .expect("Enter on the package again closes its versions");
}

#[test]
fn gitlab_refresh_lists_the_files_of_open_versions_again() {
    let mut session = packages_session(false);
    session.send_input(b"\r");
    let listing =
        "glab api /projects/test-owner%2Ftest-repo/packages/11/package_files?per_page=100&page=1";
    session
        .wait_for_cli_call(listing, 15000)
        .expect("Enter lists the files of the newest version");

    session.send_input(b"\x12");

    session
        .wait_for_cli_call_count(listing, 2, 15000)
        .expect("a refresh lists the files of the open versions again");
}

#[test]
fn gitlab_lists_the_files_of_a_version_past_its_first_page() {
    let mut session = packages_session_with_envs(false, &[("TEST_GLAB_FULL_FILE_PAGE", "1")]);

    session.send_input(b"\r");
    session
        .wait_for_cli_call(
            "glab api /projects/test-owner%2Ftest-repo/packages/11/package_files?per_page=100&page=2",
            15000,
        )
        .expect("a full first page is followed by the next");
    session
        .wait_for_screen_contains("12 MB", 15000)
        .expect("the files of page 2 count in the package's size");
    let calls = session.get_cli_calls();
    assert!(
        !calls.contains("package_files?per_page=100&page=3"),
        "a short page ends the listing:\n{calls}"
    );
}

#[test]
fn gitlab_marks_the_version_count_of_a_cut_list_as_a_minimum() {
    let mut session = launch_packages_tab(false, &[("TEST_GLAB_FULL_PACKAGE_PAGES", "1")]);

    session
        .wait_for_screen_contains("500+", 30000)
        .expect("a list cut at its last page counts at least the versions read");
    let calls = session.get_cli_calls();
    assert!(
        calls.contains("&per_page=100&page=5") && !calls.contains("&per_page=100&page=6"),
        "the list is read up to its page limit:\n{calls}"
    );

    session.send_input(b"\r");
    session
        .wait_for_screen_contains("497 more versions, older ones may not be loaded", 5000)
        .expect("the last line under the package says the list was cut");
}

#[test]
fn gitlab_container_tags_are_the_versions_of_a_repository() {
    let mut session = packages_session(false);

    session.press_keys(b"jj\r");
    session
        .wait_for_screen_contains("v2", 5000)
        .expect("Enter lists the tags of the container repository");

    let screen = session.emulator.get_text();
    assert!(
        screen.contains("latest") && screen.contains("v2"),
        "both tags are listed:\n{screen}"
    );
}

#[test]
fn gitlab_copy_key_puts_the_install_command_of_the_package_type_on_the_clipboard() {
    let mut session = packages_session(false);

    session.press_keys(b"jy");

    session
        .wait_for_screen_contains("npm install app-frontend@2.14.0", 5000)
        .expect("y copies the install command, or names it when the clipboard is unavailable");
}

#[test]
fn gitlab_delete_removes_the_selected_version_after_confirmation() {
    let mut session = packages_session(false);
    session.send_input(b"\r");
    session
        .wait_for_screen_contains("glab-tui-aarch64-darwin.tar.gz", 15000)
        .expect("Enter lists the versions");

    session.press_keys(b"jd");
    confirm_dialog(&mut session, "Delete version 0.9.3 of 'glab-tui'");

    session
        .wait_for_cli_call(
            "glab api -X DELETE /projects/test-owner%2Ftest-repo/packages/11",
            5000,
        )
        .expect("confirming deletes the selected version's package");
    session
        .wait_for_cli_call_count(GITLAB_LIST_CALL, 2, 10000)
        .expect("the list is fetched again after the delete");
}

#[test]
fn gitlab_delete_needs_a_version_selected() {
    let mut session = packages_session(false);

    session.press_keys(b"d");

    session
        .wait_for_screen_contains("select the version to delete", 5000)
        .expect("d on a package row asks for a version");
    assert!(
        !session.get_cli_calls().contains("-X DELETE"),
        "nothing was deleted"
    );
}

#[test]
fn gitlab_delete_removes_a_container_tag_by_name() {
    let mut session = packages_session(false);
    session.press_keys(b"jj\rj");

    session.press_keys(b"d");
    confirm_dialog(&mut session, "Delete tag latest of 'app/runner'");

    session
        .wait_for_cli_call(
            "glab api -X DELETE /projects/test-owner%2Ftest-repo/registry/repositories/7/tags/latest",
            5000,
        )
        .expect("confirming deletes the tag through its repository");
}

#[test]
fn gitlab_download_saves_every_file_of_the_version_in_the_working_directory() {
    let mut session = packages_session(false);
    session.send_input(b"\r");
    session
        .wait_for_screen_contains("glab-tui-aarch64-darwin.tar.gz", 15000)
        .expect("Enter lists the versions");

    session.press_keys(b"D");

    session
        .wait_for_screen_contains("Downloaded glab-tui-x86_64-linux.tar.gz", 15000)
        .expect("the header reports the finished download");
    let calls = session.get_cli_calls();
    for file in [
        "glab-tui-x86_64-linux.tar.gz",
        "glab-tui-aarch64-darwin.tar.gz",
    ] {
        let call = format!(
            "glab packages download -R test-owner/test-repo --name glab-tui --version 0.9.3 --filename {file} --path "
        );
        assert!(calls.contains(&call), "missing {call}:\n{calls}");
        assert!(
            session.sandbox.repo_dir.join(file).is_file(),
            "{file} was not saved in the working directory"
        );
    }
}

#[test]
fn gitlab_download_failure_names_the_files_already_saved() {
    let mut session = packages_session_with_envs(
        false,
        &[("TEST_GLAB_FAIL_MATCH", "--filename glab-tui-aarch64-darwin")],
    );

    session.press_keys(b"D");

    session
        .wait_for_screen_contains("already saved: glab-tui-x86_64-linux.tar.gz", 15000)
        .expect("the error names the file saved before the failure");
    assert!(
        session
            .sandbox
            .repo_dir
            .join("glab-tui-x86_64-linux.tar.gz")
            .is_file(),
        "the first file is in the working directory"
    );
}

#[test]
fn gitlab_download_shows_which_file_it_is_on_while_it_runs() {
    let mut session = packages_session_with_envs(false, &[("TEST_GLAB_HANG_MATCH", "aarch64")]);

    session.press_keys(b"D");

    session
        .wait_for_screen_contains("2/2", 15000)
        .expect("the header counts the files while the second one is saved");
    let screen = session.emulator.get_text();
    let header = row_of(&screen, "Downloading");
    assert!(
        header.contains("Downloading glab-tui-aarch64-darwin.tar.gz"),
        "the header names the file being saved:\n{screen}"
    );
    assert!(
        session
            .sandbox
            .repo_dir
            .join("glab-tui-x86_64-linux.tar.gz")
            .is_file(),
        "the first file is already saved"
    );
}

#[test]
fn gitlab_download_refuses_a_package_glab_cannot_download() {
    let mut session = packages_session(false);

    session.press_keys(b"jD");

    session
        .wait_for_screen_contains("glab downloads generic packages only", 5000)
        .expect("D on an npm package says why it cannot download");
    assert!(
        !session.get_cli_calls().contains("packages download"),
        "no download was started"
    );
}

#[test]
fn gitlab_t_cycles_the_type_filter_through_the_listed_types() {
    let mut session = packages_session(false);

    session.press_keys(b"t");

    session
        .wait_for_screen_contains("Packages: container only", 5000)
        .expect("t filters to the first listed type");
    session.settle(REDRAW_WINDOW_MS);
    let screen = session.emulator.get_text();
    assert!(
        screen.contains("app/runner") && !screen.contains("app-frontend"),
        "only container packages remain:\n{screen}"
    );
}

#[test]
fn github_lists_the_packages_linked_to_the_repository_with_their_versions() {
    let session = packages_session(true);

    let screen = session.emulator.get_text();
    let tool = row_of(&screen, "tool");
    assert!(
        tool.contains("npm") && tool.contains("1.1.0"),
        "the npm package shows its newest version:\n{screen}"
    );
    let image = row_of(&screen, "image");
    assert!(
        image.contains("container") && image.contains("latest"),
        "a container package shows its newest tag:\n{screen}"
    );
    assert!(
        !screen.contains("other-repo-tool"),
        "a package of another repository is listed:\n{screen}"
    );
    assert!(
        !screen.contains("Size"),
        "GitHub reports no sizes, so the column is left out:\n{screen}"
    );
    let calls = session.get_cli_calls();
    for call in [
        "gh api /orgs/test-owner/packages?package_type=npm&per_page=100&page=1",
        "gh api /orgs/test-owner/packages?package_type=container&per_page=100&page=1",
        "gh api /orgs/test-owner/packages/npm/tool/versions?per_page=100",
        "gh api /orgs/test-owner/packages/container/image/versions?per_page=100",
    ] {
        assert!(calls.contains(call), "missing {call}:\n{calls}");
    }
}

#[test]
fn github_finds_a_package_behind_pages_of_another_repository() {
    let session = packages_session_with_envs(true, &[("TEST_GH_TOOL_PAGE", "6")]);

    let screen = session.emulator.get_text();
    assert!(
        !screen.contains("other-repo-tool"),
        "a package of another repository is listed:\n{screen}"
    );
    let npm_page = |page: usize| {
        format!("gh api /orgs/test-owner/packages?package_type=npm&per_page=100&page={page}")
    };
    let calls = session.get_cli_calls();
    assert!(
        calls.contains(&npm_page(7)) && !calls.contains(&npm_page(8)),
        "the first page that is not full ends the list:\n{calls}"
    );
}

#[test]
fn github_stops_listing_a_type_at_page_size_packages_of_the_repository() {
    let mut session =
        launch_packages_tab_with_config(true, "page_size = 1\n", &[("TEST_GH_TOOL_PAGE", "1")]);

    session
        .wait_for_screen_contains("tool", 30000)
        .expect("the package of the first page is listed");
    session
        .wait_for_screen_contains("image", 5000)
        .expect("a type that reached the limit leaves the others their own");
    let calls = session.get_cli_calls();
    assert!(
        !calls.contains("package_type=npm&per_page=100&page=2"),
        "a full page is not followed by the next once page_size packages are found:\n{calls}"
    );
}

#[test]
fn github_enter_lists_versions_and_y_copies_the_install_command_of_one() {
    let mut session = packages_session(true);

    session.send_input(b"\r");
    session
        .wait_for_screen_contains("1.0.0", 5000)
        .expect("Enter lists the versions of the package");
    session.press_keys(b"jjy");

    session
        .wait_for_screen_contains("npm install tool@1.0.0", 5000)
        .expect("y copies the install command of the selected version");
}

#[test]
fn github_container_versions_are_named_by_tag_and_pull_by_registry_path() {
    let mut session = packages_session(true);

    session.press_keys(b"j\rjy");

    session
        .wait_for_screen_contains("docker pull ghcr.io/test-owner/image:latest", 5000)
        .expect("y copies the pull command of the selected tag");
}

#[test]
fn github_delete_removes_the_selected_version_after_confirmation() {
    let mut session = packages_session(true);
    session.send_input(b"\r");
    session
        .wait_for_screen_contains("1.0.0", 5000)
        .expect("Enter lists the versions");

    session.press_keys(b"jd");
    confirm_dialog(&mut session, "Delete version 1.1.0 of 'tool'");

    session
        .wait_for_cli_call(
            "gh api -X DELETE /orgs/test-owner/packages/npm/tool/versions/102",
            5000,
        )
        .expect("confirming deletes the selected version");
}

#[test]
fn github_delete_of_a_container_tag_names_the_whole_image_version() {
    let mut session = packages_session(true);

    session.press_keys(b"j\rjd");
    confirm_dialog(&mut session, "Delete image version latest of 'image'");

    session
        .wait_for_cli_call(
            "gh api -X DELETE /orgs/test-owner/packages/container/image/versions/202",
            5000,
        )
        .expect("confirming deletes the whole image version");
}

#[test]
fn github_leaves_the_download_key_to_a_custom_command() {
    let mut session = launch_packages_tab_with_config(
        true,
        "[[custom_keybindings.universal]]\nkey = \"D\"\ncommand = \"touch download_key_ran\"\n",
        &[],
    );
    session
        .wait_for_screen_contains("tool", 30000)
        .expect("the packages are listed");

    session.press_keys(b"D");

    let marker = session.sandbox.repo_dir.join("download_key_ran");
    wait_for_file_to_exist(&mut session, &marker);
}

#[test]
fn github_packages_of_a_user_are_listed_from_the_user_endpoint() {
    let mut session =
        packages_session_with_envs(true, &[("TEST_GH_FAIL_MATCH", "/orgs/test-owner/packages")]);
    session.send_input(b"\r");
    session
        .wait_for_screen_contains("1.0.0", 5000)
        .expect("Enter lists the versions");

    session.press_keys(b"jd");
    confirm_dialog(&mut session, "Delete version 1.1.0 of 'tool'");

    session
        .wait_for_cli_call(
            "gh api -X DELETE /users/test-owner/packages/npm/tool/versions/102",
            5000,
        )
        .expect("the delete goes to the user endpoint");
    let calls = session.get_cli_calls();
    assert!(
        calls.contains("gh api /users/test-owner/packages?package_type=npm&per_page=100&page=1"),
        "calls:\n{calls}"
    );
}
