# Packaging & Distribution

This document tracks in-repo packaging metadata and live upstream package repositories (see [issue #871](https://github.com/rcieri/glab-tui/issues/871)).

## In-Repo Packaging Metadata

- **`cargo-binstall`** (`[package.metadata.binstall]` in [`Cargo.toml`](../Cargo.toml)): maps the 7 Rust target triples built by [`.github/workflows/release.yml`](../.github/workflows/release.yml) to their GitHub Release archive names (`glab-tui-linux-{amd64,arm64}-ubuntu-22.04.tar.gz`, `glab-tui-linux-{amd64,arm64}-musl.tar.gz`, `glab-tui-macos-{amd64,arm64}.tar.gz`, and `glab-tui-windows-amd64.zip`).
- **`cargo-deb` & `cargo-generate-rpm`** (`[package.metadata.deb]` and `[package.metadata.generate-rpm]` in [`Cargo.toml`](../Cargo.toml)): build `.deb` and `.rpm` packages installing `glab-tui` to `/usr/bin/glab-tui` and `README.md` to `/usr/share/doc/glab-tui/README.md`, with `git` and `glibc >= 2.35` as runtime dependencies and `gh` / `glab` as suggested packages.
- **Self-managed channels** (automated by [`scripts/release.sh`](../scripts/release.sh) and [`.github/workflows/release.yml`](../.github/workflows/release.yml)):
  - crates.io (`glab-tui-crate`)
  - Docker image (`ghcr.io/rcieri/glab-tui`, built from [`Dockerfile`](../Dockerfile))
  - Prebuilt GitHub Release archives, `.deb`/`.rpm` packages, `.sha256` checksums, [`install.sh`](../install.sh), and [`install.ps1`](../install.ps1)

## Upstream Repositories

| Registry | Target Repository | Notes |
|---|---|---|
| **Homebrew Core** | `Homebrew/homebrew-core` | Packaged in `homebrew-core` (`brew install glab-tui`), replacing the deprecated `rcieri/homebrew-glab-tui` tap. |
| **Scoop Extras** | `ScoopInstaller/Extras` | Packaged in Scoop's `extras` bucket (`scoop bucket add extras && scoop install glab-tui`), replacing the deprecated `rcieri/scoop-glab-tui` bucket ([ScoopInstaller/Main#8929](https://github.com/ScoopInstaller/Main/pull/8929) was closed because it did not meet Main bucket criteria). |
| **Nix / nixpkgs** | `NixOS/nixpkgs` | Packaged at `pkgs/by-name/gl/glab-tui/package.nix` (`nix profile install nixpkgs#glab-tui`). |
