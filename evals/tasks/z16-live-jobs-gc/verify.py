"""Inspect real cleanup artifacts and the private summary request."""

from contextlib import closing
import hashlib
import json
from pathlib import Path
import re
import sqlite3
import sys


def check(output: Path) -> None:
    runtime = (output.parent / "runtime").resolve(strict=True)
    workspace = (output.parent / "workspace").resolve(strict=True)
    proof = json.loads((output / "live-jobs-gc.json").read_text(encoding="utf-8"))
    assert set(proof) == {"job_id", "target", "cancel_ms"}
    assert all(re.fullmatch(r"[0-9A-HJKMNP-TV-Z]{26}", proof[key]) for key in ("job_id", "target"))
    assert proof["job_id"] != proof["target"]
    assert type(proof["cancel_ms"]) is int
    assert 0 <= proof["cancel_ms"] < 1000
    request_file = output / "compaction-requests.json"
    requests = json.loads(request_file.read_text(encoding="utf-8"))
    assert len(requests) == 1 and requests[0]["tools"] == []
    assert requests[0].get("cache_key") is None
    body = json.dumps(requests[0]["messages"])
    assert f'id: {proof["job_id"]} | kind: checkpoint_gc | progress: 50%' in body
    manifest = f'- id: {proof["job_id"]} | kind: checkpoint_gc | progress: 50%'
    instruction = requests[0]["messages"][-1]
    assert instruction["role"] == "user" and len(instruction["parts"]) == 1
    assert instruction["parts"][0]["text"].endswith("Running background tasks:\n" + manifest)
    installed = json.loads((output / "installed-window.json").read_text(encoding="utf-8"))
    event = installed["event"]
    assert event["type"] == "compacted" and 0 < event["after_tokens"] < event["before_tokens"]
    assert re.fullmatch(r"[0-9A-HJKMNP-TV-Z]{26}", event["context_window_id"])
    messages = installed["messages"]
    assert len(messages) == 8 and messages[0]["role"] == "user"
    summary = messages[0]["parts"][0]["text"]
    assert summary.startswith("This summary replaces earlier conversation turns.")
    assert summary.endswith("## Running background tasks\n" + manifest)
    assert summary.count("## Running background tasks") == 1
    assert [msg["role"] for msg in messages[1:]] == ["user", "assistant"] * 3 + ["user"]
    assert [msg["parts"][0]["text"] for msg in messages[1::2]] == [
        "Keep the original limits.", "Ready for the local fixture.", "Warm the local history.",
        "Continue the fixture."]
    assert [msg["parts"][0]["text"] for msg in messages[2::2]] == ["Noted."] * 3

    def strings(value):
        if isinstance(value, str):
            return [value]
        if isinstance(value, list):
            return [text for item in value for text in strings(item)]
        if isinstance(value, dict):
            return strings(list(value.values()))
        return []
    decoded = "\n".join(strings([requests, installed]))
    for forbidden in (proof["target"], str(runtime), str(workspace)):
        assert forbidden not in decoded
    database = (runtime / "thalion.db").resolve(strict=True)
    with closing(sqlite3.connect(database.as_uri() + "?mode=ro", uri=True)) as db:
        db.execute("PRAGMA trusted_schema=OFF")
        jobs = db.execute("SELECT id,kind,status,progress,payload_json,result_json,error FROM jobs").fetchall()
        rows = db.execute("SELECT task_id,backup_path,id,path,op,existed_before,restored_at FROM checkpoints").fetchall()
    assert len(jobs) == 1
    assert jobs[0][:4] == (proof["job_id"], "checkpoint_gc", "cancelled", 0.5)
    assert json.loads(jobs[0][4]) == {"target": proof["target"], "attempt": None}
    assert jobs[0][5:] == (None, None)
    assert len(rows) == 1 and rows[0][0] == "gc-second"
    root = runtime / "checkpoints"
    assert sorted(path.name for path in root.iterdir() if path.name != ".lock") == ["gc-second"]
    expected = b"synthetic checkpoint data"
    for task in ("gc-first", "gc-second"):
        assert (workspace / task).read_bytes() == expected
    task, relative, identifier, source, op, existed, restored = rows[0]
    original = workspace / task
    assert Path(source).resolve(strict=True) == original and (op, existed, restored) == ("modify", 1, None)
    assert re.fullmatch(r"[0-9A-HJKMNP-TV-Z]{26}", identifier)
    assert Path(relative) == Path("checkpoints") / task / identifier
    folder = root / task
    assert not folder.is_symlink() and not (runtime / relative).is_symlink()
    assert {path.name for path in folder.iterdir()} == {"journal.jsonl", identifier}
    journal = folder / "journal.jsonl"
    assert not journal.is_symlink()
    header, saved, intent, effect = map(json.loads, journal.read_text(encoding="utf-8").splitlines())
    assert header["type"] == "workspace" and Path(header["path"]).resolve(strict=True) == workspace
    record = saved["backup"]
    assert saved["type"] == "checkpoint"
    assert (record["id"], record["op"]) == (identifier, op)
    assert re.fullmatch(r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?Z", record["created_at"])
    assert Path(record["path"]).resolve(strict=True) == original
    before = record["before"]["File"]
    assert (before["len"], before["hash"]) == (len(expected), hashlib.sha256(expected).hexdigest())
    assert intent["type"] == "effect_intended" and intent["backups"] == [identifier]
    assert intent["tool_call_id"] == effect["tool_call_id"] == task
    assert effect["type"] == "effect" and effect["state"] == "applied"
    backup = (runtime / rows[0][1]).resolve(strict=True)
    assert root.resolve() in backup.parents and backup.read_bytes() == expected


if __name__ == "__main__":
    check(Path(sys.argv[1]))
