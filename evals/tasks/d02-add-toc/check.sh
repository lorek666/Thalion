#!/usr/bin/env bash
set -euo pipefail
source "$(dirname "$0")/../../check_env.sh"
f="$EVAL_WS/README.md"
for a in install usage license; do grep -qi "](#$a)" "$f"; done
[ "$(grep -c '^## ' "$f")" = "3" ]
