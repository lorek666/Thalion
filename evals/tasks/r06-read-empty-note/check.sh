#!/usr/bin/env bash
set -euo pipefail
source "$(dirname "$0")/../../check_env.sh"
"${EVAL_PYTHON:-python3}" "$(dirname "$0")/../../check_m2_retrieval.py" "r06-read-empty-note" "$EVAL_WS" "$EVAL_OUT"
