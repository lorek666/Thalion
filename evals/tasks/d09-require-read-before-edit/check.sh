#!/usr/bin/env bash
set -euo pipefail
source "$(dirname "$0")/../../check_env.sh"
"${EVAL_PYTHON:-python3}" "$(dirname "$0")/../../check_m2_edit.py" "d09-require-read-before-edit" "$EVAL_WS" "$EVAL_OUT"
