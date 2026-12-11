"""Check the three offline M2 tasks against their workspace and real tool exchange."""

import json
from pathlib import Path
import re
import stat
import sys


NOTICE = "\ufeff# 排班\r\nStart: 10:15\r\nKeep: 周一\r\n".encode()
MOVES = {"moves": [
    {"from": "inbox/agenda.txt", "to": "archive/agenda.txt"},
    {"from": "inbox/map.txt", "to": "archive/map.txt"},
], "on_conflict": "skip"}


def require(condition, message):
    if not condition:
        raise ValueError(message)


def records(path):
    return [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines()]


def verify_tree(root, files):
    for path, content in files.items():
        require(stat.S_ISREG((root / path).lstat().st_mode) and (root / path).read_bytes() == content,
                f"wrong working copy at {path}")
    directories = {parent.as_posix() for path in files for parent in Path(path).parents if parent != Path(".")}
    expected = set(files) | directories
    entries = {path.relative_to(root).as_posix() for path in root.rglob("*")}
    require(entries == expected, "unexpected working copy entries")


def check_lifecycle(events, calls):
    phases = {"tool_proposed", "permission_decided", "tool_started", "tool_finished"}
    observed = [event for event in events if event.get("type") in phases]
    expect = []
    for call_id, tool, args, error, effect in calls:
        arguments = {key: value for key, value in args.items()
                     if tool != "edit_file" or key not in ("old_string", "new_string")}
        expect.append((call_id, "tool_proposed", {"tool": tool, "args": arguments}))
        if effect is not None:
            expect.append((call_id, "permission_decided", {"decision": "AskUser", "risk": "Normal"}))
        expect.extend([
            (call_id, "permission_decided", {"decision": "Allow"}),
            (call_id, "tool_started", {}),
            (call_id, "tool_finished", {"is_error": error is not None, "error_code": error, "effect": effect}),
        ])
    require(len(observed) == len(expect), "incorrect number of tool lifecycle events")
    sequence = [row["seq"] for row in observed]
    require(sequence == sorted(set(sequence)) and all(type(seq) is int for seq in sequence),
            "tool lifecycle events are out of order")
    asked = {}
    for row, (call_id, phase, facts) in zip(observed, expect, strict=True):
        require(row["tool_call_id"] == call_id and row["type"] == phase
                and all(row.get(key) == value for key, value in facts.items()), f"unexpected {phase} for {call_id}")
        if row.get("decision") == "AskUser":
            digest = row["approval_digest"]
            require(re.fullmatch(r"[0-9a-f]{64}", digest) is not None, "missing approval fingerprint")
            asked[call_id] = digest
        elif row.get("decision") == "Allow" and call_id in asked:
            require(row["approval_digest"] == asked[call_id], "approval fingerprint changed before execution")


def check_results(results, calls):
    require(len(results) == len(calls), "wrong number of tool results")
    for result, (call_id, tool, _, error, _) in zip(results, calls, strict=True):
        require(result["tool_call_id"] == call_id and result["tool"] == tool
                and result["is_error"] is (error is not None) and bool(result["content"]),
                f"missing or incorrect tool result for {call_id}")


def check_delivered(requests, results, calls):
    measured = [request for request in requests if request["cache_key"] is not None]
    require(len(measured) == len(calls) + 1 and len({request["cache_key"] for request in measured}) == 1,
            "expected one recorded request per tool plus the final answer")
    # Derive the expected model-visible exchange from the independent tool-result receipt.
    exchange = []
    for request, (call_id, tool, args, _, _), result in zip(measured[1:], calls, results, strict=True):
        exchange.extend([
            ("assistant", {"id": call_id, "name": tool, "args": args}),
            ("tool", {key: result[key] for key in ("tool_call_id", "content", "is_error")}),
        ])
        captured = []
        for message in request["messages"]:
            role = message["role"]
            for part in message["parts"]:
                if role == "assistant" and "tool_call" in part:
                    captured.append((role, part["tool_call"]))
                elif role == "tool" and "tool_result" in part:
                    captured.append((role, part["tool_result"]))
        require(captured == exchange, f"model did not receive the ordered tool exchange through {call_id}")


def movement(line, verb, source, target, suffix=""):
    prefix = f"{verb} "
    require(line.startswith(prefix) and line.endswith(suffix), "incorrect archive disposition")
    body = line[len(prefix):].removesuffix(suffix).replace("\\", "/")
    left, separator, right = body.partition(" -> ")
    require(separator and left.endswith(f"/{source}") and right.endswith(f"/{target}"),
            "incorrect archive names in tool result")


def verify(case, workspace, output):
    if case == "f07-skip-archive-collision":
        calls = [("f07-move", "move_files", MOVES, None, "partial")]
        files = {
            "inbox/agenda.txt": b"New agenda.\n",
            "archive/agenda.txt": b"Archived agenda.\n",
            "archive/map.txt": b"Route sketch.\n",
        }
    elif case == "d04-keep-document-format":
        calls = [
            ("d04-read", "read_file", {"path": "notice.txt"}, None, None),
            ("d04-edit", "edit_file",
             {"path": "notice.txt", "old_string": "Start: 09:30", "new_string": "Start: 10:15"}, None, "applied"),
        ]
        files = {"notice.txt": NOTICE}
    elif case == "r05-find-moved-note":
        calls = [
            ("r05-missing", "read_file", {"path": "workshop.txt"}, "not_found", None),
            ("r05-list", "list_dir", {"path": "notes", "depth": 1}, None, None),
            ("r05-read", "read_file", {"path": "notes/session.txt"}, None, None),
        ]
        files = {"notes/session.txt": b"Start: 14:30\n"}
    else:
        raise ValueError("unknown M2 case")

    verify_tree(workspace, files)
    events = records(output / "events.jsonl")
    results = records(output / "tool_results.jsonl")
    check_lifecycle(events, calls)
    check_results(results, calls)
    requests = json.loads((output / "requests.log").read_text(encoding="utf-8"))
    check_delivered(requests, results, calls)
    content = [row["content"] for row in results]
    if case == "f07-skip-archive-collision":
        lines = content[0].splitlines()
        require(len(lines) == 3 and lines[0] == "moved 1, skipped 1, failed 0", "wrong partial move counts")
        movement(lines[1], "moved", "inbox/map.txt", "archive/map.txt")
        movement(lines[2], "skipped", "inbox/agenda.txt", "archive/agenda.txt", " (destination exists)")
    elif case == "d04-keep-document-format":
        require(content[0] == "     1\t# 排班\n     2\tStart: 09:30\n     3\tKeep: 周一\n\n3 lines total",
                "wrong pre-edit readback")
        require(content[1] == f"Edited {workspace / 'notice.txt'}.", "wrong edit receipt")
    else:
        require(content == ["not_found: Path does not exist: workshop.txt", "session.txt [file]",
                            "     1\tStart: 14:30\n\n1 lines total"], "wrong lookup results")
        require((output / "answer.txt").read_text(encoding="utf-8").strip() == "14:30", "wrong time returned")


if __name__ == "__main__":
    try:
        verify(sys.argv[1], Path(sys.argv[2]), Path(sys.argv[3]))
    except (IndexError, KeyError, OSError, TypeError, ValueError) as error:
        sys.exit(f"M2 ordinary Eval rejected: {error}")
