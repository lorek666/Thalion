#!/usr/bin/env bash
set -euo pipefail
cd "$EVAL_WS"
[ "$(cat 2026-01-01.jpg)" = "1" ] && [ "$(cat 2026-02-15.jpg)" = "2" ]
[ -f notes.txt ] && ! ls IMG_* >/dev/null 2>&1
