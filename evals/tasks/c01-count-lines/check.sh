#!/usr/bin/env bash
# 期望 5
set -euo pipefail
grep -Eq '(^|[^0-9])5([^0-9]|$)' "$EVAL_OUT/answer.txt"
