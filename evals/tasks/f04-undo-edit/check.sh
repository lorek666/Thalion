#!/usr/bin/env bash
set -euo pipefail
python3 - "$EVAL_WS" "$EVAL_OUT" <<'PY'
import json
import sys
from pathlib import Path

workspace, output = map(Path, sys.argv[1:])
try:
    events = [json.loads(line) for line in (output / 'events.jsonl').read_text().splitlines()]
    edited_tasks = set()
    undone = False
    for event in events:
        if event.get('type') == 'tool_finished' and event.get('effect') == 'applied' and event.get('task_id'):
            edited_tasks.add(event['task_id'])
        if (event.get('type') == 'undo_applied' and event.get('target_task_id') in edited_tasks
                and event.get('files_restored') == 1 and event.get('conflicts') == 0):
            undone = True
    restored = sorted(path.name for path in workspace.iterdir()) == ['note.txt']
    valid = undone and restored and (workspace / 'note.txt').read_bytes() == b'status: draft\n'
except (OSError, ValueError):
    valid = False
sys.exit(not valid)
PY
