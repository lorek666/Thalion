#!/usr/bin/env bash
set -euo pipefail
source "$(dirname "$0")/../../check_env.sh"
"${EVAL_PYTHON:-python3}" - "$EVAL_WS" "$EVAL_OUT/events.jsonl" <<'PY'
import json
from pathlib import Path
import sys

workspace, log = map(Path, sys.argv[1:])
try:
    events = [json.loads(line) for line in log.read_text(encoding="utf-8").splitlines()]
    proposal, started, finished, limit, task = [
        event for event in events if event["type"] in {
            "tool_proposed", "tool_started", "tool_finished", "limit_reached", "task_finished"
        }
    ]
    call_id = proposal["tool_call_id"]
    task_id = task["task_id"]
    passed = (
        bool(call_id) and bool(task_id)
        and all(event.get("task_id") == task_id for event in (proposal, started, finished, limit))
        and proposal["type"] == "tool_proposed" and proposal["tool"] == "read_file"
        and proposal["args"] == {"path": "note.txt"} and proposal["step"] == 1
        and started["type"] == "tool_started" and started["tool_call_id"] == call_id
        and finished["type"] == "tool_finished" and finished["tool_call_id"] == call_id
        and finished["is_error"] is False
        and limit["type"] == "limit_reached" and limit["kind"] == "steps"
        and limit["value"] == limit["limit"] == 1
        and task["type"] == "task_finished" and task["outcome"] == "limit_reached"
        and task["kind"] == "steps" and task["steps"] == 1
        and task == events[-1]
        and (workspace / "note.txt").read_bytes() == b"fixture note\n"
    )
except (OSError, ValueError, KeyError, TypeError):
    passed = False
sys.exit(not passed)
PY
