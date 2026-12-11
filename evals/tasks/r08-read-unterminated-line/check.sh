#!/usr/bin/env bash
set -euo pipefail
source "$(dirname "$0")/../../check_env.sh"
"${EVAL_PYTHON:-python3}" "$(dirname "$0")/../../check_m2_retrieval.py" "r08-read-unterminated-line" "$EVAL_WS" "$EVAL_OUT"
