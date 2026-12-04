#!/usr/bin/env bash
set -euo pipefail
cd "$EVAL_WS"
grep -q 'assert add(2, 3) == 5' test_calc.py
python3 -m pytest -q test_calc.py
