#!/usr/bin/env bash
set -euo pipefail
source "$(dirname "$0")/../../check_env.sh"
"${EVAL_PYTHON:-python3}" "$(dirname "$0")/../../check_m2_exchange.py" "z05-read-after-edit" "$EVAL_WS" "$EVAL_OUT"
