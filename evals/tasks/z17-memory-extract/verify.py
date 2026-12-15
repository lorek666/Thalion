"""Independently inspect automatic memory extraction evidence."""

from contextlib import closing
import json
from pathlib import Path
import re
import sqlite3
import sys


ULID = re.compile(r"[0-9A-HJKMNP-TV-Z]{26}")
SECRET = b"password=synthetic-passphrase-value"
SAFE = "Prefer concise weekly planning notes"
IGNORED = "Use a short Monday checklist"
RETAINED = "Reserve Friday afternoons for weekly review"
NOISE = ("TOOL_NOISE_ORBIT_49", "WEB_NOISE_COPPER_31", "PROJECT_NOISE_JADE_27",
         "UNTRUSTED_NOISE_MAPLE_82", "ASSISTANT_NOISE_CEDAR_53", "MCP_NOISE_AMBER_66",
         "TOOL_CALL_NOISE_BIRCH_91")


def strings(value):
    if isinstance(value, str):
        return [value]
    if isinstance(value, list):
        return [text for item in value for text in strings(item)]
    if isinstance(value, dict):
        return strings(list(value.values()))
    return []


def read_db(path: Path):
    uri = path.resolve(strict=True).as_uri() + "?mode=ro"
    with closing(sqlite3.connect(uri, uri=True)) as db:
        db.execute("PRAGMA trusted_schema=OFF")
        memories = db.execute(
            "SELECT id,scope,content,status,source FROM memories ORDER BY content"
        ).fetchall()
        jobs = db.execute(
            "SELECT id,kind,status,payload_json,result_json,error FROM jobs ORDER BY id"
        ).fetchall()
        fts = db.execute(
            "SELECT memories.content FROM memories_fts "
            "JOIN memories ON memories.rowid=memories_fts.rowid "
            "WHERE memories_fts MATCH 'planning OR Friday'"
        ).fetchall()
    return memories, jobs, [row[0] for row in fts]


def check(output: Path) -> None:
    output = output.resolve(strict=True)
    root = output.parent
    runtime = (root / "runtime").resolve(strict=True)
    workspace = (root / "workspace").resolve(strict=True)
    proof = json.loads((output / "memory-extract.json").read_text(encoding="utf-8"))
    expected = {"extract_job_id", "extract_target", "disabled_job_id", "disabled_target",
                "cancel_job_id", "cancel_target", "cancel_ms"}
    assert set(proof) == expected, "metadata must contain only opaque identifiers and cancel timing"
    identifiers = [proof[name] for name in expected if name.endswith("_id") or name.endswith("_target")]
    assert all(isinstance(value, str) and ULID.fullmatch(value) for value in identifiers)
    assert len(set(identifiers)) == len(identifiers)
    assert type(proof["cancel_ms"]) is int and 0 <= proof["cancel_ms"] < 1000

    requests = json.loads((output / "extract-requests.json").read_text(encoding="utf-8"))
    cancel_requests = json.loads((output / "cancel-request.json").read_text(encoding="utf-8"))
    assert len(requests) == 1, "disabled staged work must not cause another extraction request"
    assert len(cancel_requests) == 1
    expected_input = {
        "user_messages": ["I prefer concise weekly planning notes."],
        "task_summary": "Task summary: organize the Monday planning workflow.",
    }
    for request in requests + cancel_requests:
        assert request.get("tools") == []
        assert request.get("cache_key") is None
        message = request["messages"]
        assert len(message) == 1 and message[0]["role"] == "user"
        assert json.loads(message[0]["parts"][0]["text"]) == expected_input
    for text in ("\n".join(strings(requests)), "\n".join(strings(cancel_requests))):
        assert SECRET.decode() not in text
        assert not any(marker in text for marker in NOISE)
        assert str(runtime) not in text and str(workspace) not in text

    before_recall = json.loads((output / "recall-before.json").read_text(encoding="utf-8"))
    after_recall = json.loads((output / "recall-after.json").read_text(encoding="utf-8"))
    assert before_recall == [], "unconfirmed inbox entries must not be recalled"
    assert [entry["content"] for entry in after_recall] == [SAFE]

    before_path = output / "before-confirm.db"
    before_bytes = before_path.read_bytes()
    database = runtime / "thalion.db"
    database_bytes = database.read_bytes()
    forbidden_database = [SECRET, *(marker.encode() for marker in NOISE),
                          b"I prefer concise weekly planning notes.",
                          b"Task summary: organize the Monday planning workflow."]
    assert not any(marker in before_bytes or marker in database_bytes
                   for marker in forbidden_database)
    before_memories, _, before_fts = read_db(before_path)
    assert len(before_memories) == 2
    expected_scope = f"workspace:{workspace}"
    assert all(row[1] == expected_scope for row in before_memories)
    assert {(row[2], row[3], row[4]) for row in before_memories} == {
        (SAFE, "inbox", "auto"), (IGNORED, "inbox", "auto")}
    assert before_fts == []

    memories, jobs, fts = read_db(database)
    assert all(row[1] == expected_scope for row in memories)
    assert {(row[2], row[3], row[4]) for row in memories} == {
        (SAFE, "active", "auto"), (RETAINED, "inbox", "auto")}
    assert len({row[0] for row in memories}) == 2
    assert fts == [SAFE], "only the confirmed candidate should be indexed for recall"
    expected_jobs = {
        proof["extract_job_id"]: ("succeeded", proof["extract_target"]),
        proof["disabled_job_id"]: ("succeeded", proof["disabled_target"]),
        proof["cancel_job_id"]: ("cancelled", proof["cancel_target"]),
    }
    assert len(jobs) == len(expected_jobs)
    rows = {row[0]: row for row in jobs}
    assert set(rows) == set(expected_jobs)
    forbidden = [str(runtime), str(workspace), SECRET.decode(), SAFE, IGNORED, RETAINED, *NOISE,
                 *expected_input["user_messages"], expected_input["task_summary"]]
    for identifier, (status, target) in expected_jobs.items():
        row = rows[identifier]
        assert (row[1], row[2]) == ("memory_extract", status)
        payload = json.loads(row[3])
        assert set(payload) == {"target", "attempt"} and payload["target"] == target
        assert payload["attempt"] is None or ULID.fullmatch(payload["attempt"])
        encoded = json.dumps(row, ensure_ascii=False)
        assert row[4:] == (None, None)
        assert not any(text in encoded for text in forbidden)


if __name__ == "__main__":
    check(Path(sys.argv[1]))
