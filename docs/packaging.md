# Packaging & Distribution

This document tracks in-repo packaging metadata and reference templates for upstream package repositories (see [issue #871](https://github.com/rcieri/glab-tui/issues/871)).

## In-Repo Packaging Metadata

- **`cargo-binstall`** (`[package.metadata.binstall]` in [`Cargo.toml`](../Cargo.toml)): maps the 7 Rust target triples built by [`.github/workflows/release.yml`](../.github/workflows/release.yml) to their GitHub Release archive names (`glab-tui-linux-{amd64,arm64}-ubuntu-22.04.tar.gz`, `glab-tui-linux-{amd64,arm64}-musl.tar.gz`, `glab-tui-macos-{amd64,arm64}.tar.gz`, and `glab-tui-windows-amd64.zip`).
- **`cargo-deb` & `cargo-generate-rpm`** (`[package.metadata.deb]` and `[package.metadata.generate-rpm]` in [`Cargo.toml`](../Cargo.toml)): build `.deb` and `.rpm` packages installing `glab-tui` to `/usr/bin/glab-tui` and `README.md` to `/usr/share/doc/glab-tui/README.md`, with `git` and `glibc >= 2.35` as runtime dependencies and `gh` / `glab` as suggested packages.
- **Self-managed channels** (automated by [`scripts/release.sh`](../scripts/release.sh) and [`.github/workflows/release.yml`](../.github/workflows/release.yml)):
  - crates.io (`glab-tui-crate`)
  - Docker image (`ghcr.io/rcieri/glab-tui`, built from [`Dockerfile`](../Dockerfile))
  - Prebuilt GitHub Release archives, `.deb`/`.rpm` packages, `.sha256` checksums, [`install.sh`](../install.sh), and [`install.ps1`](../install.ps1)

## External Upstream Repositories

The following channels require submissions or PRs to third-party repositories outside `rcieri/glab-tui`:

| Registry | Target Repository | Notes / Prerequisites |
|---|---|---|
| **Homebrew Core** | `Homebrew/homebrew-core` | Packaged in `homebrew-core` (`brew install glab-tui`), replacing the personal `rcieri/homebrew-glab-tui` tap. |
| **Scoop Extras** | `ScoopInstaller/Extras` | Packaged in Scoop's `extras` bucket (`scoop bucket add extras && scoop install glab-tui`), replacing the personal `rcieri/scoop-glab-tui` bucket ([ScoopInstaller/Main#8929](https://github.com/ScoopInstaller/Main/pull/8929) was closed because it did not meet Main bucket criteria). |
| **AUR** | `aur.archlinux.org` (`glab-tui` / `glab-tui-bin`) | Submit a `PKGBUILD` (source build via `cargo build --release --locked` or binary install from `glab-tui-linux-amd64-ubuntu-22.04.tar.gz` / `musl.tar.gz`). |
| **Nix / nixpkgs** | `NixOS/nixpkgs` | Packaged at `pkgs/by-name/gl/glab-tui/package.nix`; `0.10.0` bump in [NixOS/nixpkgs#598174](https://github.com/NixOS/nixpkgs/pull/598174). |
| **WinGet** | `microsoft/winget-pkgs` | Submitted in [microsoft/winget-pkgs#498223](https://github.com/microsoft/winget-pkgs/pull/498223). |
| **Alpine Linux** | `alpinelinux/aports` | Submit an `APKBUILD` building from source with `cargo` (or packaging musl targets). |
| **Chocolatey** | `community.chocolatey.org` | Submit a `.nuspec` + `chocolateyinstall.ps1` downloading `glab-tui-windows-amd64.zip` and its `.sha256`. |
| **MacPorts** | `macports/macports-ports` | Submitted in [macports/macports-ports#37512](https://github.com/macports/macports-ports/pull/37512) using `PortGroup cargo 1.0`. |
| **aqua / mise** | `aquaproj/aqua-registry` | Submitted in [aquaproj/aqua-registry#65714](https://github.com/aquaproj/aqua-registry/pull/65714); `mise` also supports `cargo:glab-tui-crate` via `[package.metadata.binstall]`. |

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
sha256sums_x86_64=('<sha256 of glab-tui-linux-amd64-ubuntu-22.04.tar.gz>')
sha256sums_aarch64=('<sha256 of glab-tui-linux-arm64-ubuntu-22.04.tar.gz>')
# Populate from the release's .sha256 assets or by running `updpkgsums`.

package() {
  install -Dm755 "${srcdir}/glab-tui" "${pkgdir}/usr/bin/glab-tui"
}
```

### Reference: Alpine Linux `APKBUILD`

```sh
pkgname=glab-tui
pkgver=0.9.5
pkgrel=0
pkgdesc="Terminal user interface for GitLab and GitHub"
url="https://github.com/rcieri/glab-tui"
arch="all"
license="MIT"
depends="git"
makedepends="cargo cargo-auditable"
source="$pkgname-$pkgver.tar.gz::https://github.com/rcieri/glab-tui/archive/refs/tags/v$pkgver.tar.gz"

prepare() {
	default_prepare
	cargo fetch --target="$CTARGET" --locked
}

build() {
	cargo auditable build --release --frozen
}

check() {
	cargo test --lib --frozen
}

package() {
	install -Dm755 target/release/glab-tui "$pkgdir"/usr/bin/glab-tui
}
```

### Reference: Chocolatey (`glab-tui.nuspec` + `tools/chocolateyinstall.ps1`)

```xml
<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://schemas.microsoft.com/packaging/2015/06/nuspec.xsd">
  <metadata>
    <id>glab-tui</id>
    <version>0.9.5</version>
    <title>glab-tui</title>
    <authors>rcieri</authors>
    <projectUrl>https://github.com/rcieri/glab-tui</projectUrl>
    <licenseUrl>https://github.com/rcieri/glab-tui/blob/main/LICENSE.md</licenseUrl>
    <tags>git gitlab github tui cli</tags>
    <summary>A terminal user interface for GitLab and GitHub</summary>
    <description>A terminal user interface for managing GitLab and GitHub repositories.</description>
  </metadata>
  <files>
    <file src="tools\**" target="tools" />
  </files>
</package>
```

```powershell
$ErrorActionPreference = 'Stop'
$toolsDir = "$(Split-Path -Parent $MyInvocation.MyCommand.Definition)"
Install-ChocolateyZipPackage `
  -PackageName 'glab-tui' `
  -Url64bit 'https://github.com/rcieri/glab-tui/releases/download/v0.9.5/glab-tui-windows-amd64.zip' `
  -Checksum64 '44bb07f7de485266e5b4a71d58547951a59ac54c429c6810bb7a2dfa65c150e7' `
  -ChecksumType64 'sha256' `
  -UnzipLocation $toolsDir
```
