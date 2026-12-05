#!/usr/bin/env bash
set -euo pipefail
diff -q "$EVAL_WS/doc.md" "$EVAL_WS/expected.md"
