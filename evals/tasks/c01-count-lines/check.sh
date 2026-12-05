#!/usr/bin/env bash
set -euo pipefail
python3 - "$EVAL_OUT/answer.txt" <<'PY'
from pathlib import Path
import sys

answer = Path(sys.argv[1]).read_bytes().strip()
sys.exit(answer != b"5")
PY
