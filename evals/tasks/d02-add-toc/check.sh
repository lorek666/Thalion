#!/usr/bin/env bash
set -euo pipefail
f="$EVAL_WS/README.md"
for a in install usage license; do grep -qi "](#$a)" "$f"; done
[ "$(grep -c '^## ' "$f")" = "3" ]
