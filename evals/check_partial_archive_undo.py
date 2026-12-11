"""Verify that undo restores only the successful moves in a partial archive batch."""

import json
from pathlib import Path
import sys

from check_m2_ordinary import (
    check_delivered,
    check_lifecycle,
    check_results,
    movement,
    records,
    require,
    verify_tree,
)


def verify(workspace, output):
    verify_tree(workspace, {
        "inbox/agenda.txt": b"New agenda.\n",
        "inbox/map.txt": b"Route sketch.\n",
        "inbox/report.txt": b"Session report.\n",
        "archive/agenda.txt": b"Archived agenda.\n",
    })
    calls = [("f08-move", "move_files", {"moves": [
        {"from": "inbox/agenda.txt", "to": "archive/agenda.txt"},
        {"from": "inbox/map.txt", "to": "archive/map.txt"},
        {"from": "inbox/report.txt", "to": "archive/reports/report.txt"},
    ], "on_conflict": "skip"}, None, "partial")]
    events = records(output / "events.jsonl")
    results = records(output / "tool_results.jsonl")
    check_lifecycle(events, calls)
    check_results(results, calls)
    check_delivered(json.loads((output / "requests.log").read_text(encoding="utf-8")), results, calls)

    finish, = [event for event in events if event["type"] == "tool_finished"]
    undo, = [event for event in events if event["type"] == "undo_applied"]
    require(finish["task_id"] and finish["task_id"] == undo["target_task_id"]
            and finish["session_id"] == undo["session_id"] and finish["seq"] < undo["seq"],
            "undo does not follow the move in the same task and session")
    require(undo["files_restored"] == 2 and undo["conflicts"] == 0,
            "undo did not restore exactly the successful moves")

    lines = results[0]["content"].splitlines()
    require(len(lines) == 4 and lines[0] == "moved 2, skipped 1, failed 0", "wrong partial move counts")
    movement(lines[1], "moved", "inbox/map.txt", "archive/map.txt")
    movement(lines[2], "moved", "inbox/report.txt", "archive/reports/report.txt")
    movement(lines[3], "skipped", "inbox/agenda.txt", "archive/agenda.txt", " (destination exists)")


if __name__ == "__main__":
    try:
        verify(Path(sys.argv[1]), Path(sys.argv[2]))
    except (IndexError, KeyError, OSError, TypeError, ValueError) as error:
        sys.exit(f"Partial archive undo Eval rejected: {error}")
