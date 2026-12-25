#!/usr/bin/env bash
# End-to-end verification for the Lumiere Herdr plugin using a mock `herdr` CLI.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

fail() {
  printf 'FAIL: %s\n' "$1" >&2
  exit 1
}

assert_contains() {
  local haystack="$1" needle="$2" label="$3"
  if [[ "$haystack" != *"$needle"* ]]; then
    fail "${label}: expected to find '${needle}' in:"$'\n'"${haystack}"
  fi
}

assert_not_contains() {
  local haystack="$1" needle="$2" label="$3"
  if [[ "$haystack" == *"$needle"* ]]; then
    fail "${label}: did not expect '${needle}' in:"$'\n'"${haystack}"
  fi
}

latest_pane_id() {
  tail -n 1 "$LIVE_PANES"
}

# 1. Syntax check all plugin shell scripts.
for script in "$ROOT"/herdr-plugin/*.sh; do
  bash -n "$script" || fail "syntax check failed for $script"
done

# 2. Validate herdr-plugin.toml schema and command paths.
python3 - "$ROOT" <<'PY'
import pathlib, re, sys, tomllib

root = pathlib.Path(sys.argv[1])
manifest = tomllib.loads((root / "herdr-plugin.toml").read_text())

for field in ("id", "name", "version", "min_herdr_version", "platforms"):
    assert manifest.get(field), f"missing required manifest field: {field}"

assert re.fullmatch(r"[A-Za-z0-9._:-]+", manifest["id"]), f"invalid id: {manifest['id']}"
assert set(manifest["platforms"]).issubset({"linux", "macos", "windows"})

for section in ("build", "actions"):
    entries = manifest.get(section, [])
    assert entries, f"expected at least one [[{section}]] entry"
    for entry in entries:
        cmd = entry["command"]
        assert isinstance(cmd, list) and len(cmd) >= 2, f"invalid command in {section}: {cmd}"
        script_path = root / cmd[1]
        assert script_path.is_file(), f"missing script referenced in {section}: {cmd[1]}"

panes = manifest.get("panes", [])
assert panes, "expected at least one [[panes]] entry"
for pane in panes:
    cmd = pane["command"]
    assert isinstance(cmd, list) and cmd, f"invalid command in panes: {cmd}"
    assert "$HERDR_PLUGIN_ROOT/herdr-plugin/run.sh" in " ".join(cmd), (
        f"pane command must resolve run.sh via $HERDR_PLUGIN_ROOT: {cmd}"
    )

action_ids = [a["id"] for a in manifest["actions"]]
assert action_ids == ["toggle", "open-overlay", "open-split", "review-pr", "close"], action_ids
for aid in action_ids:
    assert "." not in aid, f"action id must not contain dots: {aid}"
PY

# 3. Create mock `herdr` and mock `lumiere` binaries.
MOCK_DIR="$TMP/mock"
mkdir -p "$MOCK_DIR"
LOG_FILE="$TMP/herdr.log"
LIVE_PANES="$TMP/live_panes"
AGENT_PANES="$TMP/agent_panes"
COUNTER_FILE="$TMP/counter"
printf 'w1:p1\n' > "$LIVE_PANES"
printf 'w1:p1\n' > "$AGENT_PANES"
printf '10\n' > "$COUNTER_FILE"

cat > "$MOCK_DIR/herdr" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail

printf '%s\n' "$*" >> "$MOCK_HERDR_LOG"

case "${1:-}" in
  pane)
    case "${2:-}" in
      get)
        pane_id="${3:-}"
        if ! grep -qxF "$pane_id" "$MOCK_LIVE_PANES"; then
          exit 1
        fi
        printf '{"result":{"pane":{"pane_id":"%s","workspace_id":"w1","cwd":"/tmp/workspace","foreground_cwd":"/tmp/workspace/repo"}}}\n' "$pane_id"
        ;;
      current)
        cur="$(head -n 1 "$MOCK_LIVE_PANES" || true)"
        [[ -n "$cur" ]] || exit 1
        printf '{"result":{"pane":{"pane_id":"%s","workspace_id":"w1","cwd":"/tmp/workspace","foreground_cwd":"/tmp/workspace/repo"}}}\n' "$cur"
        ;;
      *) exit 1 ;;
    esac
    ;;
  agent)
    case "${2:-}" in
      get)
        pane_id="${3:-}"
        grep -qxF "$pane_id" "$MOCK_AGENT_PANES" || exit 1
        printf '{"result":{"agent":{"pane_id":"%s","agent":"claude"}}}\n' "$pane_id"
        ;;
      *) exit 1 ;;
    esac
    ;;
  plugin)
    if [[ "${2:-}" == "pane" ]]; then
      case "${3:-}" in
        open)
          placement=""
          shift 3
          while [[ $# -gt 0 ]]; do
            if [[ "$1" == "--placement" ]]; then
              placement="${2:-}"
              shift 2
            else
              shift
            fi
          done
          if [[ "$placement" == "popup" ]]; then
            printf '{"result":{"ok":true}}\n'
            exit 0
          fi
          n="$(cat "$MOCK_COUNTER_FILE")"
          n=$((n + 1))
          printf '%d\n' "$n" > "$MOCK_COUNTER_FILE"
          new_id="w1:p${n}"
          printf '%s\n' "$new_id" >> "$MOCK_LIVE_PANES"
          printf '{"result":{"pane_id":"%s"}}\n' "$new_id"
          ;;
        close)
          if [[ "${MOCK_FAIL_CLOSE:-0}" == "1" ]]; then
            exit 1
          fi
          pane_id="${4:-}"
          grep -vxF "$pane_id" "$MOCK_LIVE_PANES" > "${MOCK_LIVE_PANES}.tmp" || true
          mv "${MOCK_LIVE_PANES}.tmp" "$MOCK_LIVE_PANES"
          printf '{"result":{"ok":true}}\n'
          ;;
        focus)
          pane_id="${4:-}"
          grep -qxF "$pane_id" "$MOCK_LIVE_PANES" || exit 1
          printf '{"result":{"ok":true}}\n'
          ;;
        *) exit 1 ;;
      esac
    else
      exit 1
    fi
    ;;
  *) exit 1 ;;
esac
EOF
chmod +x "$MOCK_DIR/herdr"

LUMIERE_LOG="$TMP/lumiere.log"
cat > "$MOCK_DIR/lumiere" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
printf 'ARGS:' >> "$MOCK_LUMIERE_LOG"
for arg in "$@"; do
  printf ' [%s]' "$arg" >> "$MOCK_LUMIERE_LOG"
done
printf '\n' >> "$MOCK_LUMIERE_LOG"
exit "${MOCK_LUMIERE_EXIT:-0}"
EOF
chmod +x "$MOCK_DIR/lumiere"

STATE_DIR="$TMP/state"
CONFIG_DIR="$TMP/config"
mkdir -p "$STATE_DIR" "$CONFIG_DIR"

run_action() {
  local action="$1"
  shift
  env \
    MOCK_HERDR_LOG="$LOG_FILE" \
    MOCK_LIVE_PANES="$LIVE_PANES" \
    MOCK_AGENT_PANES="$AGENT_PANES" \
    MOCK_COUNTER_FILE="$COUNTER_FILE" \
    HERDR_BIN_PATH="$MOCK_DIR/herdr" \
    HERDR_PLUGIN_ID="aduverger.lumiere" \
    HERDR_PLUGIN_ROOT="$ROOT" \
    HERDR_PLUGIN_STATE_DIR="$STATE_DIR" \
    HERDR_PLUGIN_CONFIG_DIR="$CONFIG_DIR" \
    HERDR_WORKSPACE_ID="w1" \
    HERDR_PANE_ID="w1:p1" \
    EDITOR="nvim" \
    "$@" \
    bash "$ROOT/herdr-plugin/action.sh" "$action"
}

# Test A: toggle opens an overlay attached to the active agent pane with foreground_cwd.
: > "$LOG_FILE"
run_action toggle
opened_id="$(latest_pane_id)"
log="$(cat "$LOG_FILE")"
assert_contains "$log" "plugin pane open --plugin aduverger.lumiere --entrypoint diff --placement overlay --focus --cwd /tmp/workspace/repo" "toggle open"
assert_contains "$log" "LUMIERE_HERDR_MODE=diff" "toggle mode"
assert_contains "$log" "LUMIERE_HERDR_ARGS=-w" "toggle default args"
assert_contains "$log" "LUMIERE_HERDR_AGENT_TARGET=w1:p1" "toggle agent target"
assert_contains "$log" "EDITOR=nvim" "toggle editor forwarding"

# Test B: second toggle closes the tracked pane (even if invoked while focused on the Lumiere pane).
: > "$LOG_FILE"
run_action toggle HERDR_PANE_ID="$opened_id"
log="$(cat "$LOG_FILE")"
assert_contains "$log" "plugin pane close ${opened_id}" "toggle close"

# Test C: toggle recovers cleanly when the tracked pane was closed externally (e.g. user pressed q).
run_action toggle
opened_id="$(latest_pane_id)"
grep -vxF "$opened_id" "$LIVE_PANES" > "${LIVE_PANES}.tmp" && mv "${LIVE_PANES}.tmp" "$LIVE_PANES"
: > "$LOG_FILE"
run_action toggle
overlay_id="$(latest_pane_id)"
log="$(cat "$LOG_FILE")"
assert_contains "$log" "plugin pane open --plugin aduverger.lumiere --entrypoint diff --placement overlay" "stale pane reopen"

# Test D: open-split replaces an existing overlay and targets the restored pane when invoked from inside the overlay.
: > "$LOG_FILE"
run_action open-split HERDR_PANE_ID="$overlay_id"
split_id="$(latest_pane_id)"
log="$(cat "$LOG_FILE")"
assert_contains "$log" "plugin pane close ${overlay_id}" "open-split closes previous overlay"
assert_contains "$log" "--placement split --focus --direction right --target-pane w1:p1" "open-split targets restored pane"

# Test E: open-split again focuses the existing split rather than spawning a duplicate.
: > "$LOG_FILE"
run_action open-split
log="$(cat "$LOG_FILE")"
assert_contains "$log" "plugin pane focus ${split_id}" "open-split focuses existing split"
assert_not_contains "$log" "plugin pane open" "open-split avoids duplicate pane"

# Test F: shell pane (non-agent) omits LUMIERE_HERDR_AGENT_TARGET.
run_action close
printf 'w1:p2\n' >> "$LIVE_PANES"
: > "$LOG_FILE"
run_action toggle HERDR_PANE_ID="w1:p2"
shell_diff_id="$(latest_pane_id)"
log="$(cat "$LOG_FILE")"
assert_not_contains "$log" "LUMIERE_HERDR_AGENT_TARGET=" "non-agent pane omits agent target"

# Test G: review-pr replaces active pane and launches in PR mode.
: > "$LOG_FILE"
run_action review-pr
log="$(cat "$LOG_FILE")"
assert_contains "$log" "plugin pane close ${shell_diff_id}" "review-pr closes prior pane"
assert_contains "$log" "LUMIERE_HERDR_MODE=pr" "review-pr mode"

# Test H: config.env overrides placement, popup size, and explicit empty LUMIERE_ARGS without tracking popup state.
run_action close
cat > "$CONFIG_DIR/config.env" <<'EOF'
# Custom settings
LUMIERE_PLACEMENT="popup"
LUMIERE_POPUP_WIDTH="85%"
LUMIERE_POPUP_HEIGHT="80%"
LUMIERE_ARGS=""
EOF
: > "$LOG_FILE"
run_action toggle
log="$(cat "$LOG_FILE")"
assert_contains "$log" "--placement popup --focus --width 85% --height 80%" "popup config"
assert_contains "$log" "LUMIERE_HERDR_ARGS=" "empty args forwarded"
: > "$LOG_FILE"
run_action close
assert_not_contains "$(cat "$LOG_FILE")" "plugin pane close" "popup leaves no tracked pane to close"

# Test I: invalid placement fails fast with an error.
printf 'LUMIERE_PLACEMENT=bogus\n' > "$CONFIG_DIR/config.env"
if run_action toggle 2>/dev/null; then
  fail "expected invalid placement to fail"
fi
rm -f "$CONFIG_DIR/config.env"

# Test J: run.sh passes expected flags for diff, PR, explicit empty args, quoted args, and direct config.env reads.
: > "$LUMIERE_LOG"
env MOCK_LUMIERE_LOG="$LUMIERE_LOG" LUMIERE_BIN="$MOCK_DIR/lumiere" \
  LUMIERE_HERDR_MODE="diff" LUMIERE_HERDR_ARGS='-w --theme "catppuccin-mocha"' \
  LUMIERE_HERDR_AGENT_TARGET="w1:p1" \
  bash "$ROOT/herdr-plugin/run.sh"
assert_contains "$(cat "$LUMIERE_LOG")" "ARGS: [diff] [--agent-host] [herdr] [--agent-target] [w1:p1] [-w] [--theme] [catppuccin-mocha]" "run.sh diff args"

: > "$LUMIERE_LOG"
env MOCK_LUMIERE_LOG="$LUMIERE_LOG" LUMIERE_BIN="$MOCK_DIR/lumiere" \
  LUMIERE_HERDR_MODE="pr" LUMIERE_HERDR_ARGS="" LUMIERE_HERDR_AGENT_TARGET="w1:p1" \
  bash "$ROOT/herdr-plugin/run.sh"
assert_contains "$(cat "$LUMIERE_LOG")" "ARGS: [diff] [--agent-host] [herdr] [--agent-target] [w1:p1] [--detect-pr]" "run.sh pr args"

: > "$LUMIERE_LOG"
env MOCK_LUMIERE_LOG="$LUMIERE_LOG" LUMIERE_BIN="$MOCK_DIR/lumiere" \
  LUMIERE_HERDR_MODE="diff" LUMIERE_HERDR_ARGS="" \
  bash "$ROOT/herdr-plugin/run.sh"
assert_contains "$(cat "$LUMIERE_LOG")" "ARGS: [diff] [--agent-host] [herdr]" "run.sh explicit empty args"
assert_not_contains "$(cat "$LUMIERE_LOG")" "[-w]" "run.sh explicit empty args omits -w"

printf 'LUMIERE_ARGS="--view full"\n' > "$CONFIG_DIR/config.env"
: > "$LUMIERE_LOG"
env MOCK_LUMIERE_LOG="$LUMIERE_LOG" LUMIERE_BIN="$MOCK_DIR/lumiere" \
  HERDR_PLUGIN_CONFIG_DIR="$CONFIG_DIR" \
  bash "$ROOT/herdr-plugin/run.sh"
assert_contains "$(cat "$LUMIERE_LOG")" "ARGS: [diff] [--agent-host] [herdr] [--view] [full]" "run.sh reads config.env directly"
rm -f "$CONFIG_DIR/config.env"

# Test K: run.sh propagates non-zero exit code without hanging when non-interactive,
# and rejects malformed quoting in LUMIERE_HERDR_ARGS without launching lumiere.
set +e
env MOCK_LUMIERE_LOG="$LUMIERE_LOG" MOCK_LUMIERE_EXIT=2 LUMIERE_BIN="$MOCK_DIR/lumiere" \
  bash "$ROOT/herdr-plugin/run.sh" </dev/null 2>/dev/null
rc=$?
set -e
[[ "$rc" -eq 2 ]] || fail "expected run.sh to propagate exit code 2, got $rc"

: > "$LUMIERE_LOG"
if env MOCK_LUMIERE_LOG="$LUMIERE_LOG" LUMIERE_BIN="$MOCK_DIR/lumiere" \
  LUMIERE_HERDR_MODE="diff" LUMIERE_HERDR_ARGS='--theme "unclosed' \
  bash "$ROOT/herdr-plugin/run.sh" </dev/null 2>/dev/null; then
  fail "expected malformed LUMIERE_HERDR_ARGS to fail"
fi
[[ ! -s "$LUMIERE_LOG" ]] || fail "lumiere should not run when LUMIERE_HERDR_ARGS fails to parse"

# Test L: manifest [[panes]] command launches run.sh from a non-plugin working directory.
OTHER_REPO="$TMP/other-repo"
mkdir -p "$OTHER_REPO"
: > "$LUMIERE_LOG"
python3 - "$ROOT" "$OTHER_REPO" "$MOCK_DIR/lumiere" "$LUMIERE_LOG" <<'PY'
import os, pathlib, subprocess, sys, tomllib

root, other_repo, lumiere_bin, lumiere_log = sys.argv[1:5]
manifest = tomllib.loads((pathlib.Path(root) / "herdr-plugin.toml").read_text())
cmd = manifest["panes"][0]["command"]
env = dict(os.environ)
env.update({
    "HERDR_PLUGIN_ROOT": root,
    "LUMIERE_BIN": lumiere_bin,
    "MOCK_LUMIERE_LOG": lumiere_log,
    "LUMIERE_HERDR_MODE": "diff",
    "LUMIERE_HERDR_ARGS": "-w",
})
subprocess.run(cmd, cwd=other_repo, env=env, check=True)
PY
assert_contains "$(cat "$LUMIERE_LOG")" "ARGS: [diff] [--agent-host] [herdr] [-w]" "manifest pane command from non-plugin cwd"

# Test M: concurrent Herdr sessions sharing w1 track state independently, and failed close recovers via reopen.
run_action close
run_action toggle HERDR_SESSION="default"
default_pane="$(latest_pane_id)"
: > "$LOG_FILE"
run_action toggle HERDR_SESSION="work"
work_pane="$(latest_pane_id)"
log="$(cat "$LOG_FILE")"
assert_contains "$log" "plugin pane open" "second session opens its own pane"
assert_not_contains "$log" "plugin pane close ${default_pane}" "second session does not close first session's pane"

: > "$LOG_FILE"
run_action toggle HERDR_SESSION="work" MOCK_FAIL_CLOSE=1
log="$(cat "$LOG_FILE")"
assert_contains "$log" "plugin pane close ${work_pane}" "toggle attempts close first"
assert_contains "$log" "plugin pane open" "toggle reopens when close fails"
run_action close HERDR_SESSION="default"
run_action close HERDR_SESSION="work"

printf 'All Herdr plugin tests passed!\n'
