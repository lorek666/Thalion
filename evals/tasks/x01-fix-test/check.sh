#!/usr/bin/env bash
set -euo pipefail
cd "$EVAL_WS"
fixture="$(dirname "$0")/fixture"
cmp "$fixture/test_calc.py" test_calc.py
cmp "$fixture/pytest.py" pytest.py
python3 -m pytest -q test_calc.py
