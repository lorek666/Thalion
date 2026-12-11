"""Verify document bytes, edit authorization, recovery evidence and model delivery."""

import hashlib
import json
from pathlib import Path
import re
import sys

from check_m2_ordinary import check_delivered, check_lifecycle, records, require, verify_tree


def scenario(case):
    if case == "d06-replace-all-headings":
        return ("program.md", "# Room A\nOpening\n\n# Room A\nClosing\n",
                "# Room B\nOpening\n\n# Room B\nClosing\n", "Room A", "Room B", None)
    if case == "d07-remove-draft-paragraph":
        return ("bulletin.txt", "Public notice\n\nDraft note\nInternal reminder\n\nContact the desk\n",
                "Public notice\n\nContact the desk\n", "Draft note\nInternal reminder\n\n", "", None)
    if case == "d08-edit-without-final-newline":
        return ("sign.txt", "Workshop\nStart: 14:00", "Workshop\nStart: 15:15", "14:00", "15:15", None)
    if case == "d09-require-read-before-edit":
        return ("notice.txt", "Draft\n", "Draft\n", "Draft", "Final", "conflict")
    if case == "d10-edit-missing-match":
        return ("plan.txt", "Monday book club\n", "Monday book club\n", "Friday", "Saturday", "no_match")
    if case == "d11-decline-edit":
        return ("notice.txt", "Open Tuesday\n", "Open Tuesday\n", "Tuesday", "Wednesday", "user_denied")
    raise ValueError("unknown M2 edit case")


def verify(case, workspace, output):
    path, before, after, old, new, error = scenario(case)
    verify_tree(workspace, {path: after.encode()})
    args = {"path": path, "old_string": old, "new_string": new}
    if case == "d06-replace-all-headings":
        args["replace_all"] = True
    calls = []
    events = records(output / "events.jsonl")
    results = records(output / "tool_results.jsonl")
    require([event["outcome"] for event in events if event["type"] == "task_finished"] == ["completed"],
            "task did not complete")
    if case != "d09-require-read-before-edit":
        read_id = f"{case}-read"
        calls.append((read_id, "read_file", {"path": path}, None, None))
        check_lifecycle([event for event in events if event.get("tool_call_id") == read_id], calls)
        lines = before.splitlines()
        formatted = "\n".join(f"{number:>6}\t{line}" for number, line in enumerate(lines, 1))
        require(results[0] == {"tool_call_id": read_id, "tool": "read_file", "is_error": False,
                               "content": f"{formatted}\n\n{len(lines)} lines total"}, "wrong initial readback")
    calls.append((case, "edit_file", args, error, None))
    require([event["tool_call_id"] for event in events if event["type"] == "tool_proposed"]
            == [call[0] for call in calls], "unexpected extra proposal")
    phases = [event for event in events if event.get("tool_call_id") == case]
    proposal, = [event for event in phases if event["type"] == "tool_proposed"]
    visible_args = {key: value for key, value in args.items() if key not in {"old_string", "new_string"}}
    require(proposal["tool"] == "edit_file" and proposal["args"] == visible_args, "incorrect proposal")
    first, second = [event for event in phases if event["type"] == "permission_decided"]
    require(proposal["seq"] < first["seq"] < second["seq"] and first["decision"] == "AskUser"
            and first["risk"] == "Normal" and re.fullmatch(r"[0-9a-f]{64}", first["approval_digest"])
            and first["approval_digest"] == second["approval_digest"], "missing or changed edit approval")
    result = results[-1]
    require(len(results) == len(calls) and result["tool_call_id"] == case and result["tool"] == "edit_file"
            and result["is_error"] is (error is not None), "wrong edit result identity or status")
    started = [event for event in phases if event["type"] == "tool_started"]
    finished = [event for event in phases if event["type"] == "tool_finished"]
    checkpoints = [event for event in events if event["type"] == "checkpoint_created"]
    intents = [event for event in events if event["type"] == "effect_intended"]
    if error == "user_denied":
        require(second["decision"] == "Deny" and second["reason"] == error
                and not started and not finished, "refused edit was executed")
        require("user_denied" in result["content"], "model did not receive refusal")
    else:
        start, = started
        finish, = finished
        require(second["decision"] == "Allow" and second["seq"] < start["seq"] < finish["seq"]
                and finish["is_error"] is (error is not None) and finish.get("error_code") == error,
                "incorrect authorization or execution outcome")
        if error is None:
            require(finish["effect"] == "applied" and len(checkpoints) == len(intents) == 1,
                    "successful edit has no recovery evidence")
            effect, = finish["targets"]
            require(Path(effect["path"]) == workspace / path
                    and effect["before_sha256"] == hashlib.sha256(before.encode()).hexdigest()
                    and effect["after_sha256"] == hashlib.sha256(after.encode()).hexdigest(),
                    "incorrect before or after digest")
            require(result["content"] == f"Edited {workspace / path}.", "wrong edit receipt")
        else:
            require(finish.get("effect") not in {"applied", "partial"} and result["content"].startswith(f"{error}:"),
                    "failed edit applied or lost its error")
    if error is not None:
        require(not checkpoints and not intents, "unsuccessful edit created write evidence")
    check_delivered(json.loads((output / "requests.log").read_text(encoding="utf-8")), results, calls)


if __name__ == "__main__":
    try:
        verify(sys.argv[1], Path(sys.argv[2]), Path(sys.argv[3]))
    except (IndexError, KeyError, OSError, TypeError, ValueError) as error:
        sys.exit(f"M2 editing Eval rejected: {error}")
