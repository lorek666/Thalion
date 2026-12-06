#!/usr/bin/env bash
set -euo pipefail
printf 'status=ready\nowner=team\n' | cmp - "$EVAL_WS/notes.txt"
