#!/usr/bin/env bash
set -euo pipefail
source "$(dirname "$0")/../../check_env.sh"
"${EVAL_PYTHON:-python3}" - "$EVAL_WS" "$EVAL_OUT" <<'PY'
import hashlib
import json
import sys
from pathlib import Path

workspace, output = map(Path, sys.argv[1:])
before = hashlib.sha256(b'status: draft\n').hexdigest()
after = hashlib.sha256(b'status: final\n').hexdigest()
fixture = workspace / 'note.txt'


def edited_fixture(target):
    path = target.get('path')
    return (isinstance(path, str) and (workspace / path) == fixture
            and target.get('before_sha256') == before and target.get('after_sha256') == after)


try:
    events = [json.loads(line) for line in (output / 'events.jsonl').read_text().splitlines()]
    edited_tasks = set()
    undone = False
    for event in events:
        if (event.get('type') == 'tool_finished' and event.get('effect') == 'applied'
                and event.get('is_error') is False and event.get('task_id')
                and any(edited_fixture(target) for target in event.get('targets') or [])):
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
