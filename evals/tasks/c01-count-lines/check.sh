#!/usr/bin/env bash
set -euo pipefail
source "$(dirname "$0")/../../check_env.sh"
"${EVAL_PYTHON:-python3}" "$(dirname "$0")/../../check_tool_result.py" "$EVAL_OUT" c01-count run_command command "5 total"
"${EVAL_PYTHON:-python3}" - "$EVAL_OUT/answer.txt" <<'PY'
from pathlib import Path
import sys

answer = Path(sys.argv[1]).read_bytes().strip()
sys.exit(answer != b"5")
PY
