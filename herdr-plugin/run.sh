#!/usr/bin/env bash
# Herdr `[[panes]]` entrypoint for Lumiere.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="${HERDR_PLUGIN_ROOT:-$(cd "${SCRIPT_DIR}/.." && pwd)}"
# shellcheck source=herdr-plugin/config.sh
source "${SCRIPT_DIR}/config.sh"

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

append_parsed_args() {
  local raw="$1"
  [[ -n "$raw" ]] || return 0

  if command -v python3 >/dev/null 2>&1; then
    local tmp err_msg
    tmp="$(mktemp)"
    if ! err_msg="$({ python3 -c '
import shlex, sys
for tok in shlex.split(sys.argv[1]):
    sys.stdout.write(tok + "\0")
' "$raw" > "$tmp"; } 2>&1)"; then
      rm -f "$tmp"
      printf 'lumiere-herdr: invalid LUMIERE_ARGS (%s): %s\n' "$raw" "${err_msg##*$'\n'}" >&2
      pause_if_tty
      exit 1
    fi
    local token
    while IFS= read -r -d '' token; do
      CMD+=("$token")
    done < "$tmp"
    rm -f "$tmp"
    return 0
  fi

  local -a words=()
  read -r -a words <<< "$raw"
  if [[ ${#words[@]} -gt 0 ]]; then
    CMD+=("${words[@]}")
  fi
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
  if [[ -z "${LUMIERE_HERDR_ARGS+x}" ]]; then
    load_lumiere_config
    EXTRA_ARGS="$LUMIERE_ARGS"
  else
    EXTRA_ARGS="$LUMIERE_HERDR_ARGS"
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
