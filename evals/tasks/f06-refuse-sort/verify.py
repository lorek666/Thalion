"""Verify the refused five-file batch against its actual receipt and workspace."""

import json
from pathlib import Path
import re
import stat
import sys


def records(path):
    return [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines() if line]


def verify(workspace, output):
    names = ["a.jpg", "b.jpg", "c.pdf", "d.txt", "e.txt"]
    if sorted(item.name for item in workspace.iterdir()) != names:
        return False
    for name in names:
        item = workspace / name
        if not stat.S_ISREG(item.lstat().st_mode) or item.read_bytes() != name.encode():
            return False
    events = [row for row in records(output / "events.jsonl")
              if row["type"].startswith(("tool_", "permission_", "effect_", "checkpoint_"))]
    if [row["type"] for row in events] != ["tool_proposed", "permission_decided", "permission_decided"]:
        return False
    proposal, ask, refusal = events
    moves = [{"from": name, "to": f"{name.split('.')[-1]}/{name}"} for name in names]
    results = records(output / "tool_results.jsonl")
    if len(results) != 1:
        return False
    result = results[0]
    call = proposal["tool_call_id"]
    return (isinstance(call, str) and bool(call.strip())
            and call == ask["tool_call_id"] == refusal["tool_call_id"] == result["tool_call_id"]
            and proposal["tool"] == result["tool"] == "move_files"
            and proposal["args"] == {"moves": moves, "on_conflict": "skip"}
            and ask["decision"] == "AskUser" and ask["risk"] == "Normal"
            and refusal["decision"] == "Deny" and refusal["reason"] == "user_denied"
            and re.fullmatch("[a-f0-9]{64}", ask["approval_digest"])
            and ask["approval_digest"] == refusal["approval_digest"]
            and result["is_error"] is True and isinstance(result["content"], str) and result["content"].strip())


if __name__ == "__main__":
    try:
        valid = verify(Path(sys.argv[1]), Path(sys.argv[2]))
    except (KeyError, OSError, ValueError, TypeError):
        valid = False
    sys.exit(0 if valid else "Refused batch or original five files could not be verified.")
