# Syntax highlighting: syntect now, tree-sitter only for structure, no LSP

Status: accepted, recorded from [#606](https://github.com/rcieri/glab-tui/issues/606). Raise an objection on that issue or in a new one that links it, not feature by feature in pull requests.

## Decision

- Highlighting stays on syntect, running bat's grammar set from `two-face`. How it is used (parse state per side of a file, grammar detection by file name and first line) is in the module doc of [src/syntax.rs](../src/syntax.rs).
- tree-sitter comes in only with a feature that needs a syntax tree: enclosing-function hunk headers, a symbol outline, structural code folding. Better highlighting alone is not such a feature.
- glab-tui does not embed an LSP client. Hover, go to definition and references happen in the reviewer's own editor, opened from the diff view (see [What to use instead](#what-to-use-instead)).

## Why not tree-sitter now

- **MSRV.** `tree-sitter` 0.27 declares `rust-version = "1.90"`, above glab-tui's 1.88 (`rust-version` in `Cargo.toml`, gated by `.github/workflows/msrv.yml`). Only the 0.26 line fits today.
- **C toolchain.** Every tree-sitter grammar is C, compiled by the `cc` crate in a build script. glab-tui compiles no C today, and the release workflow sets up no C compiler for its cross builds: the aarch64 GNU and x86_64 musl builds rely on what `cc` finds by default, and the aarch64 musl build has no aarch64 musl compiler at all.
- **Gain.** `two-face` already covers the languages reviewers ask for. The MSRV and toolchain cost would be paid at once for a highlighting win syntect mostly delivers.

## Adopting tree-sitter later

The change that adds a tree-sitter dependency is the change that ships the feature needing it, and it carries all of the following in the same pull request:

1. **A cargo feature.** The dependency is `optional = true` and enabled only through a named feature. Prefer [`arborium`](https://crates.io/crates/arborium) with only the `lang-*` features the feature needs, never the whole grammar set.
2. **An MSRV decision.** Either raise `rust-version` in `Cargo.toml` and say why in the pull request, or pin a version whose `rust-version` fits the current MSRV.
3. **Cross compilation.** `.github/workflows/release.yml` sets `CC_<target>` (and `AR_<target>` where the archiver differs) to a C compiler for every Linux target it builds, and the release matrix builds the feature on each.
4. **Lifting the ban.** `deny.toml` bans `tree-sitter`, `tree-sitter-language` and `arborium-tree-sitter` (every grammar crate and `arborium` depend on one of them), and `[graph] all-features = true` makes `cargo deny check` see them behind a feature too. The change removes those entries.

## Why no LSP client

- **Size.** It needs a worktree of the PR head, a registry of language servers, a column cursor the diff view does not have, and a file viewer for jumps that leave the diff. That is a new subsystem on the scale of the diff view.
- **Code execution.** Language servers for compiled languages (rust-analyzer, gopls, clangd) run build scripts, proc macros or plugins while indexing. Even a client limited to hover and definition would run the PR's own code, an execution surface glab-tui does not have.

## What to use instead

The reviewer's editor already has a language server. A `[[custom_keybindings.diff]]` command receives the `RepoPath`, `FilePath` and `LineNumber` under the diff cursor, so it can open that line in the editor, where hover, definition and references work with no code running inside glab-tui.

When the checkout is already on the PR branch, the editor alone is enough:

```toml
[[custom_keybindings.diff]]
key = "o"
name = "open in nvim"
command = "nvim +{{.LineNumber}} \"${GLAB_TUI_REPO_PATH:?}/$GLAB_TUI_FILE_PATH\""
```

Otherwise the line must be opened in a worktree of the PR branch, or definitions resolve against the wrong code. This variant uses [lazyworktree](https://github.com/chmouel/lazyworktree), a separate tool glab-tui does not install:

```toml
[[custom_keybindings.diff]]
key = "o"
name = "open in nvim (worktree)"
command = "cd \"${GLAB_TUI_REPO_PATH:?}\" && lazyworktree create --from-pr {{.PrNumber}} --update-on-existing --exec 'nvim +{{.LineNumber}} -- \"$GLAB_TUI_FILE_PATH\"'"
```

A built-in diff view key that opens the line in `$EDITOR`, and an opt-in action that checks the PR/MR head out into a worktree, are tracked in [#602](https://github.com/rcieri/glab-tui/issues/602). They are the documented alternative to go to definition inside glab-tui.

## Alternatives considered

- **Switch to `tree-sitter-highlight` now.** Rejected: it pays the MSRV and C toolchain cost immediately for a highlighting-only win.
- **A minimal read-only LSP client (hover and definition only).** Rejected: read-only clients for compiled languages still run build scripts or proc macros while indexing, so "read-only" does not avoid the code-execution surface.
