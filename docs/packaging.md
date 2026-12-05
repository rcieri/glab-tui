# Packaging & Distribution

This document tracks in-repo packaging metadata and reference templates for upstream package repositories (see [issue #871](https://github.com/rcieri/glab-tui/issues/871)).

## In-Repo Packaging Metadata

- **`cargo-binstall`** (`[package.metadata.binstall]` in [`Cargo.toml`](../Cargo.toml)): maps the 7 Rust target triples built by [`.github/workflows/release.yml`](../.github/workflows/release.yml) to their GitHub Release archive names (`glab-tui-linux-{amd64,arm64}-ubuntu-22.04.tar.gz`, `glab-tui-linux-{amd64,arm64}-musl.tar.gz`, `glab-tui-macos-{amd64,arm64}.tar.gz`, and `glab-tui-windows-amd64.zip`).
- **`cargo-deb`** (`[package.metadata.deb]` in [`Cargo.toml`](../Cargo.toml)): builds a `.deb` package with `cargo deb` installing `glab-tui` to `/usr/bin/glab-tui` and `README.md` to `/usr/share/doc/glab-tui/README.md`, with `git` as a runtime dependency.
- **Self-managed channels** (automated by [`scripts/release.sh`](../scripts/release.sh)):
  - crates.io (`glab-tui-crate`)
  - Custom Homebrew tap (`rcieri/homebrew-glab-tui`)
  - Custom Scoop bucket (`rcieri/scoop-glab-tui`)
  - Docker image (`ghcr.io/rcieri/glab-tui`, built from [`Dockerfile`](../Dockerfile))
  - Prebuilt GitHub Release archives, `.sha256` checksums, [`install.sh`](../install.sh), and [`install.ps1`](../install.ps1)

## External Upstream Repositories

The following channels require submissions or PRs to third-party repositories outside `rcieri/glab-tui`:

| Registry | Target Repository | Notes / Prerequisites |
|---|---|---|
| **Homebrew Core** | `Homebrew/homebrew-core` | Requires meeting Homebrew's popularity/notability thresholds; builds from source tarball via `std_cargo_args` rather than prebuilt binaries. |
| **Scoop Main** | `ScoopInstaller/Main` | Requires meeting Scoop Main's repository criteria; can reuse the `glab-tui-windows-amd64.zip` manifest pattern from `rcieri/scoop-glab-tui`. |
| **AUR** | `aur.archlinux.org` (`glab-tui` / `glab-tui-bin`) | Submit a `PKGBUILD` (source build via `cargo build --release --locked` or binary install from `glab-tui-linux-amd64-ubuntu-22.04.tar.gz` / `musl.tar.gz`). |
| **Nix / nixpkgs** | `NixOS/nixpkgs` | **Already packaged** at `pkgs/by-name/gl/glab-tui/package.nix` (`nix-update-script` enabled). |
| **WinGet** | `microsoft/winget-pkgs` | Submit YAML manifests (`version`, `installer`, `defaultLocale`) pointing to `glab-tui-windows-amd64.zip` (`Portable` / `zip` installer type with `glab-tui.exe`). |
| **Alpine Linux** | `alpinelinux/aports` | Submit an `APKBUILD` building from source with `cargo` (or packaging musl targets). |
| **Chocolatey** | `community.chocolatey.org` | Submit a `.nuspec` + `chocolateyinstall.ps1` downloading `glab-tui-windows-amd64.zip` and its `.sha256`. |
| **MacPorts** | `macports/macports-ports` | Submit a `Portfile` using the `cargo` PortGroup. |
| **aqua / mise** | `aquaproj/aqua-registry` | Register the GitHub Release asset pattern (`glab-tui-{{.OS}}-{{.Arch}}...`); `mise` can also install via `cargo:glab-tui-crate` once `[package.metadata.binstall]` is published to crates.io. |

### Reference: AUR `glab-tui-bin` `PKGBUILD`

```bash
pkgname=glab-tui-bin
pkgver=0.9.5
pkgrel=1
pkgdesc="A terminal user interface for GitLab and GitHub"
arch=('x86_64' 'aarch64')
url="https://github.com/rcieri/glab-tui"
license=('MIT')
depends=('git')
optdepends=('gh: GitHub CLI backend' 'glab: GitLab CLI backend')
provides=('glab-tui')
conflicts=('glab-tui')
source_x86_64=("${pkgname}-${pkgver}-x86_64.tar.gz::https://github.com/rcieri/glab-tui/releases/download/v${pkgver}/glab-tui-linux-amd64-ubuntu-22.04.tar.gz")
source_aarch64=("${pkgname}-${pkgver}-aarch64.tar.gz::https://github.com/rcieri/glab-tui/releases/download/v${pkgver}/glab-tui-linux-arm64-ubuntu-22.04.tar.gz")
sha256sums_x86_64=('SKIP')
sha256sums_aarch64=('SKIP')

package() {
  install -Dm755 "${srcdir}/glab-tui" "${pkgdir}/usr/bin/glab-tui"
}
```
