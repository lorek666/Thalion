"""Read-only verification for the deterministic JobRouter evaluation."""

from contextlib import closing
import json
from pathlib import Path
import re
import sqlite3
import sys


ULID = re.compile(r"[0-9A-HJKMNP-TV-Z]{26}")
SECRET = b"SYNTHETIC_ROUTER_SECRET_MARKER"
KINDS = {"compact", "memory_extract", "checkpoint_gc", "mcp_refresh", "scheduled"}
STATUSES = {"queued", "running", "paused", "succeeded", "failed", "cancelled"}


def _scan(path: Path, forbidden):
    if not path.exists():
        return
    data = path.read_bytes()
    assert not any(marker in data for marker in forbidden), path.name


def _read_db(database: Path):
    uri = database.resolve(strict=True).as_uri() + "?mode=ro&immutable=1"
    with closing(sqlite3.connect(uri, uri=True)) as db:
        db.execute("PRAGMA query_only=ON")
        return db.execute(
            "SELECT id,kind,status,progress,payload_json,result_json,error "
            "FROM jobs ORDER BY rowid"
        ).fetchall()


def check(output: Path) -> None:
    output = output.resolve(strict=True)
    runtime = (output.parent / "runtime").resolve(strict=True)
    proof_path = (output / "jobs-router.json").resolve(strict=True)
    proof = json.loads(proof_path.read_text(encoding="utf-8"))
    expected_keys = {
        "empty_builder", "duplicate_kind", "registered_kinds", "debug",
        "has_routes",
        "peak_concurrent", "start_order", "compact_before_memory",
        "scheduled_status", "scheduled_handler_calls", "route_calls",
        "cancel_job_id", "cancel_ms", "cancel_status", "shutdown_ids",
        "shutdown_paused", "shutdown_running", "shutdown_cancel_observed", "snapshot",
    }
    assert set(proof) == expected_keys
    assert proof["empty_builder"] is True
    assert proof["duplicate_kind"] == "compact"
    assert proof["registered_kinds"] == ["compact", "memory_extract", "checkpoint_gc"]
    assert proof["has_routes"] == {
        "compact": True, "memory_extract": True, "checkpoint_gc": True,
        "mcp_refresh": False, "scheduled": False,
    }
    assert SECRET.decode() not in proof["debug"]
    assert proof["peak_concurrent"] == 2
    assert proof["start_order"] == ["checkpoint_gc", "checkpoint_gc", "compact", "memory_extract"]
    assert proof["compact_before_memory"] is True
    assert proof["scheduled_status"] == "failed"
    assert proof["scheduled_handler_calls"] == 0
    assert proof["route_calls"] == {"compact": 3, "memory_extract": 1, "checkpoint_gc": 3}
    assert isinstance(proof["cancel_job_id"], str) and ULID.fullmatch(proof["cancel_job_id"])
    assert type(proof["cancel_ms"]) is int and 0 <= proof["cancel_ms"] < 1000
    assert proof["cancel_status"] == "cancelled"
    assert proof["shutdown_paused"] is True and proof["shutdown_running"] == 0
    assert proof["shutdown_cancel_observed"] is True
    assert len(proof["shutdown_ids"]) == 3
    assert all(isinstance(value, str) and ULID.fullmatch(value) for value in proof["shutdown_ids"])
    assert len(set(proof["shutdown_ids"])) == 3

    snapshot = proof["snapshot"]
    assert set(snapshot) == {"jobs", "runningCount", "queuedCount", "pausedCount"}
    jobs = snapshot["jobs"]
    assert isinstance(jobs, list) and len(jobs) <= 1000
    ids = []
    for job in jobs:
        assert set(job) == {"id", "kind", "status", "progress"}
        assert isinstance(job["id"], str) and ULID.fullmatch(job["id"])
        assert job["kind"] in KINDS and job["status"] in STATUSES
        assert type(job["progress"]) in (int, float) and 0 <= job["progress"] <= 1
        ids.append(job["id"])
        encoded = json.dumps(job, sort_keys=True)
        assert "payload" not in encoded and "result" not in encoded and SECRET.decode() not in encoded
    assert len(ids) == len(set(ids))
    assert snapshot["runningCount"] == sum(job["status"] == "running" for job in jobs)
    assert snapshot["queuedCount"] == sum(job["status"] == "queued" for job in jobs)
    assert snapshot["pausedCount"] == sum(job["status"] == "paused" for job in jobs)
    assert snapshot["runningCount"] == snapshot["queuedCount"] == 0
    assert snapshot["pausedCount"] == 3
    assert proof["cancel_job_id"] in ids and proof["shutdown_ids"] == [job["id"] for job in jobs if job["status"] == "paused"]

    database = runtime / "jobs-router" / "thalion.db"
    forbidden = [SECRET, str(runtime).encode(), str(output.parent / "workspace").encode()]
    for path in (database, proof_path):
        _scan(path, forbidden)
        for suffix in ("-wal", "-shm"):
            _scan(path.with_name(path.name + suffix), forbidden)
    rows = _read_db(database)
    assert len(rows) == len(jobs)
    assert [row[0] for row in rows] == [job["id"] for job in jobs]
    by_id = {row[0]: row for row in rows}
    assert set(by_id) == set(ids)
    for job in jobs:
        row = by_id[job["id"]]
        assert (row[1], row[2]) == (job["kind"], job["status"])
        assert abs(row[3] - job["progress"]) < 1e-9
        payload = json.loads(row[4])
        assert set(payload) == {"target", "attempt"}
        assert isinstance(payload["target"], str) and ULID.fullmatch(payload["target"])
        assert payload["attempt"] is None or ULID.fullmatch(payload["attempt"])
        assert row[5] is None and row[6] is None
        encoded = json.dumps(row, ensure_ascii=False)
        assert SECRET.decode() not in encoded
        assert str(runtime) not in encoded and str(output.parent / "workspace") not in encoded
    assert by_id[proof["cancel_job_id"]][2] == "cancelled"
    assert all(by_id[job_id][2] == "paused" for job_id in proof["shutdown_ids"])
    assert by_id[next(job["id"] for job in jobs if job["kind"] == "scheduled")][2] == "failed"


if __name__ == "__main__":
    check(Path(sys.argv[1]))
