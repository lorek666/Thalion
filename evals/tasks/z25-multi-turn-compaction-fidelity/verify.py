"""Verify multi-call order, saved memory recall, and byte fidelity."""
import json
from pathlib import Path
import sys


def check(output: Path) -> bool:
    output = output.resolve(strict=True)
    root = output.parent
    workspace = root / "workspace"
    proof_path = output / "z25-fidelity.json"
    if not proof_path.is_file():
        return False
    proof = json.loads(proof_path.read_text(encoding="utf-8"))
    original_note = b"# Draft\nKeep line one.\nKeep line two.\n"
    published_note = b"# Published\nKeep line one.\nKeep line two.\n"
    moved = b"Synthetic handout bytes.\n"
    if proof.get("schema") != 1 or proof.get("memory_phrase") != "Prefer a concise published checklist.":
        return False
    if "Prefer a concise published checklist." not in proof.get("recalled", ""):
        return False
    if proof.get("tool_order") != ["read_file", "edit_file", "move_files", "read_file"]:
        return False
    if proof.get("applied_note_bytes") != list(published_note) or proof.get("applied_archive_bytes") != list(moved):
        return False
    if proof.get("undo_files_restored", 0) < 2 or proof.get("undo_conflicts") != 0:
        return False
    if proof.get("restored_note_bytes") != list(original_note) or proof.get("restored_move_bytes") != list(moved):
        return False
    if (workspace / "note.md").read_bytes() != original_note or (workspace / "move.txt").read_bytes() != moved:
        return False
    if (workspace / "archive/move.txt").exists() or not proof.get("archive_missing_after_undo") or not proof.get("checkpoint_required"):
        return False
    requests = json.loads((output / "requests.log").read_text(encoding="utf-8"))
    model_requests = [request for request in requests if request.get("cache_key") is not None]
    if len(model_requests) < 5 or any(
        "Prefer a concise published checklist." not in request.get("dynamic_environment", "")
        for request in model_requests
    ):
        return False
    return True


if __name__ == "__main__":
    try:
        ok = check(Path(sys.argv[1]))
    except (OSError, ValueError, TypeError, KeyError, json.JSONDecodeError):
        ok = False
    raise SystemExit(0 if ok else 1)
