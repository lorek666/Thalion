#!/usr/bin/env bash
set -euo pipefail
source "$(dirname "$0")/../../check_env.sh"
cd "$EVAL_WS"
fixture="$(dirname "$0")/fixture"
cmp "$fixture/test_calc.sh" test_calc.sh
"${EVAL_PYTHON:-python3}" "$(dirname "$0")/../../check_tool_result.py" "$EVAL_OUT" x01-test run_command command "1 test(s) passed"
sh test_calc.sh
