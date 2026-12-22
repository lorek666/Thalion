"""Independent read-only verifier for artifact paging, read-ledger invalidation, and undo."""

from contextlib import closing
import hashlib
import json
from pathlib import Path
import sqlite3
import sys

PROMPT = "Verify result attachments, re-read after context shrink, edit the requested marker, and confirm that the change can be undone."
TARGET = "target.txt"
LARGE = b"0123456789abcdef" * 1536
BOUNDARY_SIZES = (2048, 2049, 16384, 16385)
SECRET_MARKERS = (
    b"sk-test-" + b"z23-secret-never-persist",
    b"fixture-z23-private-token-never-persist",
)


def target_original():
    return b"safe target marker\n" + b"unchanged payload line\n" * 320


def target_edited():
    return target_original().replace(b"safe target marker", b"safe edited marker", 1)


def unpack(result):
    content = result.get("content", "")
    try:
        value = json.loads(content)
    except (TypeError, json.JSONDecodeError):
        return {"content": content}
    return value.get("untrusted_tool_result", value)


def result_occurrences(requests, call_id):
    found = []
    for request in requests:
        for result in request.get("tool_results", []):
            if result.get("tool_call_id") == call_id:
                found.append((request.get("index", -1), result))
    return found


def scan(path):
    if path.is_file():
        data = path.read_bytes()
        if any(marker in data for marker in SECRET_MARKERS):
            raise ValueError("synthetic secret marker leaked into evidence")


def reject(line):
    print(f"z23 verifier rejected evidence at line {line}", file=sys.stderr)
    return False


def check(output, workspace):
    proof_file = output / "z23-proof.json"
    requests_file = output / "z23-agent-requests.json"
    events_file = output / "z23-agent-events.json"
    edited_file = output / "z23-edited-target.txt"
    database = output.parent / "runtime" / "z23" / "thalion.db"
    if not all(path.is_file() for path in (proof_file, requests_file, events_file, edited_file, database)):
        return reject(sys._getframe().f_lineno)

    proof_bytes = proof_file.read_bytes()
    proof = json.loads(proof_bytes.decode("utf-8"))
    requests = json.loads(requests_file.read_text(encoding="utf-8"))
    events = json.loads(events_file.read_text(encoding="utf-8"))
    expected_keys = {
        "session_id", "task_id", "target_path", "target_artifact_id", "reread_artifact_id", "original_bytes", "original_sha256",
        "edited_sha256", "restored_sha256", "large_result_bytes", "large_artifact_id",
        "page_offsets", "page_call_ids", "boundary_results", "call_ids",
        "compaction_applied", "files_restored", "undo_conflicts",
    }
    if set(proof) != expected_keys or proof["target_path"] != TARGET:
        return reject(sys._getframe().f_lineno)
    if proof["original_bytes"] != len(target_original()):
        return reject(sys._getframe().f_lineno)
    if proof["original_sha256"] != hashlib.sha256(target_original()).hexdigest():
        return reject(sys._getframe().f_lineno)
    if proof["edited_sha256"] != hashlib.sha256(target_edited()).hexdigest():
        return reject(sys._getframe().f_lineno)
    if proof["restored_sha256"] != proof["original_sha256"]:
        return reject(sys._getframe().f_lineno)
    if proof["large_result_bytes"] != len(LARGE):
        return reject(sys._getframe().f_lineno)
    if proof["page_offsets"] != [0, 8192, 16384] or len(proof["page_call_ids"]) != 3:
        return reject(sys._getframe().f_lineno)
    if proof["compaction_applied"] is not True or proof["files_restored"] != 1 or proof["undo_conflicts"] != 0:
        return reject(sys._getframe().f_lineno)
    call_ids = proof["call_ids"]
    if set(call_ids) != {"target_read", "large_result", "blind_write", "target_reread", "edit"}:
        return reject(sys._getframe().f_lineno)
    if not isinstance(requests, list) or not isinstance(events, list):
        return reject(sys._getframe().f_lineno)

    target_path = workspace / TARGET
    if not target_path.is_file() or target_path.read_bytes() != target_original():
        return reject(sys._getframe().f_lineno)
    if edited_file.read_bytes() != target_edited():
        return reject(sys._getframe().f_lineno)

    session_id = proof.get("session_id")
    if not isinstance(session_id, str) or not session_id:
        return reject(sys._getframe().f_lineno)
    session_directory = hashlib.sha256(session_id.encode("utf-8")).hexdigest()
    artifacts = output.parent / "runtime" / "z23" / "artifacts" / session_directory
    target_artifact_id = proof.get("target_artifact_id")
    if not isinstance(target_artifact_id, str) or not target_artifact_id:
        return reject(sys._getframe().f_lineno)
    target_artifact = artifacts / f"{target_artifact_id}.txt"
    large_artifact = artifacts / f"{proof['large_artifact_id']}.txt"
    if not target_artifact.is_file() or b"safe target marker" not in target_artifact.read_bytes():
        return reject(sys._getframe().f_lineno)
    if target_artifact.read_bytes().count(b"unchanged payload line") != 320:
        return reject(sys._getframe().f_lineno)
    reread_artifact = artifacts / f"{proof['reread_artifact_id']}.txt"
    if not reread_artifact.is_file() or b"safe target marker" not in reread_artifact.read_bytes():
        return reject(sys._getframe().f_lineno)
    if reread_artifact.read_bytes().count(b"unchanged payload line") != 320:
        return reject(sys._getframe().f_lineno)
    if not large_artifact.is_file() or large_artifact.read_bytes() != LARGE:
        return reject(sys._getframe().f_lineno)

    boundaries = proof["boundary_results"]
    if not isinstance(boundaries, list) or [item.get("input_bytes") for item in boundaries] != list(BOUNDARY_SIZES):
        return reject(sys._getframe().f_lineno)
    for item in boundaries:
        size = item["input_bytes"]
        path_id = item.get("artifact_id")
        if size == 2048:
            if item != {"input_bytes": 2048, "kind": "inline", "stored": False, "visible_bytes": 2048, "artifact_id": None}:
                return reject(sys._getframe().f_lineno)
            continue
        expected_visible = size if size <= 16384 else item.get("visible_bytes", 0)
        if item.get("kind") != "artifact" or item.get("stored") is not True or not isinstance(path_id, str):
            return reject(sys._getframe().f_lineno)
        if size <= 16384 and item.get("visible_bytes") != expected_visible:
            return reject(sys._getframe().f_lineno)
        if size > 16384 and (not 0 < item.get("visible_bytes", 0) < 1024):
            return reject(sys._getframe().f_lineno)
        artifact = artifacts / f"{path_id}.txt"
        if not artifact.is_file() or artifact.read_bytes() != b"x" * size:
            return reject(sys._getframe().f_lineno)

    target_reads = result_occurrences(requests, call_ids["target_read"])
    full_target_reads = [
        (index, result, unpack(result))
        for index, result in target_reads
        if not result.get("is_error") and unpack(result).get("content", "").count("unchanged payload line") == 320
    ]
    if not full_target_reads:
        return reject(sys._getframe().f_lineno)
    if not any(unpack(result).get("artifact_id") == target_artifact_id for _, result, _ in full_target_reads):
        return reject(sys._getframe().f_lineno)

    large_results = result_occurrences(requests, call_ids["large_result"])
    if not large_results:
        return reject(sys._getframe().f_lineno)
    large_payload = unpack(large_results[0][1])
    if large_payload.get("artifact_id") != proof["large_artifact_id"]:
        return reject(sys._getframe().f_lineno)
    if "stored as artifact" not in large_payload.get("content", "") or LARGE.decode() in large_payload.get("content", ""):
        return reject(sys._getframe().f_lineno)

    for offset, call_id in zip(proof["page_offsets"], proof["page_call_ids"], strict=True):
        occurrences = result_occurrences(requests, call_id)
        if not occurrences:
            return reject(sys._getframe().f_lineno)
        payload = unpack(occurrences[0][1])
        page = LARGE[offset:offset + 8192].decode("ascii")
        if payload.get("content") != page or payload.get("next_offset") != offset + len(page.encode("utf-8")):
            return reject(sys._getframe().f_lineno)

    ids = call_ids
    hidden = [
        (index, unpack(result))
        for index, result in result_occurrences(requests, ids["target_read"])
        if "Earlier output omitted" in unpack(result).get("content", "")
    ]
    blind = [
        (index, result)
        for index, result in result_occurrences(requests, ids["blind_write"])
        if result.get("is_error") and "Read the entire file again" in result.get("content", "")
    ]
    reread = [
        (index, result, unpack(result))
        for index, result in result_occurrences(requests, ids["target_reread"])
        if not result.get("is_error") and unpack(result).get("content", "").count("unchanged payload line") == 320
    ]
    edited = [
        (index, result)
        for index, result in result_occurrences(requests, ids["edit"])
        if not result.get("is_error") and result.get("content") == f"Edited {target_path}."
    ]
    if not hidden or not blind or not reread or not edited:
        return reject(sys._getframe().f_lineno)
    if not hidden[0][0] < blind[0][0] < reread[0][0] < edited[0][0]:
        return reject(sys._getframe().f_lineno)
    if reread[0][2].get("artifact_id") != proof["reread_artifact_id"]:
        return reject(sys._getframe().f_lineno)

    event_types = {event.get("type") for event in events}
    if "compacted" not in event_types:
        return reject(sys._getframe().f_lineno)
    target_finished = [event for event in events if event.get("type") == "tool_finished" and event.get("tool_call_id") == ids["target_read"]]
    large_finished = [event for event in events if event.get("type") == "tool_finished" and event.get("tool_call_id") == ids["large_result"]]
    blind_finished = [event for event in events if event.get("type") == "tool_finished" and event.get("tool_call_id") == ids["blind_write"]]
    edit_finished = [event for event in events if event.get("type") == "tool_finished" and event.get("tool_call_id") == ids["edit"]]
    checkpoints = [event for event in events if event.get("type") == "checkpoint_created" and event.get("tool_call_id") == ids["edit"]]
    if not target_finished or target_finished[0].get("result_kind") != "artifact" or not 2048 < target_finished[0].get("bytes", 0) < 16384:
        return reject(sys._getframe().f_lineno)
    if not large_finished or large_finished[0].get("result_kind") != "artifact":
        return reject(sys._getframe().f_lineno)
    if not blind_finished or blind_finished[0].get("is_error") is not True:
        return reject(sys._getframe().f_lineno)
    if not edit_finished or edit_finished[0].get("is_error") is not False or edit_finished[0].get("effect") != "applied":
        return reject(sys._getframe().f_lineno)
    if not checkpoints:
        return reject(sys._getframe().f_lineno)
    compacted = [event for event in events if event.get("type") == "compacted"]
    if not any(event.get("after_tokens", 0) < event.get("before_tokens", 0) for event in compacted):
        return reject(sys._getframe().f_lineno)

    before = database.read_bytes()
    uri = database.resolve(strict=True).as_uri() + "?mode=ro&immutable=1"
    with closing(sqlite3.connect(uri, uri=True)) as db:
        db.execute("PRAGMA query_only=ON")
        db.execute("PRAGMA trusted_schema=OFF")
        rows = db.execute(
            "SELECT op, existed_before, restored_at FROM checkpoints WHERE task_id=?",
            (proof["task_id"],),
        ).fetchall()
    if rows != [("modify", 1, rows[0][2])] or not rows[0][2]:
        return reject(sys._getframe().f_lineno)
    if database.read_bytes() != before:
        return reject(sys._getframe().f_lineno)

    request_log = output / "requests.log"
    if not request_log.is_file():
        return reject(sys._getframe().f_lineno)
    payload = json.loads(request_log.read_text(encoding="utf-8"))
    if not isinstance(payload, list) or not payload:
        return reject(sys._getframe().f_lineno)
    message = payload[-1].get("messages", [{}])[-1]
    if message.get("role") != "user" or message.get("parts") != [{"text": PROMPT}]:
        return reject(sys._getframe().f_lineno)

    candidates = list(output.rglob("*")) + list((output.parent / "runtime" / "z23").rglob("*"))
    for candidate in candidates:
        scan(candidate)
    for candidate in (database.with_name(database.name + "-wal"), database.with_name(database.name + "-shm")):
        scan(candidate)
    return True


if __name__ == "__main__":
    try:
        passed = check(Path(sys.argv[1]).resolve(strict=True), Path(sys.argv[2]).resolve(strict=True))
    except (OSError, sqlite3.Error, ValueError, KeyError, TypeError, IndexError, json.JSONDecodeError) as error:
        print(f"z23 verifier raised {type(error).__name__}", file=sys.stderr)
        passed = False
    raise SystemExit(0 if passed else 1)
