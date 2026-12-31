# AI Agent Instructions for `glab-tui`

Welcome, AI Agent! This document contains essential context, architectural guidelines, and coding standards for navigating and contributing to `glab-tui`. Please adhere to these rules when analyzing the codebase, writing new features, or refactoring.

## Where rules are written down

Every agent loads this file in full at the start of every session, so it holds only what applies everywhere, plus pointers to the rest.

* Many source files open with a `//!` doc that holds rules the code does not show. A search result or a partial read skips it, so check the top of a file before you change it or call into it. `rg -m1 '^//!' src` lists the first line of each.
* What the callers of one module need (invariants, call order, what new code must do) goes into that module's `//!` doc.
* Reference material (tables, procedures, release steps) goes into [docs/](docs/), with a one-line pointer here.
* `scripts/check-agents-md-size.sh` (CI and `just check`) fails when this file grows past its ceiling or falls more than 1 KiB below it. A PR that raises the ceiling says why.

## 1. Project Overview

`glab-tui` is a Terminal User Interface (TUI) for managing GitLab and GitHub repositories.
Instead of implementing full REST/GraphQL API clients, **`glab-tui` shells out to the official `glab` and `gh` CLIs** under the hood.

* **Stack:** Rust (Edition 2024), `ratatui`, `tokio`, `async-trait`, `bitflags`, `clap`, `crossterm`, `arboard`, `syntect` + `two-face` (`syntect-fancy`, no C dep), `similar` + `unicode-segmentation`, `pulldown-cmark`, `toml` + `toml_edit`, `serde-saphyr` (pinned at 1.1 for MSRV; 1.2+ needs Rust 1.89), `libc` (Unix `setsid` & signal masking). Package: `glab-tui-crate` (binary: `glab-tui`).

### Dual-Engine Architecture
* **Detection & routing:** `git_helpers::detect_backend(remote_url, override_kind)` ([src/git_helpers.rs](src/git_helpers.rs)) centralizes `GlabBackend` ([src/backend/glab.rs](src/backend/glab.rs)) vs `GhBackend` ([src/backend/gh.rs](src/backend/gh.rs)) detection (with `detect_backend_without_remote` when no `origin` exists, and repo-local `backend = "github" | "gitlab"` always winning). Do not reimplement inline `github.com` string matching.
* **Traits:** Both backends implement `Backend` ([src/backend/mod.rs](src/backend/mod.rs)) plus one sub-trait per area (`IssueOps`, `MrOps`, `ReviewOps`, `CiOps`, `DeploymentOps`, `RunnerOps`, `ReleaseOps`, `MilestoneOps`, `NotificationOps`, `RepoOps`). New backend methods go into the area sub-trait and each backend's matching `impl` block. The domain layer calls them through `GitlabClient` ([src/domain/client.rs](src/domain/client.rs)). `BackendKind::term()` provides host-aware terminology.
* **Repo & group scope:** `git_helpers::parse_project_path` extracts nested `namespace/project` paths for `-R`. Group/org browsing uses `Scope` ([src/scope.rs](src/scope.rs)) and `-g`/`--group` ([src/cli.rs](src/cli.rs)). Partial group-scope support is gated through `Backend::capabilities(scope)` / `Tab::is_listable_with(caps)` ([src/backend/capabilities.rs](src/backend/capabilities.rs)) — never check host or scope inline at a call site.
* **Rule:** Each `glab` / `gh` call chooses between the raw API (`glab api` / `gh api`) and a CLI subcommand on its own needs, and the API is the default: the request checks (`tests/e2e/api_requests.rs`, `api_graphql.rs`) verify an API call's endpoint, parameters, body and response against the pinned API descriptions, a subcommand call only its flags, and a subcommand's `--json` can lack fields the API returns. Take a subcommand when it does work glab-tui would otherwise rebuild, such as several calls in one (a merge) or resolving a name to an id, and say why in a comment at the call.

## 2. Core Architectural Patterns

### State Management (`App`)
* **Single Source of Truth:** All application state lives in `App` ([src/app.rs](src/app.rs)).
* **No Blocking in UI:** `ui::render` ([src/ui/mod.rs](src/ui/mod.rs)) runs every tick; never perform I/O, API calls, or heavy computation anywhere under [src/ui/](src/ui/).

### Event Loop & Async Operations
* **`update` decides, the loop executes:** `update::update(app, event)` is synchronous and returns `Vec<Effect>`. Handlers push background work (`fx.spawn(...)`), terminal handoffs (`fx.suspend(...)`), or `Effect::Quit`. Only `run_effects` in [src/main.rs](src/main.rs) spawns, and only inside a task may code `.await` or `tokio::spawn`.
* **Adding an API call:** Queue a task with `fx.spawn(async move { .. })`, call `app.gitlab_client`, send an `Event` back via `app.scoped_sender(tx.clone())` (or `App::tab_sender` for tab list fetches so superseded or cross-scope replies are dropped), and handle it in `events::apply` ([src/update/events.rs](src/update/events.rs)).
* **`CommandCompleted` carries a typed outcome:** Use `CommandOutcome::mutation(result)` when the call changed listed data (refetches `tab` and open diff) and `CommandOutcome::read_only(result)` for browser opens / downloads (marks Terminal-tab entry only).
* **Never await a remote CLI call inside a key handler:** Queue a task and apply its `Event`. Only local-only `git` reads documented as safe in [src/git_helpers.rs](src/git_helpers.rs) (`get_current_branch`, `get_default_branch`, `repo_root`) may run inline on the UI thread (use `spawn_blocking` inside tasks; network `git` calls like `git fetch` are spawned).
* **Input & scope switches:** `EventHandler::new` ([src/event.rs](src/event.rs)) reads crossterm on a dedicated OS thread. `spawn_client_for_scope` builds `GitlabClient::new` off the loop and sends `Event::ClientReady` through `scoped_sender`.
* **Preview prefetch:** `fetch::prefetch_highlighted` runs after state-changing events and at startup, never on `Tick`. Add passive log/notice events to `update::may_move_highlight`'s passive list.

### External Editor Integration
* Handlers request `$EDITOR` / `$VISUAL` (default `helix`) or foreground commands via `fx.suspend(ForegroundJob::..)`. Outcomes return as `Event::EditorClosed { purpose, text }` ([src/handlers/editor_result.rs](src/handlers/editor_result.rs)), `Event::ViewerFailed`, or `Event::CustomCommandFinished`. New edit targets add an `EditPurpose` variant, never a closure.
* All terminal handoffs share `editor::suspend_and_run` ([src/editor.rs](src/editor.rs)) (which masks SIGINT/SIGQUIT in glab-tui) and `editor::editor_command` (shell-based, supporting `code --wait`). Do not reinvent this.

### Syntax Highlighting (`syntect`)
* All syntect use lives in [src/syntax.rs](src/syntax.rs); see its module doc and [docs/syntax-highlighting.md](docs/syntax-highlighting.md). A tree-sitter dependency comes only with a feature listed there.

### Unified Error Handling (`App::show_error`) & Notice Queue
* See [src/notice.rs](src/notice.rs) for queue levels, replacement, and expiry.
* Route all API errors, network failures, and guard violations through `App::show_error(msg)`, `App::show_cli_error(msg)` (adds `CLI_LOG_HINT` when stderr is in the Terminal tab), or `App::raise_error_toast` (for failures already recorded via `record_command_outcome`). `show_error` stamps the latest running CLI command as failed.
* **Modal routing:** Modals starting a request take a tag from `App::next_request_tag()`, carry it in the reply event, and build notices with `Notice::from_request(tag)` (drawn in `FormFrame::notice` while `App::open_modal_request()` matches, falling back to toast/header once closed). Match replies against the modal's own tag (e.g. `Selector::request`).
* **Header notices & stale data:** Non-error feedback uses `App::show_notice(text)` and clears via `App::clear_info_notices()`. Stale cached/failed-refresh data is tracked per tab in `TabFetches::stale` (or `Descent::refresh_failed` for child pipelines), so only list refreshes send `FetchFailed`; other background failures send `CommandCompleted(Err)` and successes send `Event::Notice`.
* **Optimistic mutations:** Never discard a background mutation's `Result`. Pipeline/job status flips use `run_optimistic_mutation` ([src/handlers/tabs.rs](src/handlers/tabs.rs)) — reverts go through `ScopedSender`, `CommandCompleted` through `ScopedSender::send_unscoped`. A failed fetch sends one error event.

### Rate Limiting & Bounded CLI Output
* Pacing, concurrency slots, and retries live in [src/backend/rate_limit.rs](src/backend/rate_limit.rs). Bulk loops call `pace_bulk_operation()` before each item.
* Every `gh`/`glab` API call runs through `bounded_output::output_bounded` ([src/backend/bounded_output.rs](src/backend/bounded_output.rs)) or `subprocess::output` (`subprocess::output_capped` for Terminal re-runs) with `command_timeout_seconds` (default 120s). Never call `.output()` directly on a `gh`/`glab` `Command`.
* Output whose size a third party controls (job logs, diffs) goes through `CliRunner::run_capped` (job logs: [src/domain/job_trace.rs](src/domain/job_trace.rs), [src/ui/job_trace.rs](src/ui/job_trace.rs); diffs: `MR_DIFF_MAX_BYTES` = 32 MiB via `ensure_complete_diff`).

### Cache & State Persistence
* Cache schema, migrations, bounded setters (`set_pipeline_jobs`, `set_environments`, `set_deployments`), and coalesced atomic writes live in [src/utils/cache/schema.rs](src/utils/cache/schema.rs) and [src/utils/cache/writer.rs](src/utils/cache/writer.rs).
* **Rule:** Cache and config files carry private repository data and custom shell-command bindings, so every write under cache or config directories (`~/.cache/glab-tui/`, `~/.config/glab-tui/`, repo-local `.glab-tui/`) goes through `utils::private_fs`, never plain `std::fs::write` / `create_dir_all`. Owned directories use `private_fs::create_owned_dir`.

### Config, Themes & Icons
* Config loading, layout config, theme resolution, and icon sets live in [src/config.rs](src/config.rs) and [src/config/layout.rs](src/config/layout.rs).
* `Config::load()` **never** writes; `config.toml` is created only by explicit save (`Config::save_layout`).
* Tab switches go through `App::switch_to_tab`, `App::set_active_tab`, or `App::set_active_tab_keeping_preview` (never assign `app.active_tab` directly outside tests and startup), followed by `handlers::tabs::load_entered_tab`.
* **Rule (Icons):** Never write a glyph literal in render code; add a field to `Icons` and fill it in both `Icons::nerd()` and `Icons::ascii()`.
* **Rule (Themes):** Never hard-code RGB colors outside `src/themes/*.toml`. Add new semantic tokens to `Theme` ([src/config.rs](src/config.rs)) and all bundled theme TOMLs (`every_bundled_theme_sets_the_form_tokens_itself` checks form tokens).

### Keybinding System
* Every key-driven action is a row in [src/keymap.rs](src/keymap.rs) (`Action`, `KeyContext`, `Place::offers`). Binding string parsing and sequence buffering (`KeyBuffer`, `KeyPress`) live in [src/keybinding.rs](src/keybinding.rs); never read a binding string by hand.
* **Rule:** Match actions with `Keymap::matches(action, press)` or `Keymap::resolve(context, press)`. Never match `KeyCode::Char('x')` (or any literal key) for a user-facing action, not even next to the binding; only text-entry modes and legacy overlays not yet in the registry read literal keys.
* Rows marked `destructive` are routed by `handle_active_tab_key` to [src/handlers/confirm.rs](src/handlers/confirm.rs) (`SubmitDialog`).

### Overlays, Forms & Feature Modules
* **Overlay forms:** Every overlay (except the edit menu, submit-review overlay, Terminal inspector, and Fetching Diff) renders through `ui::form::render_form` ([src/form.rs](src/form.rs), [src/ui/form.rs](src/ui/form.rs)). Do not add another `centered_rect_*` call for an overlay.
* **Modal stack, visual select, `DatePicker` & `SubmitDialog`:** See [src/app.rs](src/app.rs). Never pass `app.scope.as_str()` as a pipeline/job project; resolve via `App::project_path_for_pipeline(id)` / `App::project_path_for_jobs()`. Merge methods come from project settings ([src/domain/mr.rs](src/domain/mr.rs)), never a fixed list.
* **Entity inspector & forms:** Unified `ReadOnly` / `Interactive` pipeline in [src/ui/inspector.rs](src/ui/inspector.rs).
* **Custom keybindings:** `[[custom_keybindings.<pane>]]` rules, shadow checks, `setsid(2)` background detaching, and shell-splicing guards live in [src/custom_commands.rs](src/custom_commands.rs) and [src/handlers/custom_commands.rs](src/handlers/custom_commands.rs).
* **Code review & diff system:** Diff parsing, split/unified layout, word marks, suggestions, and review threads live in [src/handlers/diff_view.rs](src/handlers/diff_view.rs) and [src/app.rs](src/app.rs); draft comments in [src/domain/review.rs](src/domain/review.rs); GitHub viewed-file sync in [src/domain/viewed_files.rs](src/domain/viewed_files.rs); GitHub >20k-line fallback in [src/backend/local_git.rs](src/backend/local_git.rs). Every review mutation goes through `Backend::submit_review` / `reply_to_thread` / `set_thread_resolved`, and anchor matching through `DiffView::anchors_note()`.
* **Tab-specific modules:** Dashboard ([src/dashboard.rs](src/dashboard.rs), [src/domain/dashboard.rs](src/domain/dashboard.rs), [src/domain/contributions.rs](src/domain/contributions.rs), [src/ui/dashboard.rs](src/ui/dashboard.rs)), Jobs ([src/ui/job_trace.rs](src/ui/job_trace.rs)), Environments ([src/domain/deployments.rs](src/domain/deployments.rs)), Pipelines ([src/pipeline_jobs.rs](src/pipeline_jobs.rs)), Todos ([src/handlers/todos.rs](src/handlers/todos.rs)).
* **Configure popup, state queries & mouse:** Column configure popup ([src/configure_view.rs](src/configure_view.rs)), GitHub repo state-filter narrowing ([src/domain/state_query.rs](src/domain/state_query.rs)), MR/PR derived columns ([src/domain/mr_state.rs](src/domain/mr_state.rs)), and mouse click/scroll resolution ([src/handlers/mouse.rs](src/handlers/mouse.rs)).

## 3. UI & Rendering Guidelines (`ratatui`)

* **Colors, icons & `RenderCtx`:** `ui::render` ([src/ui/mod.rs](src/ui/mod.rs)) builds one `RenderCtx` ([src/ui/render_ctx.rs](src/ui/render_ctx.rs)) per frame and passes it after `f: &mut Frame` to every render function. Leaf helpers take `theme: &Theme` or `icons: &Icons`. Tests use `RenderCtx::new(&app, &icons)` or `RenderCtx::for_tests()`.
* **Fuzzy matching & untrusted text:** Use `SkimMatcherV2` + `render_fuzzy_cell` ([src/ui/helpers.rs](src/ui/helpers.rs)). Pass third-party strings through `sanitize_untrusted()` ([src/utils/format.rs](src/utils/format.rs)) before building spans (cut only with `truncate`; use `strip_ansi_escapes()` for diff/log parsers).
* **Columns, layout & compaction:** Tab rendering ([src/ui/tabs.rs](src/ui/tabs.rs)) uses `ListTab` with `enabled_columns` / `column_order`. Screen splitting goes through `LayoutPlan::compute` ([src/ui/layout.rs](src/ui/layout.rs)); adaptive terminal-size layouts go through `ui::compaction::compact` ([src/ui/compaction.rs](src/ui/compaction.rs)) rather than bare width thresholds.

## 4. Adding a New Feature

Step-by-step workflow for adding a new tab or backend-backed feature: [docs/adding-a-new-feature.md](docs/adding-a-new-feature.md).

## 5. CLI Command Mapping

Every `glab` / `gh` call glab-tui makes is listed per backend and operation in [docs/cli-mapping.md](docs/cli-mapping.md); read it before adding or changing a call, and keep it in step with the code.

## 6. Development & Quality Standards

* **Error handling:** Use `anyhow::Result`. Surface errors via `App::show_error(msg)`. Never `unwrap()` or `panic!()` in UI or event-handling code.
* **Test env isolation:** Unit tests mutating process-global env vars must acquire `config::lock_test_env()` (`config::TEST_ENV_MUTEX`). `App::default()` reads no config file; tests calling `App::new()` or `Config::load()` must call `config::isolate_config()` first. Outside `config.rs`, change working directory only through `isolate_config()`.
* **Mock & E2E discipline:** Unknown `gh`/`glab` mock calls fail the test (`.unhandled`). New CLI calls need a mock case in `tests/mocks/`, an E2E test in `tests/e2e/` (asserting what its name promises), and `docs/cli-reference.md` / `scripts/api-descriptions/<host>.json` updates (`just gen-api-descriptions`). Secondary-tab smoke matrix: `tests/e2e/secondary_tabs.rs`.
* **Overlay snapshots:** `ui::overlays::tests` checks `src/ui/snapshots/*.txt` (ASCII icons). After intended layout changes, regenerate with `GLAB_TUI_UPDATE_SNAPSHOTS=1 cargo test --lib merge` and review the diff.
* **Dependencies:** Never add HTTP client crates (`reqwest`, `hyper`) for API calls; shell out to `gh`/`glab` via `tokio::process::Command`.
* **Checks & tests:** Run `just check` (`agents-md-size`, `fmt-check`, `lint`, `test`, `e2e`). Unit tests live in the library (`just test`; `cargo test --bin glab-tui` only runs `main.rs` tests). Tests over literal input lists should use `#[rstest]` with named `#[case::name(..)]` cases. Bug fixes start with a failing test in the same PR.
* **MSRV:** `1.88` (set in `Cargo.toml` `rust-version`; checked by `.github/workflows/msrv.yml` and Clippy `incompatible_msrv`).

## 7. Releases

Releases go through `scripts/release.sh`, see [docs/release.md](docs/release.md).
