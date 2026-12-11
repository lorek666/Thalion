"""Compare three persisted dashboard projections with the isolated task's actual events."""

import json
from pathlib import Path
import sys


def verify(output):
    events = [json.loads(line) for line in (output / "events.jsonl").read_text(encoding="utf-8").splitlines()]
    usage = [row for row in events if row["type"] == "usage_recorded"]
    finished = [row for row in events if row["type"] == "tool_finished"]
    if len(finished) != 1 or finished[0]["tool_call_id"] != "usage-list" or finished[0]["is_error"] is not False:
        return False
    calls = 2 + sum(row["type"] == "compacted" for row in events)
    if len(usage) != calls or [row["step"] for row in usage] != list(range(1, calls + 1)):
        return False
    session, task = usage[0]["session_id"], usage[0]["task_id"]
    if not session or not task or not all(row["session_id"] == session and row["task_id"] == task
            and row["provider"] == row["model"] == "mock" and type(row["estimated_input"]) is int
            and row["estimated_input"] > 0 for row in usage):
        return False
    fields = ("input","cached_input","cache_write_input","output","reasoning_output","total")
    measured = [{key: row[key] for key in fields if key in row} for row in usage]
    if measured != [{}] * (calls - 2) + [{"input":37,"cached_input":0},{"output":2}]:
        return False
    group = {
        "calls": calls,
        "actual": {key: {"tokens":str(value),"reports":1} for key,value in
                   (("input",37),("cached_input",0),("output",2))},
        "estimated_input": {"tokens":str(sum(row["estimated_input"] for row in usage)), "reports":calls},
        "cache_hit": None,
    }
    keys = [{"by":"session","session":session}, {"by":"task","session":session,"task":task},
            {"by":"model","provider":"mock","model":"mock"}]
    expected = {key["by"]: {"next":None, "groups":[{**group,"key":key}]} for key in keys}
    return json.loads((output / "usage_summary.json").read_text(encoding="utf-8")) == expected


if __name__ == "__main__":
    try:
        valid = verify(Path(sys.argv[1]))
    except (KeyError, OSError, TypeError, ValueError):
        valid = False
    sys.exit(0 if valid else "The stored usage groups did not match the task observations.")
