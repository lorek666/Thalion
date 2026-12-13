"""Check the actual request after reopening an edited, confirmed memory."""

import json
from pathlib import Path
import sys


def check(output):
    requests = json.loads((output / "requests.log").read_text(encoding="utf-8"))
    chat = requests[-1]
    environment = chat.get("dynamic_environment", "")
    assert environment.count("<memory>") == 1 and environment.endswith("</memory>")
    assert environment.count('"Use blue report folders."') == 1
    assert "orange report folders" not in environment and "piano practice" not in environment
    for request in requests:
        assert "<memory>" not in request["system"]
        assert "<memory>" not in json.dumps(request["messages"])
    for request in requests[:-1]:
        assert "<memory>" not in request.get("dynamic_environment", "")
    assert (output / "answer.txt").read_text(encoding="utf-8").strip() == "Use the confirmed preference."


if __name__ == "__main__":
    check(Path(sys.argv[1]))
