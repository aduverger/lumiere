#!/usr/bin/env bash
# Herdr plugin action dispatcher for Lumiere.
set -euo pipefail

HERDR_BIN="${HERDR_BIN_PATH:-herdr}"
PLUGIN_ID="${HERDR_PLUGIN_ID:-aduverger.lumiere}"
ACTION="${1:-${HERDR_PLUGIN_ACTION_ID:-toggle}}"

# Defaults (overridable via $HERDR_PLUGIN_CONFIG_DIR/config.env).
LUMIERE_PLACEMENT="overlay"
LUMIERE_DIRECTION="right"
LUMIERE_ARGS="-w"
LUMIERE_PR_PLACEMENT=""
LUMIERE_PR_ARGS=""
LUMIERE_POPUP_WIDTH=""
LUMIERE_POPUP_HEIGHT=""

die() {
  printf 'lumiere-herdr: %s\n' "$1" >&2
  exit 1
}

strip_quotes() {
  local val="$1"
  if [[ "$val" == \"*\" && "$val" == *\" && ${#val} -ge 2 ]]; then
    val="${val:1:${#val}-2}"
  elif [[ "$val" == \'*\' && "$val" == *\' && ${#val} -ge 2 ]]; then
    val="${val:1:${#val}-2}"
  fi
  printf '%s' "$val"
}

load_config() {
  local cfg="${HERDR_PLUGIN_CONFIG_DIR:-}/config.env"
  [[ -n "${HERDR_PLUGIN_CONFIG_DIR:-}" && -f "$cfg" ]] || return 0

  local line key val
  while IFS= read -r line || [[ -n "$line" ]]; do
    line="${line#"${line%%[![:space:]]*}"}"
    line="${line%"${line##*[![:space:]]}"}"
    [[ -z "$line" || "$line" == \#* || "$line" != *=* ]] && continue

    key="${line%%=*}"
    val="${line#*=}"
    key="${key%"${key##*[![:space:]]}"}"
    val="${val#"${val%%[![:space:]]*}"}"
    val="$(strip_quotes "$val")"

    case "$key" in
      LUMIERE_PLACEMENT)    LUMIERE_PLACEMENT="$val" ;;
      LUMIERE_DIRECTION)    LUMIERE_DIRECTION="$val" ;;
      LUMIERE_ARGS)         LUMIERE_ARGS="$val" ;;
      LUMIERE_PR_PLACEMENT) LUMIERE_PR_PLACEMENT="$val" ;;
      LUMIERE_PR_ARGS)      LUMIERE_PR_ARGS="$val" ;;
      LUMIERE_POPUP_WIDTH)  LUMIERE_POPUP_WIDTH="$val" ;;
      LUMIERE_POPUP_HEIGHT) LUMIERE_POPUP_HEIGHT="$val" ;;
      *) ;;
    esac
  done < "$cfg"
}

validate_placement() {
  case "$1" in
    overlay|split|zoomed|popup|tab) ;;
    *) die "invalid placement '$1' (expected overlay, split, zoomed, popup, or tab)" ;;
  esac
}

validate_direction() {
  case "$1" in
    right|down) ;;
    *) die "invalid direction '$1' (expected right or down)" ;;
  esac
}

# Extract the first non-empty string field from JSON on stdin using jq, python3, or a regex fallback.
# Arguments are dot-separated paths tried in order (e.g. "result.pane.pane_id" "result.pane_id").
json_first() {
  local payload
  payload="$(cat)"
  [[ -n "$payload" ]] || return 0

  if command -v jq >/dev/null 2>&1; then
    local path val
    for path in "$@"; do
      val="$(printf '%s' "$payload" | jq -r ".${path} // empty | select(type == \"string\" and length > 0)" 2>/dev/null || true)"
      if [[ -n "$val" ]]; then
        printf '%s' "$val"
        return 0
      fi
    done
    return 0
  fi

  if command -v python3 >/dev/null 2>&1; then
    printf '%s' "$payload" | python3 -c '
import json, sys
try:
    data = json.load(sys.stdin)
except Exception:
    sys.exit(0)
for path in sys.argv[1:]:
    cur = data
    for key in path.split("."):
        if isinstance(cur, dict) and key in cur:
            cur = cur[key]
        else:
            cur = None
            break
    if isinstance(cur, str) and cur:
        sys.stdout.write(cur)
        sys.exit(0)
' "$@" 2>/dev/null || true
    return 0
  fi

  local path leaf val
  for path in "$@"; do
    leaf="${path##*.}"
    val="$(printf '%s' "$payload" | sed -nE "s/.*\"${leaf}\"[[:space:]]*:[[:space:]]*\"([^\"]+)\".*/\1/p" | head -n 1)"
    if [[ -n "$val" ]]; then
      printf '%s' "$val"
      return 0
    fi
  done
}

ACTIVE_PANE_ID="${HERDR_PANE_ID:-}"

resolve_active_pane_id() {
  if [[ -n "$ACTIVE_PANE_ID" ]]; then
    printf '%s' "$ACTIVE_PANE_ID"
    return 0
  fi
  local cur_json
  cur_json="$("$HERDR_BIN" pane current 2>/dev/null || true)"
  if [[ -n "$cur_json" ]]; then
    printf '%s' "$cur_json" | json_first \
      result.pane.pane_id \
      result.pane_id \
      pane.pane_id \
      pane_id
  fi
}

resolve_cwd() {
  local pane_id="$1"
  local pane_json="" cwd=""

  if [[ -n "$pane_id" ]]; then
    pane_json="$("$HERDR_BIN" pane get "$pane_id" 2>/dev/null || true)"
  fi
  if [[ -z "$pane_json" ]]; then
    pane_json="$("$HERDR_BIN" pane current 2>/dev/null || true)"
  fi
  if [[ -n "$pane_json" ]]; then
    cwd="$(printf '%s' "$pane_json" | json_first \
      result.pane.foreground_cwd \
      result.pane.cwd \
      pane.foreground_cwd \
      pane.cwd \
      foreground_cwd \
      cwd)"
  fi

  if [[ -z "$cwd" && -n "${HERDR_PLUGIN_CONTEXT_JSON:-}" ]]; then
    cwd="$(printf '%s' "$HERDR_PLUGIN_CONTEXT_JSON" | json_first \
      focused_pane.foreground_cwd \
      focused_pane.cwd \
      pane.foreground_cwd \
      pane.cwd \
      worktree.path \
      worktree.cwd \
      workspace.cwd \
      cwd)"
  fi

  printf '%s' "$cwd"
}

resolve_agent_target() {
  local pane_id="$1"
  [[ -n "$pane_id" ]] || return 0
  if "$HERDR_BIN" agent get "$pane_id" >/dev/null 2>&1; then
    printf '%s' "$pane_id"
  fi
}

state_file_path() {
  local base="${HERDR_PLUGIN_STATE_DIR:-${TMPDIR:-/tmp}/lumiere-herdr-state}"
  local raw_scope="${HERDR_WORKSPACE_ID:-default}"
  local scope
  scope="$(printf '%s' "$raw_scope" | tr -c 'A-Za-z0-9._-' '_')"
  printf '%s/pane-%s.state' "$base" "$scope"
}

read_tracked_pane() {
  local sf="$1"
  TRACKED_PANE_ID=""
  TRACKED_PLACEMENT=""
  TRACKED_MODE=""

  [[ -f "$sf" ]] || return 1

  local pane_id="" placement="" mode=""
  IFS=$'\t' read -r pane_id placement mode < "$sf" || true
  [[ -n "$pane_id" ]] || { rm -f "$sf"; return 1; }

  if "$HERDR_BIN" pane get "$pane_id" >/dev/null 2>&1; then
    TRACKED_PANE_ID="$pane_id"
    TRACKED_PLACEMENT="$placement"
    TRACKED_MODE="$mode"
    return 0
  fi

  rm -f "$sf"
  return 1
}

write_tracked_pane() {
  local sf="$1" pane_id="$2" placement="$3" mode="$4"
  [[ -n "$pane_id" ]] || return 0
  mkdir -p "$(dirname "$sf")"
  printf '%s\t%s\t%s\n' "$pane_id" "$placement" "$mode" > "$sf"
}

close_tracked_pane() {
  local sf="$1"
  if read_tracked_pane "$sf"; then
    "$HERDR_BIN" plugin pane close "$TRACKED_PANE_ID" >/dev/null
    rm -f "$sf"
    if [[ "$ACTIVE_PANE_ID" == "$TRACKED_PANE_ID" ]]; then
      ACTIVE_PANE_ID=""
    fi
    return 0
  fi
  return 1
}

open_pane() {
  local placement="$1"
  local mode="$2"
  local extra_args="$3"
  local sf="$4"

  validate_placement "$placement"
  validate_direction "$LUMIERE_DIRECTION"

  local target_pane cwd agent_target
  target_pane="$(resolve_active_pane_id)"
  cwd="$(resolve_cwd "$target_pane")"
  agent_target="$(resolve_agent_target "$target_pane")"

  local cmd=(
    "$HERDR_BIN" plugin pane open
    --plugin "$PLUGIN_ID"
    --entrypoint diff
    --placement "$placement"
    --focus
  )

  case "$placement" in
    split)
      cmd+=(--direction "$LUMIERE_DIRECTION")
      if [[ -n "$target_pane" ]]; then
        cmd+=(--target-pane "$target_pane")
      fi
      ;;
    zoomed)
      if [[ -n "$target_pane" ]]; then
        cmd+=(--target-pane "$target_pane")
      fi
      ;;
    tab)
      if [[ -n "${HERDR_WORKSPACE_ID:-}" ]]; then
        cmd+=(--workspace "$HERDR_WORKSPACE_ID")
      fi
      ;;
    popup)
      if [[ -n "$LUMIERE_POPUP_WIDTH" ]]; then
        cmd+=(--width "$LUMIERE_POPUP_WIDTH")
      fi
      if [[ -n "$LUMIERE_POPUP_HEIGHT" ]]; then
        cmd+=(--height "$LUMIERE_POPUP_HEIGHT")
      fi
      ;;
    overlay) ;;
  esac

  if [[ -n "$cwd" ]]; then
    cmd+=(--cwd "$cwd")
  fi

  cmd+=(--env "LUMIERE_HERDR_MODE=${mode}")
  cmd+=(--env "LUMIERE_HERDR_ARGS=${extra_args}")
  if [[ -n "$agent_target" ]]; then
    cmd+=(--env "LUMIERE_HERDR_AGENT_TARGET=${agent_target}")
  fi
  if [[ -n "${EDITOR:-}" ]]; then
    cmd+=(--env "EDITOR=${EDITOR}")
  fi

  local output opened_id
  output="$("${cmd[@]}")"
  opened_id="$(printf '%s' "$output" | json_first result.pane.pane_id result.pane_id pane.pane_id pane_id)"

  if [[ "$placement" != "popup" && -n "$opened_id" ]]; then
    write_tracked_pane "$sf" "$opened_id" "$placement" "$mode"
  fi
}

load_config
STATE_FILE="$(state_file_path)"

case "$ACTION" in
  toggle)
    if close_tracked_pane "$STATE_FILE"; then
      exit 0
    fi
    open_pane "$LUMIERE_PLACEMENT" "diff" "$LUMIERE_ARGS" "$STATE_FILE"
    ;;
  open-overlay)
    if read_tracked_pane "$STATE_FILE"; then
      if [[ "$TRACKED_PLACEMENT" == "overlay" && "$TRACKED_MODE" == "diff" ]]; then
        "$HERDR_BIN" plugin pane focus "$TRACKED_PANE_ID" >/dev/null
        exit 0
      fi
      close_tracked_pane "$STATE_FILE" || true
    fi
    open_pane "overlay" "diff" "$LUMIERE_ARGS" "$STATE_FILE"
    ;;
  open-split)
    if read_tracked_pane "$STATE_FILE"; then
      if [[ "$TRACKED_PLACEMENT" == "split" && "$TRACKED_MODE" == "diff" ]]; then
        "$HERDR_BIN" plugin pane focus "$TRACKED_PANE_ID" >/dev/null
        exit 0
      fi
      close_tracked_pane "$STATE_FILE" || true
    fi
    open_pane "split" "diff" "$LUMIERE_ARGS" "$STATE_FILE"
    ;;
  review-pr)
    close_tracked_pane "$STATE_FILE" || true
    open_pane "${LUMIERE_PR_PLACEMENT:-$LUMIERE_PLACEMENT}" "pr" "$LUMIERE_PR_ARGS" "$STATE_FILE"
    ;;
  close)
    close_tracked_pane "$STATE_FILE" || true
    ;;
  *)
    die "unknown action '$ACTION' (expected toggle, open-overlay, open-split, review-pr, or close)"
    ;;
esac
