#!/usr/bin/env bash
set -euo pipefail

ROOT="$(git rev-parse --show-toplevel)"
CONFIG="$ROOT/.glab-tui/config.toml"

cd "$ROOT"

generate() {
    local tape="$1" theme="$2" extra="${3:-}"
    echo "=== Generating $(basename "$tape" .tape) (theme: $theme) ==="
    printf 'theme_preset = "%s"\n%s' "$theme" "$extra" > "$CONFIG"
    rm -f "${tape%.tape}.gif"
    vhs "$tape" 2>&1 | tail -1
    echo ""
}

mkdir -p "$ROOT/.glab-tui"

generate "$ROOT/assets/demo-overview.tape"  "default"
generate "$ROOT/assets/demo-dashboard.tape" "default" $'prefetch_tabs = false\n\n[dashboard]\nenabled = true\n'
generate "$ROOT/assets/demo-search.tape"    "rose-pine-dawn"
generate "$ROOT/assets/demo-selection.tape" "gruvbox"
generate "$ROOT/assets/demo-preview.tape"   "nord"
generate "$ROOT/assets/demo-diff.tape"      "catppuccin-mocha"

echo "=== All demos generated ==="
ls -lh "$ROOT/assets/"*.gif
