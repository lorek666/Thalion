"""Verify local preference handling and the actual foreground request."""

import json
from pathlib import Path
import sys


def check(output):
    proof = json.loads((output / "memory.json").read_text(encoding="utf-8"))
    assert proof == {"active": 1, "other_workspace": "", "unrelated": "", "after_delete": ""}
    requests = json.loads((output / "requests.log").read_text(encoding="utf-8"))
    assert requests
    reference = "Use teal calendar headings."
    for request in requests:
        prefix = json.dumps([request["system"], request["messages"], request["tools"]])
        assert reference not in prefix and "<memory>" not in prefix
    for request in requests[:-1]:
        assert "<memory>" not in request.get("dynamic_environment", "")
    environment = requests[-1]["dynamic_environment"]
    assert environment.count("<memory>") == 1 and environment.endswith("</memory>")
    assert environment.count(f'"{reference}" (workspace)') == 1
    assert "synthetic-example" not in json.dumps(requests)
    assert "Remember:" not in json.dumps(requests)


if __name__ == "__main__":
    check(Path(sys.argv[1]))
