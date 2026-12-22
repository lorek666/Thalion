#!/usr/bin/env bash
set -euo pipefail
source "$(dirname "$0")/../../check_env.sh"
python3 "$(dirname "$0")/verify.py" "$EVAL_OUT"
