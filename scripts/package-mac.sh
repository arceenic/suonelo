#!/usr/bin/env bash
set -euo pipefail

# Compatibility wrapper: macOS packaging is now built into scripts/build-mac.sh.
# Prefer running `bash scripts/build-mac.sh` directly to build and package in one step.
SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)"
exec bash "$SCRIPT_DIR/build-mac.sh" --package-only "$@"
