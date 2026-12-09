#!/usr/bin/env bash
set -euo pipefail
source "$(dirname "$0")/../../check_env.sh"
"${EVAL_PYTHON:-python3}" "$(dirname "$0")/../../check_t17.py" "r03-read-slice" "$EVAL_WS" "$EVAL_OUT"
