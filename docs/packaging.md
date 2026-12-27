# Packaging & Distribution

This document tracks live distribution channels and upstream package repositories (see [issue #871](https://github.com/rcieri/glab-tui/issues/871)).

## Self-Managed Channels

Automated by [`scripts/release.sh`](../scripts/release.sh) and [`.github/workflows/release.yml`](../.github/workflows/release.yml):

- crates.io (`glab-tui-crate`)
- Docker image (`ghcr.io/rcieri/glab-tui`, built from [`Dockerfile`](../Dockerfile))
- Prebuilt GitHub Release archives, `.sha256` checksums, [`install.sh`](../install.sh), and [`install.ps1`](../install.ps1)

## Upstream Repositories

| Registry | Target Repository | Notes |
|---|---|---|
| **Homebrew Core** | `Homebrew/homebrew-core` | Packaged in `homebrew-core` (`brew install glab-tui`), replacing the deprecated `rcieri/homebrew-glab-tui` tap. |
| **Scoop Extras** | `ScoopInstaller/Extras` | Packaged in Scoop's `extras` bucket (`scoop bucket add extras` then `scoop install glab-tui`), replacing the deprecated `rcieri/scoop-glab-tui` bucket ([ScoopInstaller/Main#8929](https://github.com/ScoopInstaller/Main/pull/8929) was closed because it did not meet Main bucket criteria). |
| **Nix / nixpkgs** | `NixOS/nixpkgs` | Packaged at `pkgs/by-name/gl/glab-tui/package.nix` (`nix --extra-experimental-features 'nix-command flakes' profile install nixpkgs#glab-tui`). **Warning:** running `nix profile install` on a default profile managed by `nix-env` makes it incompatible with later `nix-env` commands; the documented recovery is deleting the profile, which removes every package installed there. `nix-env` users can instead run `nix-env -f '<nixpkgs>' -iA glab-tui`. |
| **Chocolatey** | `community.chocolatey.org/packages/glab-tui` (`.nuspec` maintained locally, not in Git) | Packaged on Chocolatey (`choco install glab-tui`) from a `.nuspec` and `tools/chocolateyinstall.ps1` that pin the release's `glab-tui-windows-amd64.zip` URL and SHA-256. No bot or release script updates it: each release must be manually repacked (`choco pack`) and published with `choco push` by the maintainer. |
