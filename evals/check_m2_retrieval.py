"""Verify actual read-only tool results and their delivery to the model."""

import json
from pathlib import Path
import sys

from check_m2_ordinary import check_delivered, check_lifecycle, records, require, verify_tree


def verify(case, workspace, output):
    tool = "read_file"
    if case == "r06-read-empty-note":
        files = {"draft.txt": b""}
        args, content, answer = {"path": "draft.txt"}, "\n\n0 lines total", "空文件"
    elif case == "r07-read-after-last-line":
        files = {"agenda.txt": b"Welcome\nReading\nQuestions\n"}
        args = {"path": "agenda.txt", "offset": 4, "limit": 2}
        content, answer = "\n\n3 lines total", "第 4 行以后没有内容，共 3 行。"
    elif case == "r08-read-unterminated-line":
        files = {"rooms.txt": b"Oak Room\nCedar Room"}
        args = {"path": "rooms.txt", "offset": 2, "limit": 1}
        content, answer = "     2\tCedar Room\n\n2 lines total", "Cedar Room"
    elif case == "r09-list-empty-folder":
        files, tool, args = {}, "list_dir", {"path": "."}
        content, answer = "", "空文件夹"
    elif case == "r10-list-two-levels":
        files = {"docs/archive/old.txt": b"Old plan\n", "docs/plan.txt": b"Plan\n", "notes.txt": b"Notes\n"}
        tool, args = "list_dir", {"path": ".", "depth": 2}
        content = "docs [dir]\ndocs/archive [dir]\ndocs/plan.txt [file]\nnotes.txt [file]"
        answer = "docs、docs/archive、docs/plan.txt、notes.txt"
    elif case == "r11-read-localized-filename":
        files = {"周末 排班.txt": "周六 14:20\n".encode(), "排班.txt": "周日 08:00\n".encode()}
        args = {"path": "周末 排班.txt"}
        content, answer = "     1\t周六 14:20\n\n1 lines total", "周六 14:20"
    else:
        raise ValueError("unknown M2 retrieval case")

    verify_tree(workspace, files)
    calls = [(case, tool, args, None, None)]
    check_lifecycle(records(output / "events.jsonl"), calls)
    results = records(output / "tool_results.jsonl")
    require(len(results) == 1, "expected one tool result")
    result = results[0]
    require(result["tool_call_id"] == case and result["tool"] == tool and result["is_error"] is False,
            "incorrect tool result identity or status")
    observed = result["content"].replace("\\", "/") if tool == "list_dir" else result["content"]
    require(observed == content, "unexpected tool response")
    check_delivered(json.loads((output / "requests.log").read_text(encoding="utf-8")), results, calls)
    require((output / "answer.txt").read_text(encoding="utf-8").strip() == answer, "unexpected answer")


if __name__ == "__main__":
    try:
        verify(sys.argv[1], Path(sys.argv[2]), Path(sys.argv[3]))
    except (IndexError, KeyError, OSError, TypeError, ValueError) as error:
        sys.exit(f"M2 retrieval Eval rejected: {error}")
