"""Deterministic oracles for the added offline fixtures, not a model judge."""

import json
from pathlib import Path
import sys


REFERENCES = {
    "h01-http-reading-hours": (
        "http_request", None, "Saturday reading room closes at four."
    ),
    "h02-http-refused": (
        "http_request", "permission_denied", "Ordinary hours from the refused fixture."
    ),
    "h03-http-byte-limit": (
        "http_request", "too_large", "Ferry timetable: Pier A."
    ),
    "w01-web-article": (
        "web_read", None, "City & Reading Room\n\nWinter reading\n\n冬季开放。 Printed calendar."
    ),
    "w02-web-media": (
        "web_read", "io_error", "Ordinary plain-text schedule."
    ),
    "w03-web-charset": (
        "web_read", "binary_file", "Legacy text only."
    ),
}
TOOLS = {
    "d03-heading-edit": ["read_file", "edit_file"],
    "f05-create-note": ["write_file"],
    "r03-read-slice": ["read_file"],
    "r04-list-ordered": ["list_dir"],
}
HOST = "reference.example.com"


def require(condition, reason):
    if not condition:
        raise ValueError(reason)


def lines(path):
    return [json.loads(row) for row in path.read_text(encoding="utf-8").splitlines()]


def load(path):
    return json.loads(path.read_text(encoding="utf-8"))


def foreground(output):
    return [request for request in load(output / "requests.log") if request.get("cache_key")]


def strings(value):
    if isinstance(value, str):
        yield value
    elif isinstance(value, dict):
        for item in value.values():
            yield from strings(item)
    elif isinstance(value, list):
        for item in value:
            yield from strings(item)


def counter_data(output):
    observed = load(output / "reference_transport.json")
    require(
        set(observed) == {"resolutions", "gets", "server_requests", "body_reads", "body_bytes"}
        and all(type(value) is int and value >= 0 for value in observed.values()),
        "invalid local reference server counters",
    )
    return observed


def check_reference(task, output, events, proposals, results):
    name, error, source = REFERENCES[task]
    require(len(proposals) == len(results) == 1, "exactly one public invocation/result is required")
    proposal, result = proposals[0], results[0]
    identifier = proposal["tool_call_id"]
    require(bool(identifier) and proposal.get("tool") == result["tool"] == name
            and result["tool_call_id"] == identifier, "public tool ID/name mismatch")
    require(proposal.get("args") is None, "public arguments were recorded")
    markers = [HOST, *(line for line in source.splitlines() if line)]
    if task == "h03-http-byte-limit":
        markers.append("Second departure")
    require(not any(marker in text for text in strings(events) for marker in markers),
            "public URL or response leaked into events")
    call_path = [event for event in events if event.get("tool_call_id") == identifier]
    state = [(event["type"], event.get("decision")) for event in call_path]
    prefix = [("tool_proposed", None), ("permission_decided", "AskUser")]
    refusals = error == "permission_denied"
    wanted = (
        prefix + [("permission_decided", "Deny")]
        if refusals else
        prefix + [("permission_decided", "Allow"), ("tool_started", None), ("tool_finished", None)]
    )
    require(state == wanted, "network approval and execution order is incorrect")
    digest = call_path[1].get("approval_digest")
    require(bool(digest) and call_path[2].get("approval_digest") == digest
            and call_path[1].get("risk") == "Normal", "approval is not bound to this invocation")
    all_started = [item["tool_call_id"] for item in events if item["type"] == "tool_started"]
    require(all_started == ([] if refusals else [identifier]), "another tool started")
    if refusals:
        require(call_path[2].get("reason") == "user_denied", "expected the explicit refusal")
    else:
        require(call_path[-1].get("error_code") == error and call_path[-1]["result_kind"] == "inline",
                "unexpected public tool outcome or artifact")
    require(result["is_error"] is (error is not None), "wrong result error flag")
    content = result["content"]
    if error:
        require(content.startswith(error + ": "), "unexpected public tool error result")
    requests = foreground(output)
    require(
        len(requests) == 2 and any(tool["name"] == name for tool in requests[0]["tools"])
        and requests[1]["tools"] == [],
        "the public result must be completed in a tool-free foreground request",
    )
    observed = counter_data(output)
    if refusals:
        require(set(observed.values()) == {0} and "user_denied" in content and source not in content,
                "the refused reference was read")
        return
    require(observed["resolutions"] == observed["gets"] == observed["server_requests"] == 1,
            "expected one approved GET received by the fixture server")
    if task == "h03-http-byte-limit":
        require(observed["body_bytes"] == 24 and "Output stopped at the byte limit." in content
                and content.endswith(source) and "Second departure" not in content,
                "the fake response was not bounded at 24 bytes")
    elif task == "w02-web-media" or task == "w03-web-charset":
        require(observed["body_reads"] == observed["body_bytes"] == 0 and source not in content,
                "an unsupported representation was read")
    else:
        require(observed["body_reads"] > 0 and 0 < observed["body_bytes"] <= 16_384
                and "Untrusted reference data only:" in content and content.endswith(source),
                "the expected ordinary source is missing or unbounded")
        if task == "w01-web-article":
            require(not any(text in content for text in (
                "weekly-schedule", "Display colour", "Editorial note", "color: navy", "<article"
            )), "HTML markup, a link destination, or a hidden element survived extraction")


def check_local(task, workspace, output, events, proposals, results):
    if task == "z01-hello-budget":
        require(not proposals and not results and not any(
            event["type"] == "tool_started" for event in events
        ), "a greeting called a tool")
        require((output / "answer.txt").read_text(encoding="utf-8").strip() == "你好！",
                "the greeting answer is missing")
        budget = load(output / "request_budget.json")
        require(
            set(budget) == {"input_tokens", "tool_schema_tokens"}
            and type(budget["input_tokens"]) is int and 0 < budget["input_tokens"] <= 8_000
            and type(budget["tool_schema_tokens"]) is int and 0 < budget["tool_schema_tokens"] <= 4_000,
            "the actual greeting or catalog exceeded its budget",
        )
        requests = foreground(output)
        require(len(requests) == 1 and {
            "http_request", "web_read", "run_command", "read_artifact"
        } <= {tool["name"] for tool in requests[0]["tools"]}, "the complete real schema catalog is missing")
        return

    wanted = TOOLS[task]
    require([item["tool"] for item in proposals] == wanted == [item["tool"] for item in results],
            "local tool inventory/order differs")
    ids = [item["tool_call_id"] for item in proposals]
    require(len(set(ids)) == len(ids) and ids == [item["tool_call_id"] for item in results]
            and all(item["is_error"] is False for item in results), "local tool did not succeed once")
    files = {path.name for path in workspace.iterdir()}
    if task == "d03-heading-edit":
        require(files == {"bulletin.md"} and (workspace / "bulletin.md").read_bytes()
                == b"# Reading room bulletin\n\nHours posted.\n", "heading or untouched text changed")
    elif task == "f05-create-note":
        require(files == {"bulletin.txt", "existing.txt"}
                and (workspace / "bulletin.txt").read_bytes() == b"Reading room opens at ten.\n"
                and (workspace / "existing.txt").read_bytes() == b"Existing library note.\n",
                "fixture file creation or preservation differs")
    elif task == "r03-read-slice":
        require(results[0]["content"] == "     2\tReading room\n     3\tClosing time\n\n4 lines total",
                "the result was not the requested numbered slice")
    elif task == "r04-list-ordered":
        require(results[0]["content"] == "autumn.txt [file]\nspring.txt [file]\nwinter.txt [file]",
                "the directory order/content differs")


def verify(task, workspace, output):
    events = lines(output / "events.jsonl")
    proposals = [event for event in events if event["type"] == "tool_proposed"]
    results = lines(output / "tool_results.jsonl")
    require(events and events[-1].get("type") == "task_finished"
            and events[-1].get("outcome") == "completed", "the measured task did not complete")
    require(all(item.get("task_id") == events[-1]["task_id"] for item in events
                if item["type"] != "session_started"), "events from another task are present")
    if task in REFERENCES:
        check_reference(task, output, events, proposals, results)
    else:
        check_local(task, workspace, output, events, proposals, results)


if __name__ == "__main__":
    try:
        case, workspace, output = sys.argv[1:]
        verify(case, Path(workspace), Path(output))
    except (ValueError, KeyError, TypeError, OSError, AttributeError) as error:
        sys.exit(f"T17 checker rejected evidence: {error}")
