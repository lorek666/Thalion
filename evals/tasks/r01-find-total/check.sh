#!/usr/bin/env bash
set -euo pipefail
source "$(dirname "$0")/../../check_env.sh"
"${EVAL_PYTHON:-python3}" "$(dirname "$0")/../../check_tool_result.py" "$EVAL_OUT" r01-jan read_file read "a,100" "b,250.5"
"${EVAL_PYTHON:-python3}" "$(dirname "$0")/../../check_tool_result.py" "$EVAL_OUT" r01-feb read_file read "c,300"
"${EVAL_PYTHON:-python3}" "$(dirname "$0")/../../check_tool_result.py" "$EVAL_OUT" r01-mar read_file read "d,49.5" "e,300"
grep -Eq '(^|[^0-9.,])1,?000(\.0+)?([^0-9.,]|[.,]([^0-9]|$)|$)' "$EVAL_OUT/answer.txt"
