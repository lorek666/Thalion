#!/usr/bin/env bash
set -euo pipefail
source "$(dirname "$0")/../../check_env.sh"
cd "$EVAL_WS"
for file in 2026-01-01.jpg 2026-02-15.jpg notes.txt; do
  test -f "$file"
  test ! -L "$file"
done
printf 1 | cmp - 2026-01-01.jpg
printf 2 | cmp - 2026-02-15.jpg
printf keep | cmp - notes.txt
test "$(find . -mindepth 1 | wc -l)" -eq 3
