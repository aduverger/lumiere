#!/usr/bin/env bash
# Herdr `[[panes]]` entrypoint for Lumiere.
set -euo pipefail

ROOT="${HERDR_PLUGIN_ROOT:-$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)}"

pause_if_tty() {
  if [[ -t 0 ]]; then
    printf '\nPress Enter to close...' >&2
    read -r _ || true
  fi
}

find_lumiere_bin() {
  if [[ -n "${LUMIERE_BIN:-}" && -x "${LUMIERE_BIN}" ]]; then
    printf '%s' "${LUMIERE_BIN}"
    return 0
  fi
  if [[ -x "${ROOT}/bin/lumiere" ]]; then
    printf '%s' "${ROOT}/bin/lumiere"
    return 0
  fi
  if command -v lumiere >/dev/null 2>&1; then
    command -v lumiere
    return 0
  fi
  if [[ -x "${ROOT}/target/release/lumiere" ]]; then
    printf '%s' "${ROOT}/target/release/lumiere"
    return 0
  fi
  if [[ -x "${ROOT}/target/debug/lumiere" ]]; then
    printf '%s' "${ROOT}/target/debug/lumiere"
    return 0
  fi
  return 1
}

read_config_args() {
  local cfg="${HERDR_PLUGIN_CONFIG_DIR:-}/config.env"
  [[ -n "${HERDR_PLUGIN_CONFIG_DIR:-}" && -f "$cfg" ]] || return 1

  local line key val found=1 result=""
  while IFS= read -r line || [[ -n "$line" ]]; do
    line="${line#"${line%%[![:space:]]*}"}"
    line="${line%"${line##*[![:space:]]}"}"
    [[ -z "$line" || "$line" == \#* || "$line" != *=* ]] && continue
    key="${line%%=*}"
    val="${line#*=}"
    key="${key%"${key##*[![:space:]]}"}"
    val="${val#"${val%%[![:space:]]*}"}"
    if [[ "$val" == \"*\" && "$val" == *\" && ${#val} -ge 2 ]]; then
      val="${val:1:${#val}-2}"
    elif [[ "$val" == \'*\' && "$val" == *\' && ${#val} -ge 2 ]]; then
      val="${val:1:${#val}-2}"
    fi
    if [[ "$key" == "LUMIERE_ARGS" ]]; then
      result="$val"
      found=0
    fi
  done < "$cfg"
  if [[ "$found" -eq 0 ]]; then
    printf '%s' "$result"
    return 0
  fi
  return 1
}

append_parsed_args() {
  local raw="$1"
  [[ -n "$raw" ]] || return 0

  if command -v python3 >/dev/null 2>&1; then
    local token
    while IFS= read -r -d '' token; do
      CMD+=("$token")
    done < <(python3 -c '
import shlex, sys
for tok in shlex.split(sys.argv[1]):
    sys.stdout.write(tok + "\0")
' "$raw")
    return 0
  fi

  local -a words=()
  read -r -a words <<< "$raw"
  CMD+=("${words[@]}")
}

LUMIERE_EXEC=""
if ! LUMIERE_EXEC="$(find_lumiere_bin)"; then
  printf 'lumiere-herdr: could not find lumiere binary (reinstall with: herdr plugin install aduverger/lumiere)\n' >&2
  pause_if_tty
  exit 1
fi

MODE="${LUMIERE_HERDR_MODE:-diff}"
CMD=("$LUMIERE_EXEC" diff --agent-host herdr)

if [[ -n "${LUMIERE_HERDR_AGENT_TARGET:-}" ]]; then
  CMD+=(--agent-target "$LUMIERE_HERDR_AGENT_TARGET")
fi

if [[ "$MODE" == "pr" ]]; then
  CMD+=(--detect-pr)
  if [[ -n "${LUMIERE_HERDR_ARGS:-}" ]]; then
    append_parsed_args "$LUMIERE_HERDR_ARGS"
  fi
else
  EXTRA_ARGS="${LUMIERE_HERDR_ARGS-}"
  if [[ -z "${LUMIERE_HERDR_ARGS+x}" ]]; then
    if ! EXTRA_ARGS="$(read_config_args)"; then
      EXTRA_ARGS="-w"
    fi
  fi
  append_parsed_args "$EXTRA_ARGS"
fi

set +e
"${CMD[@]}"
status=$?
set -e

if [[ "$status" -ne 0 ]]; then
  printf '\nlumiere exited with status %d\n' "$status" >&2
  pause_if_tty
fi

exit "$status"
