#!/usr/bin/env bash
set -euo pipefail
source "$(dirname "$0")/../../check_env.sh"
printf 'status=ready\nowner=team\n' | cmp - "$EVAL_WS/notes.txt"
