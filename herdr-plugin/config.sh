#!/usr/bin/env bash
# Shared config.env loader for Lumiere's Herdr plugin scripts.

LUMIERE_PLACEMENT="overlay"
LUMIERE_DIRECTION="right"
LUMIERE_ARGS="-w"
LUMIERE_PR_PLACEMENT=""
LUMIERE_PR_ARGS=""
LUMIERE_POPUP_WIDTH=""
LUMIERE_POPUP_HEIGHT=""

strip_quotes() {
  local val="$1"
  if [[ "$val" == \"*\" && "$val" == *\" && ${#val} -ge 2 ]]; then
    val="${val:1:${#val}-2}"
  elif [[ "$val" == \'*\' && "$val" == *\' && ${#val} -ge 2 ]]; then
    val="${val:1:${#val}-2}"
  fi
  printf '%s' "$val"
}

load_lumiere_config() {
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
