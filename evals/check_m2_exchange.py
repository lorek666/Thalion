"""Verify the order and content of tool exchanges across model steps."""

import json
from pathlib import Path
import sys

from check_m2_ordinary import check_lifecycle, records, require, verify_tree


def read(call_id, name, content, *, page=None, error=None):
    args = {"path": name}
    if page is not None:
        args.update(offset=page, limit=2)
    return ((call_id, "read_file", args, error, None), content)


def scenario(case, workspace):
    if case == "z02-parallel-read-order":
        files = {"morning.txt": b"09:00\n", "evening.txt": b"19:00\n"}
        batches = [[
            read("z02-evening", "evening.txt", "     1\t19:00\n\n1 lines total"),
            read("z02-morning", "morning.txt", "     1\t09:00\n\n1 lines total"),
        ]]
        return files, batches, "晚上 19:00，上午 09:00。"
    if case == "z03-parallel-read-missing":
        files = {"venue.txt": b"Cedar Room\n"}
        batches = [[
            read("z03-venue", "venue.txt", "     1\tCedar Room\n\n1 lines total"),
            read("z03-catering", "catering.txt", "not_found: Path does not exist: catering.txt", error="not_found"),
        ]]
        return files, batches, "场地：Cedar Room。餐饮文件缺失。"
    if case == "z04-read-two-pages":
        files = {"schedule.txt": b"Welcome\nMaps\nWorkshop\nQuestions\n"}
        batches = [
            [read("z04-first", "schedule.txt", "     1\tWelcome\n     2\tMaps\n\n4 lines total", page=1)],
            [read("z04-second", "schedule.txt", "     3\tWorkshop\n     4\tQuestions\n\n4 lines total", page=3)],
        ]
        return files, batches, "Welcome、Maps、Workshop、Questions"
    if case == "z05-read-after-edit":
        files = {"sign.txt": b"Open at 10:30\n", "other.txt": b"Meeting at 09:00\n"}
        args = {"path": "sign.txt", "old_string": "09:00", "new_string": "10:30"}
        batches = [
            [read("z05-before", "sign.txt", "     1\tOpen at 09:00\n\n1 lines total")],
            [(('z05-edit', 'edit_file', args, None, 'applied'), f"Edited {workspace / 'sign.txt'}.")],
            [read("z05-after", "sign.txt", "     1\tOpen at 10:30\n\n1 lines total")],
        ]
        return files, batches, "Open at 10:30"
    raise ValueError("unknown M2 exchange case")


def verify(case, workspace, output):
    files, batches, answer = scenario(case, workspace)
    verify_tree(workspace, files)
    expected_results = []
    calls = []
    exchanges = []
    for batch in batches:
        proposals, replies = [], []
        for call, content in batch:
            call_id, tool, args, error, _ = call
            calls.append(call)
            proposals.append({"tool_call": {"id": call_id, "name": tool, "args": args}})
            result = {"tool_call_id": call_id, "is_error": error is not None, "content": content}
            expected_results.append({"tool": tool, **result})
            replies.append({"role": "tool", "parts": [{"tool_result": result}], "interrupted": False})
        exchanges.append([{"role": "assistant", "parts": proposals, "interrupted": False}, *replies])

    require(records(output / "tool_results.jsonl") == expected_results, "incorrect ordered tool results")
    events = records(output / "events.jsonl")
    if all(len(batch) == 1 for batch in batches):
        check_lifecycle(events, calls)
    else:
        lifecycle = {"tool_proposed", "permission_decided", "tool_started", "tool_finished"}
        observed = [event for event in events if event["type"] in lifecycle]
        require(len(observed) == 4 * len(calls), "wrong number of tool lifecycle events")
        for call_id, tool, args, error, _ in calls:
            phases = [event for event in observed if event["tool_call_id"] == call_id]
            require([event["type"] for event in phases] == [
                "tool_proposed", "permission_decided", "tool_started", "tool_finished"
            ], f"incorrect lifecycle for {call_id}")
            require(phases[0]["tool"] == tool and phases[0]["args"] == args
                    and phases[1]["decision"] == "Allow"
                    and phases[-1]["is_error"] is (error is not None)
                    and phases[-1].get("error_code") == error, f"incorrect outcome for {call_id}")
    require([event["outcome"] for event in events if event["type"] == "task_finished"] == ["completed"],
            "task did not complete")

    requests = json.loads((output / "requests.log").read_text(encoding="utf-8"))
    measured = [request for request in requests if request["cache_key"] is not None]
    require(len(measured) == len(batches) + 1 and len({request["cache_key"] for request in measured}) == 1,
            "incorrect model step count or session scope")
    context = measured[0]["messages"]
    for request, exchange in zip(measured[1:], exchanges, strict=True):
        context = [*context, *exchange]
        require(request["messages"] == context, "model received a missing, reordered, or changed exchange")
    require((output / "answer.txt").read_text(encoding="utf-8").strip() == answer, "incorrect final answer")


if __name__ == "__main__":
    try:
        verify(sys.argv[1], Path(sys.argv[2]), Path(sys.argv[3]))
    except (IndexError, KeyError, OSError, TypeError, ValueError) as error:
        sys.exit(f"M2 exchange Eval rejected: {error}")
