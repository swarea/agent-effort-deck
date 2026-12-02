#!/usr/bin/env bash
# Unix entry point. On Windows, run python scripts/package.py.
set -euo pipefail
exec python3 "$(dirname "$0")/package.py" "$@"
