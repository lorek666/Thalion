"""Independent read-only verifier for the scheduled-job store Eval."""

from contextlib import closing
import json
from pathlib import Path
import sqlite3
import sys
from datetime import date

PROMPT = (
    "Verify the scheduled-job store, local-time boundaries, missed-run "
    "accounting, and private-data schema offline."
)
CREDENTIAL_MARKER = b"fixture-scheduled-credential-never-persist"
REQUIRED = {
    "schema_version",
    "clock",
    "cron",
    "claim_boundary",
    "missed_runs",
    "validation",
    "capacity",
    "debug_redacted",
    "database",
}
SCHEDULE_COLUMNS = [
    "id",
    "name",
    "cron_expr",
    "kind",
    "enabled",
    "has_side_effects",
    "last_run_at",
    "next_run_at",
    "missed_count",
    "created_at",
    "updated_at",
]


def immutable_rows(database):
    uri = database.resolve(strict=True).as_uri() + "?mode=ro&immutable=1"
    with closing(sqlite3.connect(uri, uri=True)) as db:
        db.execute("PRAGMA query_only=ON")
        db.execute("PRAGMA trusted_schema=OFF")
        version = db.execute(
            "SELECT MAX(version) FROM schema_migrations"
        ).fetchone()[0]
        columns = [
            row[1] for row in db.execute("PRAGMA table_info(scheduled_jobs)")
        ]
        rows = db.execute(
            "SELECT name, cron_expr, enabled, last_run_at, next_run_at, missed_count "
            "FROM scheduled_jobs ORDER BY name"
        ).fetchall()
        return version, columns, rows


def check(output):
    proof_path = output / "scheduled-jobs.json"
    database = output.parent / "runtime" / "scheduled-jobs" / "thalion.db"
    if not proof_path.is_file() or not database.is_file():
        return False
    proof_bytes = proof_path.read_bytes()
    proof = json.loads(proof_bytes.decode("utf-8"))
    if set(proof) != REQUIRED or CREDENTIAL_MARKER.decode() in proof_bytes.decode("utf-8"):
        return False
    if proof["schema_version"] != 8:
        return False
    if proof["clock"] != {"input_hour": 10, "input_minute": 0, "has_utc_offset": False}:
        return False
    if proof["cron"] != {
        "canonical": "*/5 * * * *",
        "matches_10_05": True,
        "next_after_minutes": 5,
    }:
        return False
    if proof["claim_boundary"] != {
        "before_due": 0,
        "at_due": 1,
        "same_minute_again": 0,
        "last_run_minute": 5,
        "next_run_minute": 10,
    }:
        return False
    if proof["missed_runs"] != {
        "added": 5,
        "total": 5,
        "next_run_minute": 6,
        "claimed_at_reconcile_time": 0,
    }:
        return False
    if proof["validation"] != {
        "trimmed_name": True,
        "empty_name": "invalid_name",
        "control_name": "invalid_name",
        "long_name": "invalid_name",
        "invalid_cron": "invalid_cron",
    }:
        return False
    if proof["capacity"] != {"stored": 100, "overflow": "limit_reached"}:
        return False
    if proof["debug_redacted"] is not True:
        return False
    if proof["database"] != "runtime/scheduled-jobs/thalion.db":
        return False

    version, columns, rows = immutable_rows(database)
    if version != 8 or columns != SCHEDULE_COLUMNS:
        return False
    if len(rows) != 100:
        return False
    by_name = {row[0]: row for row in rows}
    boundary = by_name.get("boundary-five")
    if boundary is None or boundary[:3] != (
        "boundary-five",
        "*/5 * * * *",
        1,
    ):
        return False
    last_run = boundary[3]
    next_run = boundary[4]
    if not isinstance(last_run, str) or len(last_run) != 16 or last_run[10:] != "T10:05":
        return False
    try:
        date.fromisoformat(last_run[:10])
    except ValueError:
        return False
    local_prefix = last_run[:10] + "T"
    if next_run != local_prefix + "10:10" or boundary[5] != 0:
        return False
    missed = by_name.get("missed-every-minute")
    if missed is None or missed[:4] != (
        "missed-every-minute",
        "* * * * *",
        1,
        None,
    ):
        return False
    if missed[4] != local_prefix + "10:06" or missed[5] != 5:
        return False
    if not by_name.get("private schedule label"):
        return False
    if by_name.get("trimmed schedule") is None:
        return False
    if sum(name.startswith("capacity-") for name in by_name) != 96:
        return False

    for candidate in (
        database,
        database.with_name(database.name + "-wal"),
        database.with_name(database.name + "-shm"),
    ):
        if candidate.exists() and CREDENTIAL_MARKER in candidate.read_bytes():
            return False

    for name in ("answer.txt", "requests.log", "events.jsonl", "trace.log", "tool_results.jsonl"):
        path = output / name
        if not path.is_file():
            return False
    requests = json.loads((output / "requests.log").read_text(encoding="utf-8"))
    if not isinstance(requests, list) or not requests:
        return False
    message = requests[-1].get("messages", [{}])[-1]
    return message.get("role") == "user" and message.get("parts") == [{"text": PROMPT}]


if __name__ == "__main__":
    try:
        passed = check(Path(sys.argv[1]).resolve(strict=True))
    except (OSError, sqlite3.Error, ValueError, KeyError, TypeError, IndexError, json.JSONDecodeError):
        passed = False
    raise SystemExit(0 if passed else 1)
