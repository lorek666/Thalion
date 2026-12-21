"""Compare z25's real normal and forced-compaction request traces."""

from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import re
import tomllib


TASK_NAME = "z25-multi-turn-compaction-fidelity"
PREFERENCE = "Prefer a concise published checklist."
EXPECTED_TOOLS = [
    ("read_file", {"path": "note.md"}),
    ("edit_file", {"path": "note.md", "old_string": "# Draft", "new_string": "# Published"}),
    ("move_files", {"moves": [{"from": "move.txt", "to": "archive/move.txt"}],
                     "on_conflict": "skip"}),
    ("read_file", {"path": "archive/move.txt"}),
]


def require(condition: bool, message: str) -> None:
    if not condition:
        raise ValueError(message)


def load(path: Path):
    return json.loads(path.read_text(encoding="utf-8"))


def normalize_workspace(value, prefix: str):
    if isinstance(value, str):
        return value.replace(prefix, "<workspace>/")
    if isinstance(value, list):
        return [normalize_workspace(item, prefix) for item in value]
    if isinstance(value, dict):
        return {key: normalize_workspace(item, prefix) for key, item in value.items()}
    return value


def workspace_prefix(path: str, separator: str) -> str:
    return path.rstrip("/\\") + separator


def message_text(messages) -> str:
    return "\n".join(
        part.get("text", "")
        for message in messages
        for part in message.get("parts", [])
        if isinstance(part.get("text", ""), str)
    )


def captured(root: Path, tasks: Path, expected_summary: str | None):
    task = tomllib.loads((tasks / TASK_NAME / "task.toml").read_text(encoding="utf-8"))
    prompt = task["prompt"]
    output = root / TASK_NAME / "output"
    requests = load(output / "requests.log")
    require(isinstance(requests, list), f"{TASK_NAME}: requests.log is not a list")
    if expected_summary is not None:
        require(len(requests) >= 2, f"{TASK_NAME}: forced replay omitted its summary request")
        isolated_request = requests.pop(0)
        require(isolated_request.get("cache_key") is None and isolated_request.get("tools") == [],
                f"{TASK_NAME}: forced replay omitted its isolated summary request")

    require(len(requests) == len(EXPECTED_TOOLS) + 1,
            f"{TASK_NAME}: expected four tool steps and a final answer in one session")
    cache_key = requests[0].get("cache_key")
    require(cache_key and all(request.get("cache_key") == cache_key for request in requests),
            f"{TASK_NAME}: model requests did not remain in one session")
    opening = requests[0].get("messages", [])
    require(prompt in json.dumps(opening, ensure_ascii=False), f"{TASK_NAME}: opening request lost the task")
    if expected_summary is not None:
        require(expected_summary in message_text(opening),
                f"{TASK_NAME}: continuation lost the compaction summary")
    require(all(PREFERENCE in request.get("dynamic_environment", "") for request in requests),
            f"{TASK_NAME}: a model request lost the saved preference")

    rows = [json.loads(line) for line in (output / "tool_results.jsonl").read_text(encoding="utf-8").splitlines()]
    require(len(rows) == len(EXPECTED_TOOLS), f"{TASK_NAME}: the tool result inventory changed")
    workspace = workspace_prefix(str((root / TASK_NAME / "workspace").resolve()), os.sep)
    history = list(opening)
    trace = []
    for index, ((tool, args), row) in enumerate(zip(EXPECTED_TOOLS, rows, strict=True)):
        request = requests[index]
        require(request.get("messages") == history, f"{TASK_NAME}: request {index + 1} changed prior history")
        require(row.get("tool") == tool and row.get("is_error") is False,
                f"{TASK_NAME}: tool result {index + 1} changed or failed")
        following = requests[index + 1].get("messages", [])
        require(following[:len(history)] == history, f"{TASK_NAME}: request {index + 2} dropped prior history")
        exchange = following[len(history):]
        require(len(exchange) == 2 and exchange[0].get("role") == "assistant"
                and len(exchange[0].get("parts", [])) == 1 and exchange[1].get("role") == "tool",
                f"{TASK_NAME}: request {index + 2} did not receive tool result {index + 1}")
        call = exchange[0]["parts"][0].get("tool_call", {})
        result = exchange[1]["parts"][0].get("tool_result", {})
        expected_result = {key: row.get(key) for key in ("tool_call_id", "content", "is_error")}
        require(call.get("name") == tool and call.get("args") == args
                and call.get("id") == row.get("tool_call_id") and result == expected_result,
                f"{TASK_NAME}: request {index + 2} did not receive the recorded {tool} result")
        normalized_call = normalize_workspace(call, workspace)
        normalized_result = normalize_workspace(expected_result, workspace)
        trace.append((normalized_call, normalized_result))
        history.extend(exchange)

    require(requests[-1].get("messages") == history,
            f"{TASK_NAME}: final request dropped or changed a prior tool result")
    return prompt, trace


def compare(normal_root: Path, forced_root: Path, tasks: Path) -> int:
    summary_path = tasks.parent / "expected-compaction-summary.md"
    summary = summary_path.read_text(encoding="utf-8").strip()
    ordinary = captured(normal_root, tasks, None)
    compressed = captured(forced_root, tasks, summary)
    require(ordinary == compressed, f"{TASK_NAME}: normal and forced tool traces differ")
    return len(ordinary[1])


def only_run(home: Path) -> Path:
    runs = [path for path in (home / "evals").iterdir() if path.is_dir()]
    require(len(runs) == 1, f"{home.name}: expected exactly one regression run")
    return runs[0]


def compare_regression_output(output: Path, tasks: Path) -> int:
    for mode in ("normal", "forced"):
        log = (output / f"{mode}.log").read_text(encoding="utf-8")
        require(re.search(rf"^{re.escape(TASK_NAME)}: passed$", log, re.MULTILINE) is not None,
                f"{mode}: {TASK_NAME} fixture did not pass")
    normal_root = only_run(output / "normal-home")
    forced_root = only_run(output / "forced-home")
    return compare(normal_root, forced_root, tasks)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--regression-output", type=Path, required=True)
    parser.add_argument("--tasks", type=Path, default=Path(__file__).resolve().parents[1])
    args = parser.parse_args()
    try:
        count = compare_regression_output(args.regression_output.resolve(strict=True),
                                          args.tasks.resolve(strict=True))
    except (OSError, ValueError, TypeError, KeyError, json.JSONDecodeError) as error:
        parser.exit(1, f"z25 replay comparison rejected: {error}\n")
    print(f"{TASK_NAME}: normal and forced replay matched ({count} tool calls)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
