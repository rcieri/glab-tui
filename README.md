# glab-tui <img src="assets/terminal_trove_tool_of_the_week_green_on_black_bg.png" alt="Terminal Trove — Tool of the Week" width="180" align="right">

<p align="center">
<img src="assets/glab-tui-banner-v2.svg" alt="glab-tui" width="560">
</p>

<p align="center">
<a href="https://github.com/rcieri/glab-tui/actions/workflows/rust.yml"><img src="https://github.com/rcieri/glab-tui/actions/workflows/rust.yml/badge.svg" alt="CI Status"></a>
<a href="https://crates.io/crates/glab-tui-crate"><img src="https://img.shields.io/crates/v/glab-tui-crate.svg" alt="Crates.io"></a>
<a href="https://github.com/rcieri/glab-tui/releases/latest"><img src="https://img.shields.io/github/v/release/rcieri/glab-tui.svg" alt="GitHub Release"></a>
<a href="LICENSE.md"><img src="https://img.shields.io/github/license/rcieri/glab-tui.svg" alt="License"></a>
</p>

A terminal user interface (TUI) for GitLab and GitHub, built on top of [`glab`](https://gitlab.com/gitlab-org/cli) and [`gh`](https://cli.github.com/). Browse issues, pull requests / merge requests, pipelines, runners, and releases without leaving your terminal.

---

## Table of Contents

- [Features](#features)
- [Demos](#demos)
- [Prerequisites](#prerequisites)
- [Installation](#installation)
  - [Package Manager](#package-manager)
  - [From source](#from-source)
  - [Install script (Linux / macOS)](#install-script-linux--macos)
  - [Install script (Windows)](#install-script-windows)
  - [Docker](#docker)
- [Configuration](#configuration)
  - [Authentication](#authentication)
  - [Config file](#config-file)
  - [Custom themes](#custom-themes)
  - [Editor](#editor)
  - [Custom commands](#custom-commands)
- [Usage](#usage)
  - [Options](#options)
  - [CLI subcommand examples](#cli-subcommand-examples)
- [Filtering, Grouping & Columns](#filtering-grouping--columns)
- [Key Bindings](#key-bindings)
- [Dependencies](#dependencies)
- [Project Structure](#project-structure)
- [Running Tests](#running-tests)
- [Releasing](#releasing)
- [Contributing](#contributing)
- [License](#license)

---

## Features

- **GitHub & GitLab Dual Support** — Automatic detection of repository host, dynamically translating TUI actions and metadata updates to `gh` or `glab` CLI commands.
- **Group & Organization Scopes** — Browse and manage issues, merge requests / pull requests, pipelines, and members across entire GitLab groups or GitHub organizations (`-g`/`--group`; pipelines on GitHub organizations only). Create and edit entities directly within group views with target project selection and scoped attribute pre-fetching.
- **Mouse support** — click to navigate tabs, scroll tables, and interact with all overlays and modals
- **Bulk editing & Visual Select Mode** — select multiple issues, merge requests, or branches with `Space` or enter yazi-style select mode with `v`, then press `e` to apply labels, assignees, or milestone across all selected items with full selection preview
- **Custom commands** — bind a key to your own shell command with the highlighted issue, MR/PR or pipeline as gh-dash-style template arguments (`{{.PrNumber}}`, `{{.HeadRefName}}`, `{{.PipelineId}}`, `{{.RepoPath}}`, …), e.g. to open a worktree in a new tmux window. See [Custom commands](#custom-commands).
- **Single-Column Inspector** — unified fullscreen details preview and inline editing with full-width markdown description on top and stacked metadata fields below
- **Interactive Submit Dialogs** — explicit Submit/Cancel confirmations with configurable options (squash, delete source branch, auto-merge) for mutating actions
- **Dashboard** (opt-in, `[dashboard] enabled = true`): one screen for what needs attention, scoped to you by default or to any contributor. Queues count the open MRs/PRs waiting for review, returned with changes requested, ready to merge, blocked by a conflict or rebase, idle for a week, and drafts, and the issues assigned, overdue, due soon, idle for two weeks or unassigned. `Enter` steps from the tab into the cards (`h`/`j`/`k`/`l` between them), then into a card's queues or people. On an MR/PR or issue queue it lists the queue in the MRs/PRs or Issues table below the cards, where that tab's keys act on it. On a person, or on the Pipelines, Milestones and Releases cards, it lists their items, and `Enter` on an item opens it in its tab. `Esc` steps back. A Contributors card shows each person's open work by default (open MRs/PRs, pending reviews, assigned and overdue issues) or, with `w`, their recent activity (pushes, comments, review thread comments and reviews) over the last day, week or month, one view at a time; choosing a person rescopes the queues and lists their recent activity: issues and MRs/PRs, plus their pushes, comments, review thread comments and reviews from the repository's activity feed. Pipeline health, upcoming milestones and the latest release sit alongside and list recent runs, open milestones and releases (`--tab dashboard` or `active_tab = "dashboard"` to start there)
- **Issues** — list, filter, create, and edit issues (title, labels, assignees, milestone, due date, weight, confidentiality, description) with in-menu template selection
- **Merge Requests / Pull Requests** — list, filter, create MRs from issues with auto-linking, approve, merge, view diffs in terminal with code reviews, and edit MR/PR metadata
- **MR/PR review state at a glance** — color-coded **Approval** (`APPROVED`, `AWAITING`, `REVIEW REQ`, …), **Mergeable** (`CONFLICT`, `REBASE`, `CLEAN`), and **Workflow** (Returned / Review req / Yours / Approved / By others / Inactive) columns; rebase with `R`, revoke your approval with `A` (GitLab)
- **Code Reviews & Diff View** — draft inline comments, multi-line selections, code suggestions with syntax highlighting, mark files as reviewed (`m`/`M`), and atomic review submission
- **Side-by-Side Diff** — toggle between unified and side-by-side diff layouts with theme-aware syntax highlighting and tab-stop expansion
- **Pipelines / Actions** — inspect pipelines and their jobs, retry/cancel pipelines/actions and individual jobs, stream build traces; trigger pipelines with `workflow_dispatch` input prompts
- **Runners** — list runners with structured details panel and monitor live runner status; pause/resume and edit descriptions (GitLab)
- **Releases** — browse, create, and edit project releases directly in the terminal
- **Todos / Notifications** — tab with badges, relative timestamps, fuzzy search, and an Updated column
- **Milestones** — progress bar column, inline editing, and milestone issue caching
- **Branches** — browse branches with commit details, ahead/behind status, and default/protected markers; switch/checkout (`C`), create MR/PR from branch (`m`), visual and bulk selection (`Space`, `v`, `Ctrl+a`), create and bulk delete branches inline
- **Environments & Deployments** — browse environments and their deployment status, walk an environment's deployment history with `Enter`, inspect each deployment's commit, deployer, job and notes, roll back with `R`, stop an environment with `d` and copy its URL with `y`
- **Keys** — your account's SSH keys (type, SHA-256 fingerprint, usage, expiry) and GPG keys (key ID, email, status) in two sections, `J`/`K` to jump between them. `a` adds a key of `~/.ssh/*.pub` (or of your local GPG keyring) with its title prefilled from the key comment, `A` adds the public key on the clipboard, `d` deletes after a confirmation showing the fingerprint, and a muted Local line says which local keys the host has. The tab belongs to the account, so the top bar names `user@host` instead of the repository
- **Terminal** — live log of every `glab`/`gh` command the TUI executes, with success/failure status and unified error toasts
- **Real label colors** — the Labels column renders each label with its actual color from the API (`glab label list` / `gh label list`), falling back to the theme palette for light GitHub-style background-fill colors; toggle with `fetch_label_colors` in `config.toml`
- **Columns Config Modal** — press `Tab` / `,` to open a centered popup overlay to toggle column visibility (`Space`), reorder columns (`J`/`K`), group by any column, set sort order, page size and theme, and arrange the tabs and panes for every tab
- **Value-based Column Filtering** — press `Enter` on any column inside the configure popup to filter rows by that column's values (e.g. Issues → `State` → `opened`); multi-select supports multiple values per column, and `x` excludes a value instead (e.g. everything but `renovate-bot`)
- **Live Search** — fuzzy-filter across all visible columns by pressing `/`
- **Jump to issue/MR by ID** — press `g` from any tab to jump straight to an issue/MR by ID (rows show as `#123` / `!456`); type an ID such as `#123` or `!456` into the fuzzy search — rows not already loaded are fetched from the API
- **Switch Repository** — press `Ctrl+S` to switch to another local repository without restarting
- **Inline editing** — full edit menus with searchable multi-select selectors for labels, assignees, reviewers, and milestones
- **Interactive Date Picker** — calendar widget for Due Date / Start Date fields in edit menus
- **External editor** — descriptions and freeform fields open in your `$EDITOR` / `$VISUAL` (also via `Ctrl+E`)
- **Self-update** — press `u` in the TUI (or run `glab-tui --update`) to check for and install updates. Needs `curl` (not `gh`), and the download is checked against the release's published SHA-256 before it replaces the binary
- **CLI subcommands** — `doctor` (system diagnostics), `clean-cache` (stale cache cleanup), `cache` (list cached data), `open` (open entity in browser), `repos` (list recent repositories), `review` (read threads and post review comments as JSON, for scripts and agents)
- **Lazy-load tabs** — data for each tab is only fetched the first time you switch to it; refresh with `F5` / `Ctrl+R`
- **Themes** — 38 built-in color themes (including `oled`, `github-dark-hc`, light variants, Catppuccin, Tokyo Night, Kanagawa, Cyberpunk, etc.); fully customizable via `config.toml` or custom `.toml` files
- **Configurable keybindings** — every action is remappable in `~/.config/glab-tui/config.toml`

---

## Demos

### Overview & Navigation
Tab navigation across Issues, Merge Requests, Pipelines, Runners, and Releases with interactive detail scrolling and built-in help.

![Overview](assets/demo-overview.gif)

### Dashboard
One screen for what needs attention across PRs/MRs, Issues, Contributors, Pipelines, Milestones, and Releases — drill into queues, cycle contributor activity windows, and rescope to any contributor.

![Dashboard](assets/demo-dashboard.gif)

### Code Review & Diff View
Review MR/PR diffs in unified or side-by-side view, navigate files, mark files as reviewed, and leave comments.

GitHub does not serve diffs over 20,000 changed lines. For those PRs glab-tui builds the diff with `git` in a local clone of the repository (any clone you have run glab-tui in): it fetches the PR's commits if they are missing and diffs them, without checking anything out.

![Diff View](assets/demo-diff.gif)

### Fullscreen Preview & Inspector
Inspect markdown descriptions, discussion threads, and metadata with zoomable single-column inspector views.

![Fullscreen Preview](assets/demo-preview.gif)

### Fuzzy Search & Column Configuration
Live fuzzy search across all visible columns, configure visible columns, group rows, and apply value-based column filters.

![Search & Configure](assets/demo-search.gif)

### Field Editing & Selectors
Inline entity editing with searchable multi-select overlays for labels, assignees, reviewers, and milestones.

![Field Editing & Selectors](assets/demo-selection.gif)

---

## Prerequisites

| Requirement | Notes |
|---|---|
| **Rust** (stable, edition 2024) | Install via [rustup](https://rustup.rs/) |
| **[`glab`](https://gitlab.com/gitlab-org/cli)** / **[`gh`](https://cli.github.com/)** | Either `glab` (for GitLab repos, authenticated via `glab auth login`) or `gh` (for GitHub repos, authenticated via `gh auth login`) must be on `$PATH`. You only need the CLI for the service you use. |
| **`git`** | Used to auto-detect the current project from the `origin` remote, or from the default repository `gh` recorded for the clone |
| **A terminal emulator** | Any terminal that supports 256 colours and Unicode. Icons use a [Nerd Font](https://www.nerdfonts.com) by default; without one, set `icons = "ascii"` in `config.toml` |

> **Windows note:** the binary works on Windows. Editor integration uses `cmd /c` automatically when `$OS` is Windows.

---

## Installation

### Package Manager

| Package Manager / Channel | Version | Installation Command |
|---|---|---|
| [**Crates.io**](https://crates.io/crates/glab-tui-crate) | [![Crates.io](https://img.shields.io/crates/v/glab-tui-crate?label=)](https://crates.io/crates/glab-tui-crate) | `cargo install glab-tui-crate` |
| [**Homebrew**](https://formulae.brew.sh/formula/glab-tui) | [![Homebrew](https://img.shields.io/homebrew/v/glab-tui?label=)](https://formulae.brew.sh/formula/glab-tui) | `brew install glab-tui` |
| [**Nix**](https://search.nixos.org/packages?query=glab-tui) | [![nixpkgs unstable](https://repology.org/badge/version-for-repo/nix_unstable/glab-tui.svg?header=)](https://search.nixos.org/packages?query=glab-tui) | `nix --extra-experimental-features 'nix-command flakes' profile install nixpkgs#glab-tui` |
| [**Scoop**](https://scoop.sh/#/apps?q=glab-tui) | [![Scoop](https://img.shields.io/scoop/v/glab-tui?bucket=extras&label=)](https://scoop.sh/#/apps?q=glab-tui) | `scoop bucket add extras` then `scoop install glab-tui` |
| [**Chocolatey**](https://community.chocolatey.org/packages/glab-tui) | [![Chocolatey](https://img.shields.io/chocolatey/v/glab-tui?label=)](https://community.chocolatey.org/packages/glab-tui) | `choco install glab-tui` |
| [**Docker**](#docker) | [![GitHub Release](https://img.shields.io/github/v/release/rcieri/glab-tui?label=)](https://github.com/rcieri/glab-tui/pkgs/container/glab-tui) | `docker run --rm -it ghcr.io/rcieri/glab-tui` |
| [**GitHub Releases**](#install-script-linux--macos) | [![GitHub Release](https://img.shields.io/github/v/release/rcieri/glab-tui?label=)](https://github.com/rcieri/glab-tui/releases/latest) | Manual / Self-update (`glab-tui -u`) |

### From source

```sh
git clone https://github.com/rcieri/glab-tui
cd glab-tui
cargo build --release
# The binary is at ./target/release/glab-tui
```

Copy the binary somewhere on your `$PATH`, e.g.:

* **Linux / macOS**:
  ```sh
  cp target/release/glab-tui ~/.local/bin/
  ```
* **Windows (PowerShell)**:
  ```powershell
  Copy-Item target\release\glab-tui.exe $env:USERPROFILE\.local\bin\
  ```

### Install script (Linux / macOS)

```sh
curl -sSfL https://raw.githubusercontent.com/rcieri/glab-tui/main/install.sh | sh
```

Or with `wget`:

```sh
wget -qO- https://raw.githubusercontent.com/rcieri/glab-tui/main/install.sh | sh
```

The binary is installed to `~/.local/bin/` (configurable via `PREFIX` environment variable). The script verifies the archive against the release's published `.sha256` before installing and aborts on a mismatch; it needs `sha256sum` or `shasum`.

### Install script (Windows)

```powershell
iwr -useb https://raw.githubusercontent.com/rcieri/glab-tui/main/install.ps1 | iex
```

The binary is installed to `$env:USERPROFILE\.local\bin\` (configurable via `-Prefix` parameter). The script verifies the archive against the release's published `.sha256` before installing and aborts on a mismatch.

### Docker

```sh
docker run --rm -it -v "$PWD:/workspace" ghcr.io/rcieri/glab-tui:latest
```

The image includes both `glab` and `gh` CLIs and expects a Git repository mounted at `/workspace`.

---

## Configuration

### Authentication

`glab-tui` delegates all API calls to the `glab` or `gh` CLI depending on the hosting service (you only need to authenticate the one you use):

```sh
glab auth login   # for GitLab repos
gh auth login     # for GitHub repos
```

The active project is detected automatically from the `origin` remote in the current working directory.
If `gh` has recorded a default repository for the clone, that one is used instead. `gh repo fork --clone`
records the original repository as default, so a fork opens its upstream project. `gh repo set-default`
changes the choice, and `--repo` overrides both.
For GitHub Enterprise or unusual hosting setups, set the backend explicitly in the repo-local config:

```toml
backend = "github" # or "gitlab"
```

The repo-local override takes precedence over automatic detection. Automatic detection recognizes
`github.com` and checks both `gh auth status` and `glab auth status` for other hostnames; SSH aliases
and hosts serving both platforms require the override.

### Config file

The config file is optional; the app boots from in-memory defaults when none exists. To create one, open the **Configure View** popup (default `Tab`) and submit **Save View**, which writes the current view layout to either `~/.config/glab-tui/config.toml` (global) or `.glab-tui/config.toml` (repo-local, when inside a git repo). A global save leaves out every setting the repo-local config sets, so one repository's overrides never reach the others: the global file keeps its own value there, and a change to such a setting is only saved by a repo-local save. Locations:

```
~/.config/glab-tui/config.toml          # Linux / macOS (XDG)
$GLAB_TUI_CONFIG                         # override: set to the full file path
```

The generated file is fully annotated. Key sections:

```toml
# Pick a built-in theme preset
theme_preset = "default"   # default | tokyo-night | gruvbox | nord | catppuccin-mocha | dracula | oled | github-dark-hc | rose-pine | rose-pine-moon | rose-pine-dawn | clean | terminal | auto | ...

# "terminal" draws with your terminal's own ANSI palette, so it follows the
# terminal or OS theme. "auto" picks theme_dark or theme_light from COLORFGBG,
# else by asking the terminal for its background color at startup.
# Set appearance to skip asking.
# theme_dark = "default"
# theme_light = "catppuccin-latte"
# appearance = "light"   # dark | light

# Tab to open on launch. Valid: dashboard, issues, mrs, pr, pipelines, runners,
# releases, todos, milestones, branches, environments, keys, terminal. Case-insensitive.
# Overridden by the --tab CLI flag.
# active_tab = "mrs"

# Items per API request (1-100) — lower this if your GitLab instance truncates
# large JSON response bodies. GitLab-only; GitHub paginates with --limit.
# api_per_page = 100

# Seconds one gh/glab call may run before it is killed and shown as an error.
# Raise it for a slow self-hosted instance.
# command_timeout_seconds = 120

# Seconds between refreshes of the shown tab's list (Dashboard, Issues, MRs,
# Pipelines, Jobs, Todos). Each refresh runs gh/glab; 0 turns it off. The
# Dashboard reads its lists at most every five minutes.
# refresh_interval_seconds = 60

# A pipeline watched with `w` on the Pipelines tab is polled every
# watch_interval_seconds until it stops running, then announced with the
# terminal bell, a desktop notification (notify-send on Linux, osascript on
# macOS, skipped where neither exists) or both.
# watch_interval_seconds = 15
# watch_notification = "both"   # bell | desktop | both

# Label colors: use the real colors from `label list` (GitLab/GitHub) when
# available, falling back to the theme palette. Set to false to always use the
# theme palette.
# fetch_label_colors = true

# Sync files marked as reviewed (`m` in the diff view) with your GitHub
# "Viewed" checkboxes. Writes visible state to your GitHub account; set to
# false to keep marks local. No effect on GitLab, which has no API for it.
# sync_viewed_files = true

# Icon glyphs. "nerd" (default) needs a Nerd Font in the terminal; without one
# the glyphs fall back to other fonts, often double-width, and borders and
# columns drift out of line. "ascii" draws every icon as one ASCII character.
# icons = "nerd"

# [review]
# Tags offered before each diff comment. The one picked prefixes the comment
# as "[nit] ...". Empty (the default) asks nothing.
# comment_types = ["nit", "question", "suggestion", "issue"]
# Files whose diff opens folded in the diff view (`F` unfolds one for the
# session). A pattern without "/" matches the file name at any depth, "*" stays
# in one directory, "**" spans directories. [] folds nothing.
# collapsed_files = ["*.lock", "package-lock.json", "pnpm-lock.yaml", "go.sum", "*.min.js", "*.min.css"]

# Override individual colors (takes precedence over theme_preset)
# [theme]
# bg = "#121214"
# border_focused = "#31bf67"
# ...color tokens (see bundled themes for the full list)

# Remap any action. A binding is one key ("l", "Ctrl+x", "PageDown", "F5"),
# a sequence of plain characters typed one after the other ("gg", "gcc"), or a
# list of either (["j", "Down"]). The keys you set replace the action's default
# keys: the old key stops triggering it. "" or [] unbinds the action. A key
# glab-tui cannot read ("esc", "Ctrl+Shift+N") is reported in the Terminal tab
# and the action keeps its defaults.
# While the keys typed so far start a sequence, glab-tui waits for the next one.
# A sequence that is also the start of a longer one ("g" next to "gg") fires
# after keybinding_timeout_ms (default 1000) without a key, and a key that
# completes nothing drops what was typed.
[keybindings.global]
next_tab = ["l", "Right"]
submit_edit = "Ctrl+x"
scroll_top = ["gg", "Home"]
help = ["?", "F1"]
# ...

[keybindings.issues]
create_issue = "n"
edit_entity = "e"
copy_reference = "y"
# ...

# Keys every list view handles after the tab's own keys.
[keybindings.list]
next_row = ["j", "Down"]
back = ["Esc", "Backspace"]
# ...

# The diff view, selector overlays and confirmation dialogs remap the same way
# under [keybindings.diff], [keybindings.selector] and [keybindings.dialog].
[keybindings.diff]
toggle_side_by_side = "d"
search_previous = "Ctrl+p"
# ...

# Tabs and panes (see "Layout" below). The Configure View edits all but the
# *_min_* thresholds.
# [layout]
# tabs = ["mrs", "issues", "pipelines", "todos", "terminal"]
# preview = "auto"
# terminal_pane_visible = false

# Persist default column visibility / grouping / filters per pane.
# On a GitHub repository, a State filter with a single state also makes
# `gh issue list` / `gh pr list` fetch only that state (`--state open`).
# For PRs, `--state closed` also returns merged PRs, which the State filter hides.
# [issues]
# columns = ["ID", "State", "Title", "Labels"]
# group_by_column = "State"
# group_ascending = true
# [issues.column_filters]
# State = ["opened"]
# [issues.column_exclusions]
# Labels = ["wontfix"]

# [mrs]
# columns = ["ID", "State", "Status", "Title", "Labels"]
# [mrs.column_filters]
# State = ["opened"]

# Named filter presets per tab (gh-dash's prSections / issuesSections): `F`
# switches the tab to one, or saves the current view under a name. Saving
# writes the tab's whole list back to the file it came from (the global file
# when no file sets it) and leaves the rest of that file, comments included,
# as written. A preset's search applies to every tab, since the
# search bar is shared. A name cannot start with `+`, which the picker keeps
# for its own rows. Tabs: issues, mrs, pipelines, jobs, runners, releases,
# todos, milestones, branches, environments.
# [[filter_presets.mrs]]
# name = "open, needs review"
# search = "fix"
# group_by_column = "Status"
# group_ascending = true
# [filter_presets.mrs.column_filters]
# State = ["opened"]
# [filter_presets.mrs.column_exclusions]
# Author = ["renovate-bot"]
```

### Layout

The `[layout]` section decides which tabs show and in what order, and where the panes go. The Configure View's **TABS** and **LAYOUT** sections change all of it at runtime except the three `*_min_*` thresholds, and **Save View** writes them to the global or repo-local file.

```toml
[layout]
# Tabs to show, in order: the sidebar, the next_tab / prev_tab keys and the
# sidebar clicks all follow it. A tab left out is hidden; unset or empty shows
# every tab. A name that is no tab is skipped and reported in the Terminal tab,
# and so is any [layout] value its key cannot hold, which keeps the default.
tabs = ["mrs", "issues", "pipelines", "todos", "terminal"]
nav_position = "left"        # left (default) | top (horizontal clickable bar across top)
nav_visible = true           # navigation sidebar or top bar, toggled with Alt+n (toggle_nav)
nav_width = 22               # left nav only
nav_min_width = 80           # left nav sidebar hides on narrower terminals
tab_switch_in_zoom = true    # false: ←/→ (and h/l) do nothing in a zoomed preview
preview = "auto"             # auto (right, below the list when narrow) | right | bottom | off; with no place, the Pipelines inspector opens full screen
preview_width = "auto"         # "auto" (30, 45 or 35% by terminal width), cells (40) or "35%"
preview_height = "auto"        # height of a bottom preview: "auto" (half), cells or a percentage
preview_min_width = 68         # columns beside the sidebar; narrower: an auto preview moves below, a right preview hides
terminal_pane_visible = true   # compact terminal pane, toggled with Alt+t (toggle_terminal_pane)
terminal_pane_height = 6
terminal_pane_min_height = 18  # the terminal pane hides on shorter terminals
```

Each tab remembers whether its preview was open, so switching away and back restores it. Whatever the sizes, the list keeps at least 30 columns and 5 rows: the sidebar, preview and terminal pane shrink first. A `preview_width` set in cells or percent that does not fit beside the list shrinks to the widest that does.

**Deprecated keys.** `disabled_tabs = [...]` and the `[ui]` keys `sidebar_visible`, `sidebar_width` and `terminal_pane_visible` are still read for this release and will be removed in the next minor release. They apply to the file they are written in, and only where that file's `[layout]` does not set the same thing: `disabled_tabs` becomes a `tabs` list of every other tab, and the `[ui]` keys map to `nav_visible`, `nav_width` and `terminal_pane_visible`. A repo-local `disabled_tabs` therefore still overrides a global `layout.tabs`. Saving from the Configure View writes `[layout]` and removes the deprecated keys from the file it saves to. Toggling the sidebar or terminal pane with their keys changes only the running session until you save.

### Custom themes

Drop any `<name>.toml` file into `~/.config/glab-tui/themes/` and set `theme_preset = "<name>"` in `config.toml`. The file must define the same 29 color tokens as the bundled themes: the 19 semantic tokens (backgrounds, borders, text, status colors) plus the 10-entry `label_palette_0`…`label_palette_9` used for label and fallback rendering. The theme's `bg` token paints the table backgrounds, popup overlays (edit menus, selectors, confirm dialogs), and the diff view, so custom themes render consistently even on terminals whose default background differs.

A color is a hex value (`"#31bf67"`), an ANSI color name (`"red"`, `"light-blue"`, `"dark-gray"`), a palette index (`"8"`), or `""` for the terminal's default color. Names and indexes 0 to 15 take their value from the terminal's palette, as in the bundled `terminal` theme.

The **Theme** row of the Configure View opens a picker that previews each preset on the whole screen as you move through it. `Enter` keeps the highlighted preset and `Esc` goes back to the one you had.

### Editor

Set `$EDITOR` or `$VISUAL` to control which editor opens for description and freeform fields:

```sh
export EDITOR=nvim   # or vim, nano, hx, code, etc.
```

The default fallback is `helix` (`hx`). Inside any edit menu you can also press `Ctrl+E` to open the editor directly.

### Custom commands

Bind a key to a shell command of your own, in the same shape as [gh-dash](https://dlvhdr.github.io/gh-dash/configuration/keybindings/) (its `prs` table name is accepted as an alias for `mrs`, so gh-dash examples port unchanged):

```toml
[[custom_keybindings.mrs]]
key = "w"
name = "worktree + devbox shell"   # optional; shown in the help modal
command = "tmux new-window -c {{.RepoPath}} 'lazyworktree create --from-pr {{.PrNumber}} --update-on-existing --exec \"devbox shell\"'"

[[custom_keybindings.mrs]]
key = "C"
name = "review in editor"
command = "tmux new-window -c {{.RepoPath}} 'nvim -c \":DiffviewOpen {{.BaseRefName}}...{{.HeadRefName}}\"'"

[[custom_keybindings.universal]]
key = "L"
name = "lazygit"
command = "cd {{.RepoPath}} && lazygit"
```

A commented set of ready-to-copy bindings (worktrees with `lazyworktree`, Neovim at the diff line, lazygit, bulk runs) lives in [`examples/custom-keybindings.toml`](examples/custom-keybindings.toml). Try it without touching your config: `glab-tui --config examples/custom-keybindings.toml`.

| Table | Template arguments |
|---|---|
| `custom_keybindings.mrs` (alias `prs`) | `RepoName`, `RepoPath`, `PrNumber`, `HeadRefName`, `BaseRefName`, `Author` |
| `custom_keybindings.issues` | `RepoName`, `RepoPath`, `IssueNumber`, `IssueTitle`, `Author` |
| `custom_keybindings.pipelines` | `RepoName`, `RepoPath`, `PipelineId`, `Ref`, `Sha` |
| `custom_keybindings.jobs` | `RepoName`, `RepoPath`, `JobId`, `JobName`, `Stage`, `Status` |
| `custom_keybindings.branches` | `RepoName`, `RepoPath`, `BranchName`, `CommitSha` |
| `custom_keybindings.universal` | `RepoName`, `RepoPath` |
| `custom_keybindings.diff` (diff view) | `RepoName`, `RepoPath`, `PrNumber`, `HeadRefName`, `BaseRefName`, `Author`, `FilePath`, `LineNumber` |

- The command runs through `$SHELL -c` (falling back to `sh`, or `cmd /C` on Windows) with the terminal handed over until it exits, then the TUI comes back. Every run is logged in the Terminal tab; a non-zero exit also raises an error toast. While a command has the terminal, Ctrl+C stops the command, not glab-tui.
- `diff` bindings run from the MR/PR diff view (`D`). `FilePath` is repo-relative and `LineNumber` is the new-side line under the cursor; a removed line maps to where it was, a file-tree row to the file's first changed line. Opening that spot in `$EDITOR` is built in (`o`, see [Diff View](#diff-view)). Structural diffs are left to [difftastic](https://difftastic.wilfred.me.uk/): this binding shows the file under the cursor through `difft`, in a pager (both branches must be on `origin`, so not for an MR/PR from a fork):

  ```toml
  [[custom_keybindings.diff]]
  key = "S"
  name = "structural diff (difftastic)"
  command = "cd {{.RepoPath}} && git fetch --quiet origin +{{.BaseRefName}}:refs/remotes/origin/{{.BaseRefName}} +{{.HeadRefName}}:refs/remotes/origin/{{.HeadRefName}} && DFT_COLOR=always GIT_PAGER='less -R' git -c diff.external=difft diff --ext-diff origin/{{.BaseRefName}}...origin/{{.HeadRefName}} -- {{.FilePath}}"
  ```
- `background = true` runs the command without handing over the terminal: the TUI stays on screen, the command gets no input, its output is not shown, and the Terminal tab logs it when it finishes; a failure toasts its last stderr line (e.g. `lazyworktree` refusing a closed issue). Use it for commands that open their own window or pane, such as `tmux new-window` or `herdr pane split`. Background commands run in their own session without a controlling terminal, so tools that query the terminal through `/dev/tty` (lazyworktree, gh) cannot inject the reply into glab-tui as keypresses. Place new herdr panes with `--pane "$HERDR_PANE_ID"` (glab-tui's own pane): `--current` follows whichever pane is focused in the herdr UI.
- **Bulk runs:** with issues, MRs/PRs, pipelines, jobs, or branches selected (`Space`, or `v` select mode), an `issues`/`mrs`/`pipelines`/`jobs`/`branches` binding runs once per selected item, in number/name order, within a single terminal handoff — e.g. one worktree per selected issue. A failing or refused item does not stop the others; each run is logged and one toast summarises the failures.
- Row arguments come from the highlighted issue, MR/PR, pipeline, job, or branch. `RepoPath` is the local checkout: the repository glab-tui runs in (it follows the `Ctrl+S` switcher) when one of its remotes, or `gh repo set-default`, names the row's project, else the recently used checkout whose `origin` is that project (always the latter in group scope). GitHub jobs have no stage, so `{{.Stage}}` is refused there. `JobName` is the full name GitLab or GitHub reports, so a matrix job's (`rspec: [3.2, pg]`, `build (ubuntu, 3.2)`) holds spaces and brackets: pass it as `"$GLAB_TUI_JOB_NAME"`.
- Every argument is also exported as an environment variable: `GLAB_TUI_REPO_NAME`, `GLAB_TUI_REPO_PATH`, `GLAB_TUI_PR_NUMBER`, `GLAB_TUI_HEAD_REF_NAME`, `GLAB_TUI_BASE_REF_NAME`, `GLAB_TUI_AUTHOR`, `GLAB_TUI_ISSUE_NUMBER`, `GLAB_TUI_ISSUE_TITLE`, `GLAB_TUI_PIPELINE_ID`, `GLAB_TUI_REF`, `GLAB_TUI_SHA`, `GLAB_TUI_BRANCH_NAME`, `GLAB_TUI_COMMIT_SHA`, `GLAB_TUI_FILE_PATH`, `GLAB_TUI_LINE_NUMBER`, `GLAB_TUI_JOB_ID`, `GLAB_TUI_JOB_NAME`, `GLAB_TUI_STAGE`, `GLAB_TUI_STATUS`. Titles, branch names and file paths are written by third parties, so a `{{.Arg}}` is spliced into the command only when its value is a single plain word: a value that starts with `-` or `+` (an option, or a `+cmd` that vim, nvim and less run as a command), or contains whitespace, a control character or any of `` ` `` `$` `;` `&` `|` `<` `>` `(` `)` `\` `"` `'` `~` `*` `?` `[` `]` `{` `}` `#` `=`, is refused. The environment variable is the only safe way to pass free text such as `IssueTitle`: quote it, and put it after `--` when the value could start with `-` or `+`, e.g. `echo "$GLAB_TUI_ISSUE_TITLE"` or `some-tool -- "$GLAB_TUI_ISSUE_TITLE"`.
- Built-in keys always win. Every built-in key is an action in the same registry the help modal lists. A plain character matches only with its own modifiers (Shift for an uppercase letter), so `Ctrl+q` is free while `q` quits. Named keys (Enter, Esc, arrows, Home, F-keys) still match whatever the modifiers, and `Ctrl+`/`Alt+` combos also match with extra modifiers, so a custom `Ctrl+Enter` is reported as taken by `keybindings.list.open`. `J`/`K` and PageUp/PageDown are reported as taken even though they only scroll while the detail pane is open. A built-in action takes its key only where it can do something: `S` (`start_job`) exists only on GitLab, so a custom command on `S` runs on GitHub, and `G` (`drill_into_scope`) needs a group, so it is free in a single repository. The help modal lists what runs on the current tab. A custom key that built-in actions take on every host, in every scope and on every tab of its table is reported in the Terminal tab at startup, naming their config keys (e.g. `keybindings.list.next_row`); remap the action to free the key. A command that runs only in some of these places is not reported. A pane-specific binding overrides a universal one on the same key.
- Invalid entries (missing `key` or `command`, an unbindable key, an argument the table does not offer, an unsupported table) are skipped and reported the same way instead of breaking the rest of the config. A custom `key` is a single key: a key sequence such as `gg` counts as unbindable here. A repo-local `config.toml` that defines a table replaces the global list for that table.

---

## Usage

```sh
# Run from inside a GitLab or GitHub repository:
cd /path/to/your/repo
glab-tui

# Specifying optional flags:
glab-tui --repo organization/project-name
glab-tui --group organization-name
glab-tui --dir /path/to/other/repo
glab-tui --tab pipelines
```

### Options

| Flag / Subcommand | Argument | Description |
|---|---|---|
| `-r`, `--repo` | `owner/repo` | Launch glab-tui for a custom remote repository |
| `-g`, `--group` | `group` | Launch glab-tui for a GitLab group or GitHub organization context |
| `-d`, `--dir` | `/path/to/dir` | Launch glab-tui in a custom repository directory |
| `-c`, `--config` | `/path/to/config.toml` | Use this config file instead of `~/.config/glab-tui/config.toml` (a repo-local `.glab-tui/config.toml` still applies on top); `Save View → Global` rewrites that file without its comments |
| `-t`, `--tab` | `dashboard\|issues\|mrs\|pr\|pipelines\|jobs\|runners\|releases\|todos\|milestones\|branches\|environments\|keys\|terminal` | Tab to open on launch (overrides `active_tab` in `config.toml`) |
| `-u`, `--update` | | Check for and install updates |
| `-h`, `--help` | | Print usage help details |
| `-V`, `--version` | | Print version information |
| `doctor` | *(subcommand)* | Check system health — backend CLI availability, config integrity, cache status |
| `clean-cache` | `[-n, --dry-run]` | Remove stale cache entries for repos that no longer exist (preview with `--dry-run`) |
| `cache` | *(subcommand)* | List cached data files with sizes |
| `open` | `<entity> <id>` | Open an entity in the browser **without launching the TUI** — valid entities: `issue`, `mr`, `pr`, `pipeline`, `job`, `milestone` |
| `repos` | *(subcommand)* | List recently-used and sibling repositories |
| `review` | `threads\|comment\|submit\|reply\|resolve <n>` | Read and post MR/PR review comments **without launching the TUI**; prints JSON (see [Review from scripts and agents](#review-from-scripts-and-agents)) |

The TUI will launch in the terminal, auto-detecting the project context and fetching the Issues tab immediately.

### CLI subcommand examples

```sh
glab-tui doctor                     # run system diagnostics
glab-tui clean-cache --dry-run      # preview stale-cache cleanup
glab-tui clean-cache                # actually remove stale cache entries
glab-tui cache                      # list cached data files with sizes
glab-tui open issue 42              # open issue #42 in your browser
glab-tui open mr 7                  # open MR/PR #7 in your browser
glab-tui repos                      # list recently-used repositories
```

### Review from scripts and agents

`glab-tui review` runs the diff view's review operations without starting the TUI, so coding agents, scripts and CI bots can read threads and post review comments. It honours `-r/--repo` and `-d/--dir` (before or after `review`) and the same GitHub/GitLab detection as the TUI.

```sh
glab-tui review threads 42                                    # review threads as JSON
glab-tui review comment 42 --file src/a.rs --line 10 "body"   # one inline comment
glab-tui review comment 42 --file src/a.rs --line 10 --end-line 14 --side old "body"
glab-tui review submit 42 --event approve --body "LGTM" --input comments.json
glab-tui review submit 42 --event request-changes --input -  # comments from stdin
glab-tui review reply 42 --thread <id> "body"
glab-tui review resolve 42 --thread <id> [--unresolve]         # GitLab only
glab-tui review export 42 > review.md                         # drafts + open threads as Markdown
```

- **Output**: JSON on stdout. On failure (CLI not authenticated, MR/PR not found, a line outside the diff) nothing is printed to stdout, the error goes to stderr, and the exit code is non-zero.
- **`--input`** (file, or `-` for stdin): a JSON array of comments. `side` is `new` (default) or `old` and says which side of the diff `line`/`end_line` count on. Every anchor is checked against the MR/PR diff before anything is posted.

  ```json
  [
    { "file": "src/a.rs", "line": 10, "body": "single line" },
    { "file": "src/a.rs", "line": 3, "end_line": 6, "side": "old", "body": "range on removed lines" }
  ]
  ```

- **One review**: `submit` posts every comment together. GitHub gets a single `pulls/{n}/reviews` call; GitLab gets one draft note per comment followed by one `bulk_publish`, then `glab mr approve` for `--event approve` and the `--body` summary as a note. If a draft note or `bulk_publish` fails on GitLab, the draft notes already created are deleted again, so retrying does not post them twice. A failure after publishing (the approval or the summary) leaves the comments posted. GitLab has no request-changes verdict, so `request-changes` there only publishes the comments and summary. `comment` is a one-comment review.
- **Unchanged lines** carry both line numbers (GitLab requires both); GitHub anchors them on the new side.
- **`threads`** prints, per thread: `id` (pass it to `reply`/`resolve`), `classification` (`general`, `in-diff`, `outdated` against the current diff), `anchor` (`file`, `line`, `side`), `resolvable`, `resolved` and the `notes` (`id`, `author`, `body`, `created_at`). On GitHub, a review comment thread's id is the id of its first comment. The PR's conversation comments and the summaries of submitted reviews are listed too, as `general` threads whose id is the comment's or review's node id (`IC_…`, `PRR_…`). A review summary also carries `review_state` (`APPROVED`, `CHANGES_REQUESTED`, `COMMENTED` or `DISMISSED`), and its note `id` is `null`. A review submitted without a body is not listed.
- **`resolve`** on GitHub exits non-zero: it is not supported there. **`reply`** to a GitHub conversation comment or review summary exits non-zero too: GitHub only takes replies in review comment threads.
- **`export`** prints Markdown, not JSON: the draft comments the TUI saved for the MR/PR (from the repository's offline cache, else from a cache of a group above it) and every unresolved thread, each under its `file:line` anchor.

---

## Filtering, Grouping & Columns

Every table tab (Issues, MRs/PRs, Pipelines, Jobs, Runners, Releases, Todos, Milestones, Branches, Environments, Keys) can be tailored with column visibility, value-based filters, grouping, and sort order — all from a single **Configure View** popup.

### Column configuration & value-based filtering

1. Press **`Tab`** (or **`,`**) to open the **Configure View** popup.
2. The **COLUMNS** section lists every available column for the active tab, in display order. Use `j`/`k` (or arrows) to move through the popup, and `Tab` / `Shift+Tab` to jump to the next / previous section.
   - **`Space`** toggles whether a column is shown in the table.
   - **`J`** / **`K`** move the focused column right / left in the table. **Save View** keeps the order: `columns = [...]` lists the shown columns in display order. A column the list leaves out is hidden, and goes after the listed ones when you show it again. A list in alphabetical order, which is how earlier versions saved every list, is read as carrying no order, so those tables keep the built-in order.
   - **`Enter`** opens a **value-based filter** for that column: a searchable multi-select of the distinct values currently loaded. For example, on the Issues tab, `Enter` on the `State` column lets you filter to just `opened` issues — or on the `Labels` column, to specific labels.
3. Inside the filter selector: `Space` toggles values on/off, `/` or `f` fuzzy-searches the values, `Enter` applies the filter, `Esc` cancels. Selecting multiple values is supported (e.g. `opened` **and** `closed`).
4. Applied filters are shown as a count next to the column, e.g. `[x] State (1)`. Re-open the column, uncheck every value, and press `Enter` to clear the filter for that column; uncheck only some to widen it.

### Grouping & sort order

- The **GROUP BY** section lets you group rows by any column: move to a column and press **`Space`** or **`Enter`** to toggle grouping. Grouped rows are visually separated by headers.
- The **ORDER** section toggles between **Ascending** and **Descending** sort order for the current group-by column (or the default ordering when no group is set).

### Page size & theme

- **PAGE SIZE** controls how many items are fetched per tab. **`Enter`** on it puts it into edit mode.
- **THEME** lets you switch the color theme on the fly; selections persist via **Save View** below.

### Tabs & layout

These two sections apply to every tab.

- **TABS** lists every tab. `Space` shows or hides one (the last shown tab stays), and `J` / `K` move a shown tab later / earlier in the navigation bar and in the `h` / `l` order. Hiding the active tab moves to the first shown one.
- **LAYOUT** holds the navigation (position, visibility, width), the preview (placement, width, height) and the terminal pane (visibility, height). `Space` or `l` / `→` picks the next value, `h` / `←` the previous one.

### Saving & persistence

- The **Save View** button at the bottom of the popup writes the current layout — enabled columns in their order, group-by, order, filters, page size, the tab list and the `[layout]` settings — to `config.toml` (repo-local `.glab-tui/config.toml` or global `~/.config/glab-tui/config.toml`).
- Switching the repository or group, or drilling into a project, goes back to the saved column filters and exclusions and drops the ones set only for the session.

### Excluding values

In a column's value picker, `Space` keeps a value and `x` excludes it, and the two combine (Labels: keep `bug`, but not `wontfix`). A row is shown when it matches one of the kept values, or none is kept, and none of the excluded ones. One excluded value is enough to hide a row that has several (labels, assignees), and an empty cell is never excluded. On text columns such as `Title` or `Ref`, an exclusion matches the whole value, ignoring case. The column's row in the Configure View counts excluded values with a minus: `(2, -1)`.

Exclusions are saved with **Save View** or in a filter preset, or written by hand:

```toml
[mrs.column_exclusions]
Author = ["renovate-bot"]
```

### A note on filtering

> Column filters are applied **client-side, after data is fetched** — they only ever see the rows that were loaded. If you have many closed/merged items and want more open ones in the list, raise the **PAGE SIZE** in the Configure View popup (or set `page_size` in `config.toml`) so more rows are fetched to filter across.

---

## Key Bindings

> All tables below show the **default** keys. The **Config** column shows the key name to remap in `config.toml` (e.g. under `[keybindings.issues]`, `create_issue = "n"`). Keys you set replace the defaults of that action. `—` means the key belongs to a text field or an overlay outside the registry and is **not** remappable.

### Global

> Remappable via `[keybindings.global]` in `config.toml`, or `[keybindings.list]` for the `list.*` keys, which every list view handles after the tab's own keys.

| Key | Action | Config |
|---|---|---|
| `l` / `→` | Next tab | `next_tab` |
| `h` / `←` | Previous tab | `prev_tab` |
| `Tab` / `,` | Open the Configure View (`Space` toggle, `Enter` filter by column values, `J`/`K` reorder columns and tabs) | `configure` |
| `Alt+n` | Show / hide the navigation bar | `toggle_nav` |
| `Alt+t` | Show / hide the terminal pane | `toggle_terminal_pane` |
| `F` | Filter presets: switch the tab to a saved search, column filters, exclusions and grouping, or save the current ones under a name (`+ Save current view as…`, or type a new name into the filter). `r` renames and `d` deletes the highlighted preset | `filter_presets` |
| `Esc` | Close configure popup / overlay | — |
| `j` / `↓` | Move selection down | `list.next_row` |
| `k` / `↑` | Move selection up | `list.previous_row` |
| `Home` / `End` | Select the first / last row (with the detail pane closed) | `list.first_row` / `list.last_row` |
| `Enter` | Open details, zoom, then edit | `list.open` |
| `Esc` / `Backspace` | Go back: clear the selection, close details, leave a pipeline, clear the filter | `list.back` |
| `Esc` | Return from a project narrowed with `G` to its group | `leave_scope` |
| `J` | Scroll description panel down | `scroll_down` |
| `K` | Scroll description panel up | `scroll_up` |
| `Home` | Jump to the top of the description panel | `scroll_top` |
| `End` | Jump to the last line of the description panel | `scroll_to_end` |
| `PageDown` / `PageUp` | Scroll description panel by one page | `scroll_page_down` / `scroll_page_up` |
| `Ctrl+d` / `Ctrl+u` | Scroll description panel (or the list when it is hidden) by half a page | `scroll_half_page_down` / `scroll_half_page_up` |
| `/` | Open search / filter bar | `search` |
| `f` | Open search / filter bar, unless the tab uses `f` | `list.search` |
| `Enter` / `Esc` (in search) | Close search bar | — |
| `?` / `F1` | Show help: type to filter; `↑`/`↓`, `Ctrl+N`/`Ctrl+P`, `PgUp`/`PgDn`, `Ctrl+D`/`Ctrl+U`, `Home`/`End` or the mouse wheel scroll the list | `help` |
| `g` | Jump to issue/MR by ID; fetches from the API if not cached | `jump_to_id` |
| `>` / `<` | Sort list by next / previous visible column | `sort_next` / `sort_prev` |
| `=` | Reverse sort order | `sort_reverse` |
| `Ctrl+S` | Switch repository | `switch_repo` |
| `F5` / `Ctrl+R` | Refresh current tab | `refresh` |
| `u` | Check for updates | `list.check_updates` |
| `q` | Quit | `quit` |
| `Ctrl+C` | Quit, even from an overlay | `force_quit` |

---

### Dashboard tab

> Off by default: turn it on with `enabled = true` under `[dashboard]` in `config.toml` (when `[layout] tabs` lists your tabs, also add `"dashboard"` there or show it from the Configure View's TABS section), which also takes `person` (`"me"`, `"everyone"` or a login: whose work it opens on) and the idle thresholds `mr_idle_days` (7) and `issue_idle_days` (14). Built from the lists the other tabs fetch: refreshing the Dashboard refreshes the MRs/PRs, Issues, Pipelines, Milestones and Releases lists (in group scope, only those the backend can list for a group or organization). While it is open, the automatic refresh reads them every 5 minutes instead of every minute, and never reads organization pipelines, which cost one call per repository: `F5` and switching to the tab still do. Remappable via `[keybindings.dashboard]` in `config.toml`.
>
> The MR/PR and Issues cards count queues for the person the Dashboard shows: you by default (your login comes with the MR/PR list's review state, everyone's work is shown until it is known), everyone, or a contributor. For a person, MR/PR queues cover the ones they author, are assigned or review, and issue queues the ones assigned to them (unassigned: the ones they opened). Idle means not updated for `mr_idle_days` (MRs/PRs) or `issue_idle_days` (issues). Overdue and due-soon queues are GitLab only, since GitHub issues have no due date. Waiting for review, changes requested, ready to merge and blocked count only the MRs/PRs whose review state loaded, and are left out in a GitHub organization, whose PR search carries none. The counts only see the rows the MRs/PRs and Issues tabs fetched, so a card's bottom border adds `(newest N only)` when its list is as long as one fetch returns (GitLab: `page_size` rounded up to whole `api_per_page` pages, GitHub: ten times `page_size`, at most 100 in an organization) and `(State filter hides open)` when the tab's State filter has GitHub list only merged or closed rows of a repository. The Contributors card does the same while it shows open work.
>
> The Contributors card shows open work by default: open MRs/PRs authored or assigned (`MRs`, `PRs` on GitHub), MRs/PRs waiting for their review (`rev`), assigned open issues (`iss`) and overdue ones (`ovd`). `rev` shows `-` in a GitHub organization and `ovd` on GitHub, which cannot fill them. `w` switches it to activity in the last 24 hours, 7 days or 30 days: pushes (`psh`, a push of several commits counts once), comments (`com`), review thread comments (`thr`) and reviews (`rvw`), and the activity lists follow the same window. People are listed by login. `>` / `<` sort them by a column, highest first, and `=` reverses. The activity comes from the repository's feed (GitLab project events filtered with `after`, GitHub repository events), read back 30 days once per Dashboard refresh, in repository scope only. GitLab reads at most 10 pages of 100 events and GitHub serves at most 300 events, so when the feed ends inside the window the card's bottom border says where (`feed ends 9 days ago`). When a page after the first fails, the pages already read are kept, the card's bottom border says `read failed past 9 days ago` and the list title gives the error. `Enter` on a comment, thread comment or review opens the issue or MR/PR it was made on.

| Key | Action | Config |
|---|---|---|
| `Enter` | One level down: from the tab into the cards, from a card into its queues or people (Pipelines, Milestones and Releases go straight to their list). On an MR/PR or issue queue it lists that queue in the MRs/PRs or Issues table below the cards, with that tab's keys and preview, and `Esc` (after clearing a search) returns to the queues. On a person it lists their items, and the person becomes the one the cards count for | — |
| `Esc` | One level up | — |
| `h` / `l` / `←` / `→` | Move to the card on the left / right (on the tab level they switch tabs) | — |
| `j` / `k` / `↓` / `↑` | Move to the card below / above, the next / previous queue or person inside a card, or the next / previous item in the list | — |
| `Home` / `End` | The first / last card, row or item | — |
| `Enter` (in the item list) | Open the issue, MR/PR, pipeline, milestone or release in its tab with the preview open | — |
| `w` | Contributors: open work, then activity in the last 24 hours, 7 days, 30 days | `cycle_window` |
| `>` / `<` / `=` | Sort contributors by the next / previous column, highest first / reverse | `sort_next` / `sort_prev` / `sort_reverse` (global) |

---

### Issues tab

> Remappable via `[keybindings.issues]` in `config.toml`.

| Key | Action | Config |
|---|---|---|
| `n` | Create new issue (prompts for title) | `create_issue` |
| `e` | Open edit menu for selected issue (opens bulk edit menu when multiple are selected) | `edit_entity` |
| `Alt+a` | Assign or unassign people without the edit menu (see [Assigning people from the list](#assigning-people-from-the-list)) | `assign` |
| `m` | Create MR/PR from selected issue | `create_mr` |
| `c` | Close selected issue | `close_entity` |
| `r` | Reopen selected issue | `reopen_entity` |
| `d` | Delete selected issue (with confirmation) | `delete_entity` |
| `y` | Copy selected issue as `[#42: Title](URL)` | `copy_reference` |
| `o` | Open selected issue in browser | `open_in_browser` |
| `Space` | Select issue for bulk editing | `select_issue` |
| `v` | Toggle select mode (yazi-style contiguous selection) | `selection_toggle` |
| `M` | Jump to related Merge Requests / Pull Requests (single target jumps directly; multiple targets open a selector) | `jump_related_mrs` |
| `J` | Scroll description panel down | `scroll_down` |
| `K` | Scroll description panel up | `scroll_up` |

#### Assigning people from the list

`Alt+a` on the Issues and Merge Requests tabs opens a people picker for the highlighted row, or for every selected row that is still loaded (`Space`, or `v` select mode). `Space` toggles a person, `Enter` applies the change at once and `Esc` discards it (with a filter set, the first `Esc` clears the filter). People already assigned are listed first. The list holds up to 100 members per project: for anyone it lacks, type the name into the filter (`/`), leave the filter with `Enter` and press `Space` on the `+ Create` row.

With several rows selected, a person assigned to only some of them has a third marker. They stay as each row has them until you toggle them: once assigns them to every row, twice to none, and a third time brings the third marker back. Rows from several projects offer the people who can be assigned in all of those projects. When a row fails, the others are still changed, and the failed rows are selected again. `Alt+a` does not open while an earlier `Alt+a` change of one of its rows is still being sent.

**Issue edit menu fields**

| Field | Input method |
|---|---|
| Title | Inline text input |
| Labels | Searchable multi-select (fetched from GitLab/GitHub) |
| Assignees | Searchable multi-select (fetched from project members) |
| Milestone | Searchable single-select (fetched from project) |
| Confidential | Single-select: Public / Confidential *(GitLab only)* |
| Due Date | Interactive calendar date picker (`Enter` to open; `h`/`l` month, `j`/`k` day) *(GitLab only)* |
| Weight | Inline text input (integer) *(GitLab only)* |
| Description | Opens `$EDITOR` (or press `Ctrl+E`) |

---

### Merge Requests tab

> Remappable via `[keybindings.mrs]` in `config.toml`. `R` and `Y` are free in a GitHub organization, and `P` in a GitLab group.

| Key | Action | Config |
|---|---|---|
| `n` | Create MR from issue ID (prompts for issue IID) | `create_mr` |
| `e` | Open edit menu for selected MR (opens bulk edit menu when multiple are selected) | `edit_entity` |
| `Alt+a` | Assign or unassign people without the edit menu (see [Assigning people from the list](#assigning-people-from-the-list)) | `assign` |
| `a` | Approve selected MR | `approve_mr` |
| `A` | Revoke your approval *(GitLab only)* | `revoke_mr` |
| `R` | Rebase source branch onto target | `rebase_mr` |
| `m` | Merge selected MR (squash + remove source branch). On GitHub, a stacked PR merges together with every open PR below it in its stack, all or nothing, and the dialog lists them first | `merge_mr` |
| `y` | Copy selected MR/PR as formatted Markdown link (`[!42: Title](URL)` / `[#42: Title](URL)`) | `copy_reference` |
| `Y` | Browse and jump to PR in a GitHub stacked PR chain | `view_stack` |
| `I` | Jump to linked issues from selected MR | `jump_linked_issues` |
| `D` | View diff of selected MR in terminal | `view_diff` |
| `Alt+d` | View only the changes since your last review of the selected MR (see the diff view notes below) | `view_diff_since_review` |
| `P` | View related pipelines from MR detail | `view_related_pipelines` |
| `Space` | Select MR for bulk editing | `select_mr` |
| `v` | Toggle select mode (yazi-style contiguous selection) | `selection_toggle` |
| `o` | Open selected MR in browser | `open_in_browser` |
| `s` | Toggle Draft / Ready status | `toggle_draft` |
| `c` | Close selected MR | `close_entity` |
| `r` | Reopen selected MR | `reopen_entity` |
| `d` | Delete selected MR (with confirmation) *(GitLab only)* | `delete_entity` |
| `J` | Scroll description panel down | `scroll_down` |
| `K` | Scroll description panel up | `scroll_up` |
| *(unbound)* | Check out the selected MR/PR's head into a git worktree beside the checkout (see [Worktrees](#worktrees)) | `add_worktree` |

**MR edit menu fields**

| Field | Input method |
|---|---|
| Title | Inline text input |
| Labels | Searchable multi-select |
| Assignees | Searchable multi-select |
| Reviewers | Searchable multi-select |
| Milestone | Searchable single-select |
| Target Branch | Inline text input |
| Status (Draft/Ready) | Single-select |
| Description | Opens `$EDITOR` (or press `Ctrl+E`) |

---

### Diff View

Press `D` on an MR/PR to open its diff. Use `Tab` to move focus between the **file tree** and the **diff pane**.

> Remappable via `[keybindings.diff]` in `config.toml`.

| Key | Action | Config |
|---|---|---|
| `Esc` | Leave the search, then the selection, focus the file tree, show the tree, then exit the diff view. With draft comments pending, asks to **Submit**, **Keep drafts** (close, keep them for later), **Discard** them, or **Cancel** (`Esc`, back to the diff) | `back` |
| `q` | Cancel the current selection, or exit the diff view (asking first with drafts pending, as above) | `close` |
| `Tab` | Toggle focus between file tree and diff pane | `toggle_focus` |
| `h` / `←` | In file tree: collapse directory; in diff: focus file tree | `focus_files` |
| `l` / `→` | In file tree: expand directory / open file | `focus_diff` |
| `j` / `↓` | Move down (file tree or diff lines) | `next_line` |
| `k` / `↑` | Move up (file tree or diff lines) | `previous_line` |
| `J` / `K` | Scroll 10 lines / jump 10 files | `page_down` / `page_up` |
| `Ctrl+d` / `Ctrl+u` | Move half a page (file tree or diff lines) | `global.scroll_half_page_down` / `global.scroll_half_page_up` |
| `Enter` / `Space` | In file tree: open file; in diff: toggle zoom (hide/show file tree) | `open` |
| `[` / `]` | Previous / next hunk | `previous_hunk` / `next_hunk` |
| `z` / `Z` | Collapse / expand all files | `collapse_all` / `expand_all` |
| `m` | Mark / unmark file as reviewed (on a directory: every file below it) | `toggle_reviewed` |
| `M` | Hide / show reviewed files in the file tree | `toggle_hide_reviewed` |
| `H` | Mark / unmark the hunk under the cursor as reviewed | `toggle_hunk_reviewed` |
| `F` | Fold / unfold the selected file's diff (on a directory: every file below it), for the session | `toggle_fold` |
| `d` | Toggle unified / side-by-side layout, pinned for the session | `toggle_side_by_side` |
| `1` / `2` | Pin side-by-side / unified layout for the session | `layout_side_by_side` / `layout_unified` |
| `0` | Pick the layout from the width again: side-by-side when the diff pane has at least 121 columns inside its border (two 60-column sides and the divider), unified below | `layout_auto` |
| `v` / `V` | Start / stop multi-line selection for comments | `toggle_selection` |
| `c` | Add comment on current line / selection | `comment` |
| `C` | Add comment via external `$EDITOR` | `comment_in_editor` |
| `e` | Add code suggestion via `$EDITOR` | `suggest` |
| `o` | Open the file under the cursor in `$EDITOR` at the cursor's line, from the MR/PR's worktree once one was added, else from the local checkout | `open_in_editor` |
| *(unbound)* | Check out the MR/PR's head into a git worktree beside the checkout (see [Worktrees](#worktrees)) | `add_worktree` |
| `a` | Open comment actions menu (reply, resolve, edit, delete) | `comment_actions` |
| `T` | Review threads overview: every thread, including general and outdated ones | `review_threads` |
| `r` | Submit review: pick Comment / Approve / Request changes / Keep as draft with `j`/`k`, move into the summary with `j` past the last verdict or `Tab`, type it (or `Ctrl+E` for `$EDITOR`) and submit. A failed submission shows its error in the dialog and keeps the drafts. On GitLab, a failure after the comments are published (the approval or the summary) leaves them posted: do not resubmit them | `submit_review` |
| `X` | Copy the draft comments and unresolved threads to the clipboard as Markdown | `export_review` |
| `/` / `f` | Search within diff | `search` |
| `Ctrl+n` | Next search match | `search_next` |
| `Ctrl+p` | Previous search match | `search_previous` |
| `?` / `F1` | Show help | `global.help` |

**Marking files as reviewed.** On a large MR, press `m` to tick off a file you are done with — from the file tree, or from the diff pane, where it marks the file you are currently reading. Reviewed files get a check indicator and fade to muted; a directory fades **and folds itself** once every file below it is reviewed — cascading up through parents, so a finished branch collapses to a single line — and the tree header shows your progress (`12/200`). Unmarking reopens the directory, and a completed directory you reopen by hand stays open. Press `M` to hide reviewed files altogether and leave only the pending ones. Marks are stored per MR/PR in `~/.cache/glab-tui/<repo>.json` together with a fingerprint of each file's diff, and restored the next time you open the same diff: a file whose diff changed since you marked it (a new push, or a rebase that moved its hunks) comes back unreviewed with a "changed since review" indicator (`~` with `icons = "ascii"`), counted in the tree header, while untouched files keep their mark. Files that are no longer part of the diff are dropped. Marks saved by versions before the fingerprint existed are dropped once, since the version they covered is unknown.

**GitHub "Viewed" sync.** On GitHub, marks are your pull request's "Viewed" checkboxes: opening a diff loads their state alongside the diff and the comments, `m` updates GitHub in the background (rapid toggles are batched, a directory goes out in batches of up to 50 files), and a failed update reverts the mark with an error toast. Files GitHub reports as changed since you viewed them show the "changed since review" indicator and stay visible under `M`. Local marks are never uploaded on their own. When GitHub's viewed state can't be loaded (an SSO-protected organization, a token missing a scope), an error toast says so and the local marks apply. Marks made then stay local, and the next open that does load GitHub's state replaces them with it. Set `sync_viewed_files = false` to keep marks local. GitLab has no API for its "Viewed" checkboxes (they live in the browser's storage), so marks there are always local.

**Review threads overview.** Inline comments only appear under a line that is still in the diff, so plain MR/PR comments and threads whose line was rebased away are otherwise invisible. Press `T` to list every thread with its status (`UNRESOLVED` / `RESOLVED`), its location (`file:line`, `GENERAL`, or `OUTDATED`), the author, an excerpt, its age and the reply count; the lower pane shows the full thread. `j`/`k` move and wrap around at either end like the other lists, `Ctrl+d`/`Ctrl+u` move half a page, `g`/`G` jump to the first/last thread, `u` narrows the list to unresolved threads, `J`/`K` scroll the thread, `Enter` jumps the diff cursor to the thread's line (or to its file when the line is gone), `a` opens the usual reply / resolve / edit / delete actions, and `Esc` closes it. Jumping to a file you marked as reviewed unfolds its directory, and if `M` was hiding it, reviewed files are shown again. On GitHub the overview also lists the PR's conversation comments and the summary of every review submitted with a body, as `GENERAL` threads ordered by creation time. A review summary carries its verdict as a badge (`APPROVED`, `CHANGES REQUESTED`, `COMMENTED`, `DISMISSED`). Neither can be replied to or resolved: `a` offers edit and delete for a conversation comment, and nothing for a review summary.

**Changes since your last review.** `Alt+d` on an MR/PR opens a diff of only the commits pushed since your last submitted review: GitHub's latest review you submitted, or on GitLab your latest comment or approval, matched to the MR version it was made on. The diff is built with git in a local clone of the project (glab-tui fetches the two commits when the clone lacks them, without touching branches or the working tree), so open glab-tui in a clone of the project once first. The diff title shows the range. Removed lines cannot be commented on there, since their line numbers belong to the reviewed commit, and existing comments on removed lines show as outdated there for the same reason. Lines that a rebase or a revert brought into the range without being part of the whole diff cannot be commented on either, since GitLab and GitHub would refuse the comment and with it the whole review. Review marks made there last for the session only. `D` still opens the whole diff.

**Hunk marks.** `H` marks the hunk under the cursor as reviewed: its header fades and gets the reviewed indicator. Hunk marks are saved per MR/PR next to the file marks and survive pushes that only move the hunk, while a hunk whose lines changed comes back unmarked. Identical hunks of one file come back unmarked as soon as one of them changes, another identical hunk appears, or a new target base moves them, so a mark never moves to a hunk you did not mark.

**Folded files.** Lockfiles and generated files clutter a review. Files matching `[review] collapsed_files` (lockfiles and minified assets by default) open folded: the diff pane shows their header and one `N changed line(s) folded` row, and the tree marks them with a fold indicator. `F` unfolds or folds the selected file (or every file below a directory) for the rest of the session.

**Comment types.** With `[review] comment_types` set, `c`, `C` and `e` first ask for a type, and the comment is posted as `[type] text` (a suggestion gets the tag on its own line above the code block). Pick `(no type)` to skip it.

**Markdown export.** `X` copies the pending draft comments and the unresolved threads to the clipboard as Markdown, for a handoff or a review summary. `glab-tui review export` prints the same to stdout.

**Opening a line in your editor.** `o` opens the file under the cursor at the new-side line (a removed line at the line where it was), in the editor named by `$EDITOR` / `$VISUAL`, with the terminal handed over until it exits. The line goes on the command line the way the editor reads it: `hx`, `helix`, `subl` and `zed` take `file:line`, VS Code and its forks (`code`, `codium`, `cursor`, `windsurf`) `--goto file:line`, and every other editor `+line file` (vi, Vim, Neovim, Emacs, nano, Kakoune, micro). The file comes from the local checkout (the repository glab-tui runs in when one of its remotes or `gh repo set-default` names the MR/PR's project, else the recently used checkout of that project), so its lines match the diff only when that checkout is at the MR/PR head. A file the checkout lacks is refused with a toast.

<a id="worktrees"></a>**Worktrees.** Bind `add_worktree` under `[keybindings.diff]` and/or `[keybindings.mrs]` (it has no default key) to check an MR/PR's head out for other tools:

```toml
[keybindings.diff]
add_worktree = "W"

[keybindings.mrs]
add_worktree = "W"
```

It adds a worktree named after the checkout, `<checkout>-pr-<number>` on GitHub or `<checkout>-mr-<number>` on GitLab, with the head commit checked out detached (`git worktree add --detach`). The commit is fetched (`pull/<number>/head` or `refs/merge-requests/<number>/head`, forks included) only when the checkout lacks it, from the remote whose URL names the project (the `upstream` of a fork clone, say), else from `origin`. The fetch writes no ref but `FETCH_HEAD`, so your current branch, index and working tree are left alone. Once the worktree exists, `o` opens files from it, whose lines match the diff until the MR/PR gets new commits: press the key again to move the worktree to the new head (`git switch --detach --no-overwrite-ignore`). Uncommitted edits in the worktree are carried over, and git refuses the move when the new head would overwrite one or an ignored file. Commits you made in the worktree are left behind, reachable through `git reflog` there. A path that exists but is not a worktree of the checkout is refused and left alone.

---

### Pipelines tab

> Remappable via `[keybindings.pipelines]` in `config.toml`. GitLab has no group pipelines endpoint, so in GitLab group scope the tab is unavailable.

| Key | Action | Config |
|---|---|---|
| `Enter` | Drill into selected pipeline (show downstream pipelines or jobs) | `list.open` |
| `Alt+j` | View selected pipeline's own jobs directly (skip downstream pipelines) | `enter_jobs` |
| `Esc` / `Backspace` | Go back (jobs → pipelines, trace → jobs) | `list.back` |
| `n` | Create / run a pipeline with an interactive form (branch/ref, workflow inputs, variables) | `run_new` |
| `p` | Trigger a new pipeline from the current branch (`glab ci run --branch <branch>`) *(GitLab only)* | `trigger_pipeline` |
| `r` | Retry selected pipeline (or all checked pipelines). GitLab reruns its failed and canceled jobs, GitHub the whole run | `retry` |
| `R` | Retry only the failed jobs of the selected pipeline (or all checked pipelines) | `retry_failed` |
| `s` | Filter by status: All → Running → Failed → Success → All | `cycle_status_filter` |
| `i` | Show / hide the inspector: triggering commit, who triggered it, and each failed job with its failure reason | `toggle_preview` |
| `w` | Watch / unwatch the selected pipeline: it is polled every `watch_interval_seconds` (one API call per poll) and announced with the bell and a desktop notification (`watch_notification`) once it stops running. Watched rows show an eye (`@` in ASCII mode) in the Status column, and watches keep running after a group switch and after a repository switch on the same host (switching to a repository on another host stops the GitLab watches with an error, since `glab` would poll that host) | `toggle_watch` |
| `d` | Cancel selected pipeline | `cancel` |
| `y` | Copy selected pipeline URL | `copy_url` |
| `Y` | Copy selected pipeline ID (`#123`) | `copy_id` |
| `C` | Copy selected pipeline commit SHA | `copy_sha` |
| `o` | Open pipeline in browser | `open_in_browser` |
| `Space` | Check/uncheck pipeline for bulk retry | `select_pipeline` |
| `j` / `↓` | (in job view) move down | `list.next_row` |
| `k` / `↑` | (in job view) move up | `list.previous_row` |

**Inside a pipeline (job view)**

> Remappable via `[keybindings.jobs]` in `config.toml`.

| Key | Action | Config |
|---|---|---|
| `Enter` | Fetch and display job trace (toggle zoom when trace is open) | `view_trace` |
| `r` | Retry selected job (or all checked jobs) | `retry` |
| `S` | Start manual (blocked) job. GitLab only: hidden on GitHub | `start_job` |
| `c` | Cancel selected job (or all checked jobs), after a confirmation. GitLab only: hidden on GitHub | `cancel` |
| `d` | Download job artifact | `download_artifact` |
| `y` | Copy job web URL | `copy_url` |
| `Y` | Copy job ID | `copy_id` |
| `Alt+y` | Copy pipeline commit SHA | `copy_sha` |
| `E` | Jump to the next failure line in the job trace (fetches the trace first when it is not shown) | `jump_to_failure` |
| `o` | Open job in browser | `open_in_browser` |
| `e` | Open job trace in `$EDITOR` | `view_trace_editor` |
| `p` | Switch to pipeline selector. Not in a GitLab group | `enter_pipeline` |
| `s` | Select all jobs in the current stage | `select_stage` |
| `w` | Toggle trace word wrap | `toggle_trace_wrap` |
| `f` | Follow the trace of a running job: every 5 seconds, append what the log gained (GitLab asks only for the new bytes) | `toggle_trace_follow` |
| `Space` | Check/uncheck job for bulk retry/cancel | `select_job` |
| `Esc` | Clear the job trace search (before going back) | `clear_trace_search` |
| `Esc` / `Backspace` | Go back (trace → jobs → pipelines) | `list.back` |
| `j` / `↓` | (in trace view) scroll down | `list.next_row` |
| `k` / `↑` | (in trace view) scroll up | `list.previous_row` |
| `PageDown` / `PageUp` | (in trace view) page down / up | `global.scroll_page_down` / `global.scroll_page_up` |
| `Ctrl+d` / `Ctrl+u` | (in trace view) scroll half page down / up | `global.scroll_half_page_down` / `global.scroll_half_page_up` |
| `Home` / `End` | (in trace view) jump to top / bottom | `global.scroll_top` / `global.scroll_to_end` |

glab-tui reads at most the first 16 MiB of a job log. A longer one is marked `[TRUNCATED: first 16 MiB]` in the pane title (press `o` to open the full log in the browser). A diff larger than 32 MiB is refused with an error rather than shown in part. `f` follows a trace only on GitLab: on GitHub it opens the search.

---

### Runners tab

> Remappable via `[keybindings.runners]` in `config.toml`. Pause, resume and edit are GitLab-only: GitHub's runner API has no pause, resume or description endpoint, so on GitHub these keys are free. The tab lists a single repository's runners, so it is unavailable in group scope.

| Key | Action | Config |
|---|---|---|
| `p` | Pause selected runner | `pause` |
| `r` | Resume (un-pause) selected runner | `resume` |
| `e` | Edit runner description (inline text input) | `edit_description` |
| `o` | Open runner in browser | `open_in_browser` |
| `s` | Cycle the Status filter: Online, Paused, Offline, all (Online, Offline, all on GitHub, whose runners cannot be paused) | `cycle_status` |
| `y` | Copy runner URL | `copy_url` |
| `Y` | Copy runner ID | `copy_id` |

The preview lists each runner's type (instance, group or project), tags, version, last contact, IP address and URL. On GitLab the tags, version, last contact and IP address come from one `glab api graphql` query over the project's runners, and the IP address only appears when a runner manager reports one (GitLab 17 and later no longer report the runner's own IP). On GitHub the runner's labels are its tags, and type, version, last contact and IP address are not available. A runner that is paused shows `PAUSED` whatever its connection state. The `Tags` column (shown by default) can be searched and filtered by tag from the column configurator, where the `Type`, `Version` and `Last Contact` columns can be enabled too.

---

### Releases tab

> Remappable via `[keybindings.releases]` in `config.toml`.

| Key | Action | Config |
|---|---|---|
| `Enter` | View release details in terminal | `list.open` |
| `n` | Create a new release (tag, name, description) | `create_release` |
| `e` | Edit selected release | `edit_release` |
| `d` | Delete selected release (with confirmation) | `delete_release` |
| `o` | Open release in browser | `open_in_browser` |

---

### Milestones tab

> Remappable via `[keybindings.milestones]` in `config.toml`.

| Key | Action | Config |
|---|---|---|
| `n` | Create new milestone (title, description, start & due date) | `create_milestone` |
| `e` | Edit selected milestone | `edit_milestone` |
| `c` | Close selected milestone | `close_milestone` |
| `r` | Reopen selected milestone | `reopen_milestone` |
| `d` | Delete selected milestone (with confirmation) | `delete_milestone` |
| `o` | Open milestone in browser | `open_in_browser` |

---

### Todos tab

On GitLab this tab shows **Todos**, on GitHub it shows **Notifications**. It lists unread items only until `r` toggles read (GitHub) or done (GitLab) items on, and the tab title shows the active filter (`Unread` / `All`). Every action updates the list as soon as the CLI call succeeds, and a failed call raises an error toast.

The State and Type columns are badges (`NEW` / `READ`, `Issue` / `MR` or `PR`). `p` opens the preview, which renders the comment that triggered the item as Markdown, or the target's description when there is none, with the reason and author. GitLab todos carry it in the list. GitHub fetches the latest comment (or the issue / PR body) once the cursor rests on a notification.

Select items with `Space`, or with `v` and the cursor (yazi-style), then press `Enter` or `d` to mark every selected item read or done in one go. `Esc` clears the selection.

> Remappable via `[keybindings.todos]` in `config.toml`.

| Key | Action | Config |
|---|---|---|
| `Enter` | Mark item as read and jump to its issue / MR in the item's own project (an item outside the current scope reports an error instead and stays unread, open it with `o`). With a selection, marks every selected unread item read without leaving the tab | `mark_as_read` |
| `d` | Mark item (or every selected item) as done (GitHub removes it from the inbox. GitLab has no read state, so read and done are the same there) | `mark_as_done` |
| `A` | Mark all items as read (with confirmation) | `mark_all_as_read` |
| `U` | Unsubscribe from the item's thread (GitLab: issues and MRs only) | `unsubscribe` |
| `r` | Toggle showing read / done items | `toggle_show_read` |
| `o` | Open item in browser | `open_in_browser` |
| `Space` | Toggle the item in the selection | `select_todo` |
| `v` | Toggle select mode (paint selection while navigating) | `selection_toggle` |
| `Ctrl+a` | Select every filtered item | `select_all` |
| `y` | Copy the target's URL | `copy_url` |
| `Y` | Copy the target's reference (`#123`, or `!456` for a GitLab MR). Targets glab-tui has no view for, such as releases or check suites, have none | `copy_reference` |
| `p` | Show / hide the preview | `toggle_preview` |

---

### Branches tab

> Remappable via `[keybindings.branches]` in `config.toml`.

| Key | Action | Config |
|---|---|---|
| `n` | Create a new branch (prompts for name; based on the selected branch) | `create_branch` |
| `d` | Delete selected branch or bulk delete marked branches (with confirmation) | `delete_branch` |
| `C` | Checkout / switch to branch | `checkout_branch` |
| `m` | Create Merge Request / Pull Request from branch | `create_mr` |
| `Space` | Toggle branch selection | `select_branch` |
| `v` | Toggle select mode (yazi-style contiguous selection) | `selection_toggle` |
| `Ctrl+a` | Select all visible branches | `select_all` |
| `y` | Copy selected branch name | `copy_branch` |
| `o` | Open branch in browser | `open_in_browser` |

---

### Environments tab

`Enter` lists the highlighted environment's deployments, newest first, above the selected deployment's details, and moves the focus to them: `j`/`k`, `Home`/`End` then select a deployment instead of an environment. `Tab` moves the focus back and forth, `Esc` returns it to the environment list. While deployments are listed `Tab` is taken, so open the Configure View with `,`. Selecting another environment drops the listed deployments.

> Remappable via `[keybindings.environments]` in `config.toml`.

| Key | Action | Config |
|---|---|---|
| `Enter` | List the selected environment's deployments and focus them | `view_deployments` |
| `Tab` | Move the focus between the environment list and its deployments | `focus_deployments` |
| `R` | Roll back to the selected deployment (with confirmation). GitLab re-runs the deployment's job. GitHub creates a deployment record of its commit, which only deploys if a workflow runs `on: deployment` | `rollback_deployment` |
| `e` | Open the selected deployment's job log in `$EDITOR`. GitLab only: hidden on GitHub, whose deployments carry no job | `view_deployment_log` |
| `d` | Stop the environment (with confirmation). GitLab runs its stop action. GitHub, which has no stop, marks its live deployment (the newest whose latest status is success) inactive | `stop_environment` |
| `y` | Copy the environment's external URL | `copy_url` |
| `o` | Open environment in browser | `open_in_browser` |

---

### Keys tab

Account scoped: it lists the signed-in account's keys in every repository or group scope, and the top bar shows `user@host`. The SSH section lists each key's type, SHA-256 fingerprint, usage and expiry (GitHub lists its authentication and signing keys as separate rows and has no expiry), the GPG section its key ID, email, creation month and status. `J`/`K` jump between the sections, and the row keys, `y`, `d` and `a` act on the section you are in. `Enter` opens the public key in the preview.

`a` lists what this machine has: the readable `*.pub` files of `~/.ssh` in the SSH section, the keys of `gpg --list-keys` in the GPG section. Picking an SSH key asks for its title, prefilled from the key's comment. `A` reads the clipboard and adds an SSH public key (asking for a title) or an armored GPG public key, and refuses a private key. Keys are passed to `gh` / `glab` by file path, never on the command line. The muted Local line under the tables compares the local keys with the account by fingerprint: `id_ed25519.pub = work-laptop` or `id_new.pub missing`, `gpg 3AA5C343…7BD2 present` or `missing`. `d` always asks first and shows the fingerprint. A GPG key without one shows its key ID on GitHub, or the server's id on GitLab without `gpg`, each labelled as what it is. `y` copies only a fingerprint: on such a key it reports that the host lists none and leaves the clipboard alone.

On GitHub the lists come from `gh api user/keys`, `user/ssh_signing_keys` and `user/gpg_keys`, which need the `read:public_key`, `read:ssh_signing_key` and `read:gpg_key` token scopes (`gh auth refresh -s ...`). GitLab lists with `glab api user/keys` / `user/gpg_keys`. Both delete through the same endpoints, while `gh ssh-key` / `gh gpg-key` and `glab ssh-key` / `glab gpg-key` add keys, so an add passes the key by file path and never records it in the Terminal log. The list replies, which hold your public keys, are logged like any other call. GitLab lists a GPG key as armored text only, so the local `gpg` reads its key ID, emails and dates, and without `gpg` the row shows the server's id.

> Remappable via `[keybindings.keys]` in `config.toml`.

| Key | Action | Config |
|---|---|---|
| `J` / `K` | Jump to the next / previous section | `next_section` / `previous_section` |
| `a` | Add a local key: `~/.ssh/*.pub`, or the GPG keyring in the GPG section | `add_from_file` |
| `A` | Add the SSH or GPG public key on the clipboard | `add_from_clipboard` |
| `d` | Delete the selected key (with confirmation, showing its fingerprint) | `delete` |
| `y` | Copy the selected key's fingerprint | `copy_fingerprint` |

---

### Terminal tab

Logs every `glab` / `gh` command the TUI executes and the `git` calls its backends make, with success/failure status. The log keeps the most recent 1,000 entries and drops older ones. The search bar (`/` or `f`) filters it by command or status, and `s` narrows it to failed or successful commands. Without wrapping, the bottom row of the view is highlighted and is the entry the inspect, copy and re-run keys act on. While wrapping, they act on the newest entry.

`Enter` (or `P`) opens the command inspector: the full command line, exit code, start time, duration, the error, and the command's stderr and stdout (each kept up to 16 KiB). `y`, `Y` and `r` work inside it too, on the inspected entry. Re-running asks for confirmation, runs the exact recorded `glab` / `gh` / `git` call again (including the request body of an `api --input -` call) and logs it as a new `Rerun:` entry. It does not refresh any tab. Entries that only describe an action, such as custom commands, record no call and cannot be re-run.

> Remappable via `[keybindings.terminal]` in `config.toml`.

| Key | Action | Config |
|---|---|---|
| `j` / `↓` | Scroll log down | `list.next_row` |
| `k` / `↑` | Scroll log up | `list.previous_row` |
| `Enter` / `P` | Inspect the highlighted entry | `inspect_command` |
| `s` | Cycle the status filter: All, Errors, Success | `cycle_status_filter` |
| `r` | Re-run the highlighted entry's `glab` / `gh` / `git` call after a confirmation | `rerun_command` |
| `w` | Toggle line wrapping | `toggle_wrap` |
| `y` | Copy the highlighted entry's command line to the clipboard (the newest entry while wrapping) | `copy_command` |
| `Y` | Copy the highlighted entry's output (stdout, then stderr), or its error when it printed nothing | `copy_output` |
| `C` | Clear the log | `clear_log` |

In the inspector, the `[keybindings.list]` row keys (`next_row` / `previous_row`: `j`/`k`, `Down`/`Up`; `first_row` / `last_row`) and the `[keybindings.global]` scroll keys (`J`/`K`, Home/End, PageUp/PageDown, `Ctrl+d`/`Ctrl+u`) scroll, and the `list.back` keys (`Esc`, `Backspace`), the `quit` key (`q`) or the `inspect_command` keys (`Enter`, `P`) close it.

---

### Selector overlays (labels, assignees, etc.)

Searchable multi-select popups are used for choosing labels, assignees, reviewers, milestones, and for **value-based column filtering** (see [Filtering, Grouping & Columns](#filtering-grouping--columns)).

> Remappable via `[keybindings.selector]` in `config.toml`. Keys typed while filtering go into the filter.

| Key | Action | Config |
|---|---|---|
| `j` / `↓` | Move down | `next` |
| `k` / `↑` | Move up | `previous` |
| `Space` | Toggle selection | `toggle` |
| `x` | Exclude the value (column filtering only) | `exclude` |
| `f` / `/` / `i` | Enter filter/search mode | `filter` |
| `Backspace` | Delete last character in filter | — |
| `Enter` | Confirm selection and apply (while filtering: leave the filter) | `confirm` |
| `Esc` | Clear the filter, then cancel and return to edit menu (while filtering: leave the filter) | `close` |
| `r` | Filter presets picker: rename the highlighted preset | `rename` |
| `d` | Filter presets picker: delete the highlighted preset, after a confirmation | `delete` |

> If you type a value that doesn't exist in the list, a **`+ Create "…"`** option appears at the top, letting you create a new label inline.

### Confirmation dialogs

Every destructive action (close, reopen, delete, revoke, cancel, stop, roll back, mark all read) opens a confirmation dialog first, whatever key it is bound to.

> Remappable via `[keybindings.dialog]` in `config.toml`.

| Key | Action | Config |
|---|---|---|
| `j` / `↓` | Next option / button row | `next_field` |
| `k` / `↑` | Previous option / button row | `previous_field` |
| `l` / `→` | Next button | `next_button` |
| `h` / `←` | Previous button | `previous_button` |
| `Tab` / `Shift+Tab` | Next / previous control | `next` / `previous` |
| `Space` | Toggle the focused option | `toggle_option` |
| `Enter` | Activate the focused button | `activate` |
| `y` / `Y` | Submit while the Submit button is focused | `submit` |
| `Esc` | Cancel | `cancel` |

---

## Dependencies

| Crate | Version | Purpose |
|---|---|---|
| [`ratatui`](https://crates.io/crates/ratatui) | 0.30.2 | TUI rendering framework |
| [`crossterm`](https://crates.io/crates/crossterm) | 0.29.0 | Cross-platform terminal I/O and event streaming |
| [`tokio`](https://crates.io/crates/tokio) | 1.53 (full) | Async runtime for concurrent data fetching |
| [`serde`](https://crates.io/crates/serde) | 1.0 (derive) | Serialization / deserialization |
| [`serde_json`](https://crates.io/crates/serde_json) | 1.0 | Parsing JSON responses from `glab api` |
| [`toml`](https://crates.io/crates/toml) | 1.1 | Parsing `config.toml` and theme files |
| [`anyhow`](https://crates.io/crates/anyhow) | 1.0 | Ergonomic error handling |
| [`async-trait`](https://crates.io/crates/async-trait) | 0.1.92 | Async trait support for Backend trait |
| [`clap`](https://crates.io/crates/clap) | 4 (derive) | CLI argument parsing for subcommands |
| [`serde-saphyr`](https://crates.io/crates/serde-saphyr) | 1.1 (deserialize) | Parsing `workflow_dispatch` inputs from GitHub workflow files |
| [`chrono`](https://crates.io/crates/chrono) | 0.4 | Timestamp formatting ("2 hours ago") |
| [`tempfile`](https://crates.io/crates/tempfile) | 3.10 | Temporary files for editor integration |
| [`fuzzy-matcher`](https://crates.io/crates/fuzzy-matcher) | 0.3 | Fuzzy search/filter across table columns |
| [`syntect`](https://crates.io/crates/syntect) | 5 | Syntax highlighting in diff and preview panes |
| [`two-face`](https://crates.io/crates/two-face) | 0.5 | bat's syntax definitions for syntect (TypeScript, TOML, Dockerfile, Kotlin, Swift, Nix, Zig, Terraform, Svelte, Vue, …) |
| [`similar`](https://crates.io/crates/similar) | 3.2 | Word-level diff of changed lines in the diff view |
| [`pulldown-cmark`](https://crates.io/crates/pulldown-cmark) | 0.13.0 | CommonMark and GFM markdown renderer for details panes |
| [`arboard`](https://crates.io/crates/arboard) | 3.6 | System clipboard integration for copy shortcuts |
| [`libc`](https://crates.io/crates/libc) | 0.2 | POSIX process management and terminal session isolation |

All API calls are made by shelling out to `gh api` or `glab api` (depending on the repository host; you only need the CLI matching the service you use) — no personal access token or direct HTTP client is required inside the binary.

---

## Project Structure

```
src/
├── main.rs          # Entry point: terminal setup and the effect-executing event loop
├── update/          # update(app, event) -> Vec<Effect>: applies every event to App
├── effect.rs        # Effect: what update asks the loop to do (spawn, suspend, quit)
├── app.rs           # App state, Tab enum, DiffView, DatePicker, filtering logic
├── config.rs        # Config/Theme loading, TOML generation
├── keymap.rs        # Action registry: every bindable key, its context, defaults, help label
├── event.rs         # Async event handler (keyboard, tick, async data events)
├── fetch.rs         # Per-tab data-fetching dispatch
├── git_helpers.rs   # Git remote parsing, current branch, workflow file detection
├── editor.rs        # External editor integration ($EDITOR)
├── local_checkout.rs # Where a project's files are on disk: checkout, MR/PR worktree
├── entity_editor.rs # Edit-menu field change logic
├── dashboard.rs     # Dashboard selection, person scope and what each row lists
├── templates.rs     # Default issue/MR/PR description templates
├── cli.rs           # CLI subcommands (doctor, clean-cache, cache, open, repos, review)
├── cli/review.rs    # `review` subcommand: threads/comment/submit/reply/resolve as JSON
├── themes/          # Bundled theme TOML files
├── backend/         # CLI backend layer
│   ├── mod.rs       # Backend trait (~40 methods)
│   ├── glab.rs      # GlabBackend — shells out to glab CLI
│   └── gh.rs        # GhBackend — shells out to gh CLI
├── domain/          # Domain models + API logic
│   ├── mod.rs       # Module declarations
│   ├── client.rs    # GitlabClient wrapper (backend + page_size + event tx)
│   ├── dashboard.rs # Dashboard queues, workloads and summaries over the other tabs' lists
│   ├── issues.rs    # Issue struct + list/get/create/edit
│   ├── mr.rs        # MergeRequest/PR, DiscussionNote, NotePosition
│   ├── review.rs    # ReviewEvent + DraftComment, shared by the diff view and `review`
│   ├── pipelines.rs # Pipeline + Job types, dedup, retry logic, unit tests
│   ├── runners.rs   # Runner type + list/edit logic
│   ├── releases.rs  # Release type + list/create/edit
│   ├── milestones.rs# Milestone type + list/edit
│   ├── notifications.rs # Todo/notification type + list
│   ├── branches.rs  # Branch type + list/create/delete
│   └── deployments.rs # Environment + Deployment types
├── handlers/        # Keypress handlers, called from update
│   ├── mod.rs
│   ├── tabs.rs      # Per-tab keybinding handlers
│   ├── overlays/    # One module per overlay (submit dialog, selector, edit menu, ...)
│   ├── diff_view.rs # Diff view keys and review comment posting
│   └── mouse.rs     # Mouse handling
├── ui/              # Ratatui render functions
│   ├── mod.rs       # Re-exports
│   ├── inspector.rs # Unified entity inspector (preview/edit single-column layout)
│   ├── dashboard.rs # Dashboard cards, contributor table and item list
│   ├── tabs.rs      # Tab-specific render functions
│   ├── overlays.rs  # Overlay render functions (SubmitDialog, selectors, date picker)
│   ├── helpers.rs   # Shared UI helpers (badge styling, fuzzy cells)
│   ├── diff.rs      # Diff view render functions
│   └── modal.rs     # Unified modal component
└── utils/
    ├── mod.rs
    ├── cache.rs     # Offline caching
    ├── format.rs    # Time formatting, tab expansion, text wrapping
    ├── markdown.rs  # CommonMark and GFM Markdown rendering
    ├── ui.rs        # StatefulTable generic helper
    └── update.rs    # GitHub releases self-updater (curl, checksum-verified) with multi-target Linux selection
```

---

## Running Tests

```sh
just test       # unit tests
just check      # AGENTS.md size check, fmt check, clippy, unit tests and e2e tests
```

Unit tests live in several modules:
- [`src/domain/pipelines.rs`](src/domain/pipelines.rs) — pipeline job deduplication and stage-ordering logic.
- [`src/domain/mr.rs`](src/domain/mr.rs) — discussion note and review comment logic.
- [`src/app.rs`](src/app.rs) — selector fuzzy-matching and filter logic.

---

## Releasing

Releases are prepared from a maintainer's machine; CI builds the cross-platform release binaries and, on stable tags, publishes the Docker image to GHCR and the crate to crates.io.

```sh
scripts/release.sh [patch|minor|major|nightly]   # default: patch
```

`scripts/release.sh` walks the whole release in one pass: it bumps the crate version, regenerates `CHANGELOG.md`/`README.md` and the demo GIFs via a headless `opencode run`, opens a `chore: prepare release vX.Y.Z` PR, pauses for you to review it, squash-merges it, tags and pushes the version, waits for the CI release build (which also publishes the Docker image and crate on stable tags), then writes the release notes.

Prerequisites: `gh` (authenticated), `opencode`, `cargo`, `jq`, and `vhs`/`ttyd`/`ffmpeg`/JetBrainsMono Nerd Font for the demo recordings. The script fails fast with a clear message when a prerequisite is missing.

---

## Contributing

1. Fork the repo and create a feature branch.
2. Keep commits atomic and follow [Conventional Commits](https://www.conventionalcommits.org/).
3. Add or update tests where relevant. A bug fix starts with a test that fails without the fix.
4. Run `just check` before opening a PR (the e2e tests need `cargo-nextest`).

### Development & Tasks (`just`)

The repository includes `rust-toolchain.toml` to automatically pin the Rust version for development and CI and the required components (`clippy`, `rustfmt`, `llvm-tools-preview`) via standard `rustup`. The minimum supported Rust version is `rust-version` in `Cargo.toml`, which the MSRV workflow checks.

A [`Justfile`](https://github.com/casey/just) is provided for running common tasks that mirror CI:

```sh
just check      # runs the AGENTS.md size check, fmt check, clippy, unit tests and e2e tests (mirrors CI)
```

Available recipes:
- `just run [args]` — run a debug build, passing `args` to glab-tui
- `just build` — build the release binary (`target/release/glab-tui`)
- `just install` — build, then copy the binary to the first directory in `PATH`
- `just fmt` / `just fmt-check` — format code or verify formatting
- `just lint` — run Clippy over all targets with `-Dwarnings`
- `just test` — run unit tests (`cargo test --lib --bin glab-tui`)
- `just e2e` — run the e2e mock suite, one process per test (`cargo nextest run --test e2e --no-fail-fast`, requires `cargo-nextest`)
- `just deny` — check advisories, licenses, duplicate versions and sources (requires `cargo-deny`)
- `just fuzz <target>` — fuzz `diff_parser`, `markdown` or `ansi_trace` for 60 seconds (requires nightly and `cargo-fuzz`)
- `just agents-md-size` — check that `AGENTS.md` stays within the ceiling in `scripts/check-agents-md-size.sh`
- `just check` — run the recipes CI's AGENTS.md size, Rustfmt, Clippy and Test jobs run (`agents-md-size`, `fmt-check`, `lint`, `test`, `e2e`)
- `just cov` — generate test coverage summary (requires `cargo-llvm-cov`)


---

## License

[`MIT`](LICENSE.md)
