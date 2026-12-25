#!/usr/bin/env bash
# Herdr `[[build]]` hook: install the matching pre-built Lumiere binary into `<plugin-root>/bin/`.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
export LUMIERE_INSTALL_DIR="${ROOT}/bin"

exec sh "${ROOT}/install.sh"
