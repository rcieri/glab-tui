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

generate "$ROOT/assets/demo-overview.tape"  "default" $'prefetch_tabs = false\n\n[layout]\nnav_position = "left"\npreview = "right"\nterminal_pane_visible = true\n'
generate "$ROOT/assets/demo-dashboard.tape" "default" $'prefetch_tabs = false\n\n[dashboard]\nenabled = true\n\n[layout]\nnav_position = "top"\nterminal_pane_visible = false\ntabs = ["dashboard", "issues", "mrs", "pipelines", "jobs", "runners", "releases", "todos", "milestones", "branches", "environments"]\n'
generate "$ROOT/assets/demo-search.tape"    "rose-pine-dawn" $'prefetch_tabs = false\n\n[layout]\nnav_position = "top"\npreview = "bottom"\nterminal_pane_visible = false\n'
generate "$ROOT/assets/demo-selection.tape" "gruvbox" $'prefetch_tabs = false\n\n[layout]\nnav_position = "left"\npreview = "off"\nterminal_pane_visible = true\n'
generate "$ROOT/assets/demo-preview.tape"   "nord" $'prefetch_tabs = false\n\n[layout]\nnav_position = "left"\npreview = "bottom"\nterminal_pane_visible = false\ntabs = ["issues", "mrs", "pipelines", "jobs", "runners", "releases", "todos", "milestones", "branches", "environments"]\n'
generate "$ROOT/assets/demo-diff.tape"      "catppuccin-mocha" $'prefetch_tabs = false\n\n[layout]\nnav_position = "top"\npreview = "right"\nterminal_pane_visible = false\n'

echo "=== All demos generated ==="
ls -lh "$ROOT/assets/"*.gif
