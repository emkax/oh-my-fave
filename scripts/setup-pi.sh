#!/usr/bin/env bash
set -euo pipefail

PINNED_PKG="@earendil-works/pi-coding-agent"
PINNED_VERSION="0.85.1"
INSTALL=0

if [[ "${1:-}" == "--install" ]]; then
  INSTALL=1
fi

if ! command -v node >/dev/null 2>&1; then
  echo "error: Node.js (>= 22.19.0) is required but was not found on PATH." >&2
  exit 1
fi

echo "Detected Node.js: $(node --version)"

CURRENT=""
if command -v pi >/dev/null 2>&1; then
  CURRENT="$(pi --version 2>/dev/null | tr -d '\r\n')"
fi

if [[ "$CURRENT" == "$PINNED_VERSION" ]]; then
  echo "Verified pinned Pi runtime: ${PINNED_PKG}@${CURRENT}"
  exit 0
fi

if [[ "$INSTALL" -ne 1 ]]; then
  if [[ -n "$CURRENT" ]]; then
    echo "error: Pi version mismatch: found '${CURRENT}', expected '${PINNED_VERSION}'. Re-run with --install." >&2
  else
    echo "error: Pi CLI not found. Re-run with --install to install ${PINNED_PKG}@${PINNED_VERSION}." >&2
  fi
  exit 1
fi

echo "Installing pinned ${PINNED_PKG}@${PINNED_VERSION}..."
npm install -g --ignore-scripts "${PINNED_PKG}@${PINNED_VERSION}"

AFTER="$(pi --version 2>/dev/null | tr -d '\r\n')"
if [[ "$AFTER" != "$PINNED_VERSION" ]]; then
  echo "error: Verification failed after install: found '${AFTER}', expected '${PINNED_VERSION}'." >&2
  exit 1
fi

echo "Successfully installed and verified ${PINNED_PKG}@${AFTER}"
