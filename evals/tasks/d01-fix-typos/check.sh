#!/usr/bin/env bash
set -euo pipefail
test -f "$EVAL_WS/doc.md"
test ! -L "$EVAL_WS/doc.md"
cmp "$(dirname "$0")/expected.md" "$EVAL_WS/doc.md"
