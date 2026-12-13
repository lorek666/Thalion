"""Verify on-demand tool selection and refusal against the measured requests."""
import json
from pathlib import Path
import sys


def check(output):
    def lines(file):
        return [json.loads(line) for line in (output / file).read_text(encoding="utf-8").splitlines()]

    target = "planner__slot_042"
    requests = json.loads((output / "requests.log").read_text(encoding="utf-8"))
    assert len(requests) in (4, 5)
    if len(requests) == 5:
        assert not requests[0]["tools"]
    for step, request in enumerate(requests[-4:]):
        names = [spec["name"] for spec in request["tools"]]
        assert names == sorted(set(names))
        assert {"tool_search", "list_dir"} <= set(names)
        assert [n for n in names if n.startswith("planner__")] == ([] if step < 2 else [target])
    assert requests[-4]["tools"] == requests[-3]["tools"]
    assert requests[-2]["tools"] == requests[-1]["tools"]
    spec, = [s for s in requests[-1]["tools"] if s["name"] == target]
    assert spec["schema"]["required"] == ["topic"] and spec["schema"]["additionalProperties"] is False
    events = lines("events.jsonl")
    assert [e["tool_call_id"] for e in events if e["type"] == "tool_started"] == ["find"]
    decisions = [e for e in events if e["type"] == "permission_decided"]
    assert [(e["tool_call_id"], e["decision"]) for e in decisions] == [
        ("find", "Allow"), ("selected", "AskUser"), ("selected", "Deny")]
    assert decisions[-1]["reason"] == "user_denied"
    hidden, search, selected = lines("tool_results.jsonl")
    assert hidden["is_error"] and hidden["tool_call_id"] == "hidden"
    assert search["tool_call_id"] == "find" and not search["is_error"]
    assert json.loads(search["content"]) == {"tools": [target]}
    assert selected["tool_call_id"] == "selected" and selected["is_error"]


if __name__ == "__main__":
    check(Path(sys.argv[1]))
