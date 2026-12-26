#!/usr/bin/env bash
# Regenerates docs/cli-reference.md from the --help of the glab and gh
# versions pinned below. The e2e harness checks every call the CLI mocks
# record against that file (tests/e2e/cli_contract.rs), so bump the pins and
# rerun this after upgrading either CLI. With --check it writes nothing and
# fails when docs/cli-reference.md differs from what it would write.
# Each glab command without subcommands is also run once with its output
# piped (probe_terminal), and its section says whether it needs a terminal.
# The backticks in the printf formats are Markdown, not command substitution.
# shellcheck disable=SC2016
set -euo pipefail

GLAB_VERSION=1.122.0
GH_VERSION=2.102.0
PROBE_TIMEOUT_SECONDS=10

cd "$(dirname "$0")/.."
out=docs/cli-reference.md
check=false
case ${1:-} in
    "") ;;
    --check) check=true ;;
    *) echo "usage: $0 [--check]" >&2; exit 2 ;;
esac

export NO_COLOR=1 CLICOLOR=0 GH_NO_UPDATE_NOTIFIER=1 GH_PROMPT_DISABLED=1 \
    GLAB_CHECK_UPDATE=false GLAB_SEND_TELEMETRY=false

require_version() {
    local cli=$1 pinned=$2 installed
    installed=$("$cli" --version 2>&1 | head -1)
    # A whole word, so 1.122.0-rc1 does not pass for 1.122.0.
    if [[ " $installed " != *" $pinned "* ]]; then
        echo "$cli $pinned is pinned, but the installed one says: $installed" >&2
        exit 1
    fi
}

# Reads one command's help on stdin and prints tab-separated records:
#   U <usage>              the first usage line
#   A <alias>              another spelling of this command (gh ALIASES)
#   C <name> <summary>     a subcommand
#   F <spelling> <summary> a flag from FLAGS or INHERITED FLAGS
#   X <flag>               a flag no FLAGS section lists but an example passes
#                          to exactly this command, not to a subcommand of it
#                          (glab's -R on runner update). Quoted words, such as
#                          the body of an alias, are not read.
# gh's EXTENSION and ALIAS COMMANDS are left out: they are local setup.
parse_help() {
    awk -v path="$1" '
    function emit_flag() {
        if (spec != "") printf "F\t%s\t%s\n", spec, summary
        spec = ""
    }
    {
        sub(/[ \t]+$/, "")
        line = $0
        sub(/^[ \t]+/, "", line)
        if (line ~ /^[A-Z][A-Z ]*[A-Z]$/) { emit_flag(); section = line; next }
        if (line == "") next
        if (section == "USAGE") {
            if (!usage_seen) { printf "U\t%s\n", line; usage_seen = 1 }
            next
        }
        if (section == "ALIASES") {
            # gh puts several aliases on one line: "gh codespace ls, gh cs ls".
            n = split(line, entries, /, */)
            for (i = 1; i <= n; i++) if (entries[i] != "") printf "A\t%s\n", entries[i]
            next
        }
        if (section == "EXAMPLES") {
            if (index(line, path " ") == 1) examples[++example_count] = substr(line, length(path) + 2)
            next
        }
        if (section ~ /COMMANDS$/ && section != "EXTENSION COMMANDS" && section != "ALIAS COMMANDS") {
            n = split(line, parts, /  +/)
            name = parts[1]
            sub(/[ \t].*/, "", name)
            sub(/:$/, "", name)
            # gh writes "name: summary", padded to align but with one space
            # after the longest name. glab puts the usage between the name
            # and the summary, each column two or more spaces apart.
            if (line ~ /^[a-z0-9-]+:/) { text = line; sub(/^[^:]+:[ \t]*/, "", text) }
            else text = n > 1 ? parts[n] : ""
            if (name ~ /^[a-z0-9][a-z0-9-]*$/) {
                printf "C\t%s\t%s\n", name, text
                child[name] = 1
            }
            next
        }
        if (section ~ /FLAGS$/) {
            if (line ~ /^-/) {
                emit_flag()
                spec = line
                summary = ""
                if (match(line, /  +/)) {
                    spec = substr(line, 1, RSTART - 1)
                    summary = substr(line, RSTART + RLENGTH)
                }
                split(spec, words, /[ ,]+/)
                for (i in words) if (words[i] ~ /^-/) listed_flag[words[i]] = 1
            } else if (spec != "") {
                summary = summary " " line
            }
        }
    }
    END {
        emit_flag()
        for (e = 1; e <= example_count; e++) {
            n = split(examples[e], words, /[ \t]+/)
            if (words[1] in child) continue
            for (i = 1; i <= n; i++) {
                w = words[i]
                # Quoted text and what follows "--" belong to another program.
                if (w == "--" || w ~ /^["\047]/) break
                sub(/=.*/, "", w)
                if (w ~ /^(-[A-Za-z]|--[A-Za-z][A-Za-z0-9-]*)$/) example_flag[w] = 1
            }
        }
        for (f in example_flag) if (!(f in listed_flag)) printf "X\t%s\n", f
    }'
}

# Starts a TCP listener on a free loopback port that writes one line to
# $probe_dir/connections for each connection and closes it at once. The line
# is written before the close, so a probed command that exits has had its
# connection logged.
start_listener() {
    python3 -I -c '
import socket, sys
s = socket.socket()
s.bind(("127.0.0.1", 0))
s.listen(64)
print(s.getsockname()[1], flush=True)
while True:
    c, _ = s.accept()
    with open(sys.argv[1], "a") as log:
        log.write("connected\n")
    c.close()
' "$probe_dir/connections" >"$probe_dir/port" &
    listener=$!
    local _
    for _ in $(seq 50); do
        [[ -s $probe_dir/port ]] && break
        sleep 0.1
    done
    port=$(cat "$probe_dir/port")
    [[ -n $port ]] || { echo "the probe listener did not start" >&2; exit 1; }
    mkdir -p "$probe_dir/home" "$probe_dir/config" "$probe_dir/repo"
    git -C "$probe_dir/repo" init -q
    git -C "$probe_dir/repo" remote add origin "https://127.0.0.1:$port/group/project.git"
}

# Prints the probe's mark for command $1 with usage line $2. An "unknown"
# command taking an optional <argument> is retried with one: without it,
# glab looks for the issue or MR of the current branch and gives up before
# connecting.
probe_terminal() {
    local required optional mark
    local -a words
    read -ra words <<<"$1"
    # [...] is optional, also nested: drop it, then count what is left.
    required=$(sed -e ':a' -e 's/\[[^][]*\]//g' -e 'ta' <<<"$2" | { grep -o '<[^>]*>' || true; } | wc -l)
    optional=$(( $( { grep -o '<[^>]*>' <<<"$2" || true; } | wc -l) - required ))
    mark=$(run_probe "$required" "${words[@]}")
    if [[ $mark == unknown ]] && ((optional > 0)); then
        mark=$(run_probe $((required + 1)) "${words[@]}")
    fi
    echo "$mark"
}

# Runs the command given after $1 with $1 arguments of 1 and prints its mark:
# "needs a terminal" when it prints the TTY error glab prints, "runs without
# one" when it connects to the listener, "unknown" when it does neither within
# the timeout. It runs inside a git repository, because outside one glab stops
# before its TTY check, with no access to the user's glab config (env -i), and
# with every host and proxy pointed at the listener, so nothing leaves the
# machine.
run_probe() {
    local count=$1 output
    shift
    local -a args=()
    while ((${#args[@]} < count)); do args+=(1); done
    : >"$probe_dir/connections"
    local proxy="http://127.0.0.1:$port"
    output=$(cd "$probe_dir/repo" && env -i PATH="$PATH" HOME="$probe_dir/home" \
        XDG_CONFIG_HOME="$probe_dir/home/.config" XDG_CACHE_HOME="$probe_dir/home/.cache" \
        GLAB_CONFIG_DIR="$probe_dir/config" GITLAB_TOKEN=probe GITLAB_HOST="127.0.0.1:$port" \
        HTTPS_PROXY="$proxy" HTTP_PROXY="$proxy" ALL_PROXY="$proxy" \
        https_proxy="$proxy" http_proxy="$proxy" all_proxy="$proxy" \
        NO_COLOR=1 GLAB_CHECK_UPDATE=false GLAB_SEND_TELEMETRY=false \
        timeout "$PROBE_TIMEOUT_SECONDS" "$@" ${args[@]+"${args[@]}"} </dev/null 2>&1) || true
    if [[ $output == *"requires an interactive terminal"* ]]; then
        echo "needs a terminal"
    elif [[ -s $probe_dir/connections ]]; then
        echo "runs without one"
    else
        echo "unknown"
    fi
}

escape_cell() {
    printf '%s' "${1//|/\\|}"
}

# Writes the section of one command, then of each of its subcommands.
document() {
    local path=$1 depth=$2 tag first rest usage="" help hashes records
    local -a aliases=() children=() child_lines=() flag_lines=() example_flags=()
    local -a words
    read -ra words <<<"$path"
    hashes=$(printf '#%.0s' $(seq 1 $((depth < 5 ? depth + 1 : 6))))
    printf '%s `%s`\n\n' "$hashes" "$path"
    # Run from an empty directory: some help (glab dependency-firewall)
    # depends on the git remote of the current directory.
    if ! help=$(cd "$empty_dir" && "${words[@]}" --help 2>&1); then
        local reason
        # The first line of the error, up to its first ": ": the rest names
        # local paths ("… up to mount point /").
        reason=$(awk 'NF && $0 !~ /^ *ERROR *$/ { sub(/^ +/, ""); sub(/: .*/, ""); sub(/ +$/, ""); print; exit }' <<<"$help")
        printf '**Help unavailable:** `%s`\n\n' "$reason"
        return
    fi
    # Assigned first, so a failing parse_help stops the script.
    records=$(parse_help "$path" <<<"$help")
    while IFS=$'\t' read -r tag first rest; do
        case $tag in
            U) usage=$first ;;
            A) aliases+=("$first") ;;
            C)
                children+=("$first")
                child_lines+=("- \`$first\` — $rest")
                ;;
            F) flag_lines+=("| \`$first\` | $(escape_cell "$rest") |") ;;
            X) example_flags+=("$first") ;;
        esac
    done <<<"$records"
    if ((${#example_flags[@]})); then
        local flag
        while read -r flag; do
            flag_lines+=("| \`$flag\` | Not listed under FLAGS; the help's examples pass it. |")
        done < <(printf '%s\n' "${example_flags[@]}" | LC_ALL=C sort)
    fi

    # A word a COMMANDS section wraps onto its own line would be read as a
    # subcommand, and cobra answers its --help with the parent's help.
    if [[ -n $usage && $usage != "$path" && $usage != "$path "* ]]; then
        echo "\`$path --help\` shows the usage of another command: $usage" >&2
        exit 1
    fi
    [[ -n $usage ]] && printf '**Usage:** `%s`\n\n' "$usage"
    if [[ ${words[0]} == glab ]] && ((${#children[@]} == 0)); then
        printf '**Terminal:** %s\n\n' "$(probe_terminal "$path" "$usage")"
    fi
    if ((${#aliases[@]})); then
        local joined
        joined=$(printf '`%s`, ' "${aliases[@]}")
        printf '**Aliases:** %s\n\n' "${joined%, }"
    fi
    if ((${#child_lines[@]})); then
        printf '**Subcommands:**\n'
        printf '%s\n' "${child_lines[@]}"
        printf '\n'
    fi
    if ((${#flag_lines[@]})); then
        printf '**Flags / Options:**\n\n| Flag | Description |\n|---|---|\n'
        printf '%s\n' "${flag_lines[@]}"
        printf '\n'
    fi
    # Guarded: bash 3.2 (macOS) treats an empty array as unset under set -u.
    ((${#children[@]})) || return 0
    local child
    for child in "${children[@]}"; do
        document "$path $child" $((depth + 1))
    done
}

require_version glab "$GLAB_VERSION"
require_version gh "$GH_VERSION"
# Without timeout every probe would read "unknown" instead of failing.
command -v timeout >/dev/null || { echo "the terminal probe needs timeout (GNU coreutils)" >&2; exit 1; }

tmp=$(mktemp)
empty_dir=$(mktemp -d)
probe_dir=$(mktemp -d)
config_home=$(mktemp -d)
listener=""
trap '[[ -n $listener ]] && { kill "$listener" 2>/dev/null || true; }; rm -rf "$tmp" "$tmp.out" "$empty_dir" "$probe_dir" "$config_home"' EXIT
start_listener
# The help depends on local state: glab may show a whatsnew banner after
# --help, and gh asks for a login before the help of some commands. Empty
# config and data directories, the banner turned off and a token that is
# never sent make it the same on every machine.
export GLAB_CONFIG_DIR="$config_home/glab" GH_CONFIG_DIR="$config_home/gh" GH_TOKEN=help-only \
    XDG_CONFIG_HOME="$config_home/config" XDG_DATA_HOME="$config_home/data" \
    XDG_STATE_HOME="$config_home/state" XDG_CACHE_HOME="$config_home/cache"
glab config set show_whats_new false --global >/dev/null
{
    printf '# `glab` / `gh` CLI Command & Flag Reference\n\n'
    printf 'Every `glab` and `gh` subcommand and option of `glab v%s` / `gh v%s`, generated by `scripts/gen-cli-reference.sh` from their `--help`. The e2e tests check every call the CLI mocks record against this file. Which of these glab-tui actually calls, and why, is documented in [cli-mapping.md](cli-mapping.md). **Terminal:** says what a `glab` command without subcommands does when run with its output piped, inside a git repository whose `origin` points at a local listener: it `needs a terminal` when it refuses with the TTY error glab prints, `runs without one` when it connects, and is `unknown` when it does neither in %s seconds.\n\n' \
        "$GLAB_VERSION" "$GH_VERSION" "$PROBE_TIMEOUT_SECONDS"
    printf '## GitLab CLI (`glab`) Reference\n\n'
    document glab 1
    printf '## GitHub CLI (`gh`) Reference\n\n'
    document gh 1
} >"$tmp"
# One trailing newline, as the file had before.
sed -e :a -e '/^\n*$/{$d;N;ba' -e '}' "$tmp" >"$tmp.out"
if $check; then
    if ! diff -u "$out" "$tmp.out"; then
        echo "$out is not what glab $GLAB_VERSION and gh $GH_VERSION generate: run $0" >&2
        exit 1
    fi
    echo "$out matches glab $GLAB_VERSION and gh $GH_VERSION"
    exit 0
fi
mv "$tmp.out" "$out"
echo "$out: glab $GLAB_VERSION, gh $GH_VERSION, $(grep -cE '^#{2,6} `' "$out") commands"
