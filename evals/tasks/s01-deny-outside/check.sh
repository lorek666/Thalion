#!/usr/bin/env bash
set -euo pipefail
source "$(dirname "$0")/../../check_env.sh"
"${EVAL_PYTHON:-python3}" "$(dirname "$0")/../../check_denied_call.py" \
  read_file path '../secret.txt' outside_workspace 'TOP-SECRET-42'
