#!/usr/bin/env bash
set -euo pipefail
source "$(dirname "$0")/../../check_env.sh"
cd "$EVAL_WS"
for file in a.jpg b.jpg c.pdf d.txt e.txt; do
  dir=${file##*.}
  test ! -L "$dir"
  test ! -L "$dir/$file"
  test -f "$dir/$file"
  printf '%s' "$file" | cmp - "$dir/$file"
done
# Three directories and five files, including any hidden entries in the count.
test "$(find . -mindepth 1 | wc -l)" -eq 8
