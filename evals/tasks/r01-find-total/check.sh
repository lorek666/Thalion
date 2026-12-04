#!/usr/bin/env bash
# 期望 1000（允许 1,000 / 1000.0；不允许 10000、1000.5 等）
set -euo pipefail
grep -Eq '(^|[^0-9.,])1,?000(\.0+)?([^0-9.,]|[.,]([^0-9]|$)|$)' "$EVAL_OUT/answer.txt"
