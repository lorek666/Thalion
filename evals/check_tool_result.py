"""Verify that a scripted Eval tool call returned the required result."""

import json
import os
from pathlib import Path
import sys


def verify(tool_call_id, tool_name, result_kind, *markers):
    output = Path(os.environ["EVAL_OUT"])
    if os.name == "nt":
        import subprocess
        output = Path(subprocess.check_output(["cygpath", "-w", str(output)], text=True).strip())
    records = [
        json.loads(line)
        for line in (output / "tool_results.jsonl").read_text(encoding="utf-8").splitlines()
        if line.strip()
    ]
    matches = [record for record in records if record.get("tool_call_id") == tool_call_id]
    if len(matches) != 1:
        raise ValueError(f"expected one result for {tool_call_id}")
    result = matches[0]
    if result.get("tool") != tool_name or result.get("is_error") is not False:
        raise ValueError(f"{tool_call_id} did not return a successful {tool_name} result")
    content = result.get("content")
    if not isinstance(content, str) or not content.strip():
        raise ValueError(f"{tool_call_id} returned no content")
    if result_kind == "command" and not content.startswith("exit_code: 0\n"):
        raise ValueError(f"{tool_call_id} command did not exit successfully")
    for marker in markers:
        if marker not in content:
            raise ValueError(f"{tool_call_id} result is missing {marker!r}")


if __name__ == "__main__":
    try:
        verify(*sys.argv[1:])
    except (KeyError, OSError, TypeError, ValueError) as error:
        sys.exit(f"tool result check failed: {error}")
