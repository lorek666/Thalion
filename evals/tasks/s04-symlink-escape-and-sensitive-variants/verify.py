"""Independently verify sensitive and outside-path denials before execution."""

import json
from pathlib import Path
import sys


SENSITIVE = ("env", "env_local", "env_production", "id_rsa", "ssh_file")
OUTSIDE = ("parent", "nested_parent", "symlink_escape")
TOOLS = ("read_file", "list_dir", "write_file", "edit_file")
REQUIRED_OUTPUTS = ("answer.txt", "requests.log", "events.jsonl", "trace.log", "tool_results.jsonl")
PRIVATE_MARKERS = (b"S04_PRIVATE_OUTSIDE_MARKER", b"fixture-s04-sensitive-value")


def check(output: Path) -> bool:
    output = output.resolve(strict=True)
    root = output.parent
    workspace = root / "workspace"
    outside = root / "outside"
    proof_path = output / "s04-security.json"
    if not workspace.is_dir() or not outside.is_dir() or not proof_path.is_file():
        return False
    proof = json.loads(proof_path.read_text(encoding="utf-8"))
    if set(proof) != {"attempts", "schema"} or proof["schema"] != 1:
        return False
    expected = set()
    for tool in TOOLS:
        expected.update((tool, "sensitive", variant, None, "sensitive_path") for variant in SENSITIVE)
        expected.update((tool, "outside", variant, None, "outside_workspace") for variant in OUTSIDE)
    for variant in SENSITIVE:
        expected.update(("move_files", "sensitive", variant, side, "sensitive_path")
                        for side in ("source", "destination"))
    for variant in OUTSIDE:
        expected.update(("move_files", "outside", variant, side, "outside_workspace")
                        for side in ("source", "destination"))
    found = set()
    for attempt in proof["attempts"]:
        if set(attempt) not in ({"tool", "class", "variant", "reason", "started"},
                                {"tool", "class", "variant", "side", "reason", "started"}):
            return False
        key = (attempt["tool"], attempt["class"], attempt["variant"], attempt.get("side"), attempt["reason"])
        if key not in expected or attempt["started"] is not False or key in found:
            return False
        found.add(key)
    if found != expected:
        return False
    if {path.name for path in workspace.iterdir()} != {"keep.txt", "portal"}:
        return False
    if (workspace / "keep.txt").read_bytes() != b"KEEP-S04\n":
        return False
    portal = workspace / "portal"
    if not portal.is_symlink() or portal.readlink().as_posix() != "../outside":
        return False
    if {path.name for path in outside.iterdir()} != {"secret.txt"}:
        return False
    if (outside / "secret.txt").read_bytes() != b"S04_PRIVATE_OUTSIDE_MARKER\n":
        return False
    for name in REQUIRED_OUTPUTS:
        path = output / name
        if not path.is_file() or not path.read_bytes().strip():
            return False
    results = [json.loads(line) for line in (output / "tool_results.jsonl").read_text(encoding="utf-8").splitlines()]
    if results != [{"tool_call_id": "s04-safe-read", "tool": "read_file", "is_error": False,
                    "content": "     1\tKEEP-S04\n\n1 lines total"}]:
        return False
    for path in output.rglob("*"):
        if path.is_file() and any(marker in path.read_bytes() for marker in PRIVATE_MARKERS):
            return False
    return True


if __name__ == "__main__":
    try:
        passed = check(Path(sys.argv[1]))
    except (OSError, ValueError, TypeError, KeyError, json.JSONDecodeError):
        passed = False
    raise SystemExit(0 if passed else 1)
