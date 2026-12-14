"""Check scheduler behavior produced by the real Tokio job runner."""

import json
from contextlib import closing
from pathlib import Path
import sqlite3
import sys


def check(output: Path) -> None:
    proof = json.loads((output / "runner.json").read_text(encoding="utf-8"))
    assert proof["peak_workers"] == 2
    assert proof["compact_preempted_older"] is True
    assert 0 <= proof["cancel_ms"] < 1000
    assert proof["stop_all_cleaned"] is True
    assert proof["runner_reusable"] is True
    assert proof["restart_paused"] is True
    assert proof["attempts_differ"] is True
    assert proof["first_decision"] == proof["retry_decision"] == "ask_user"
    assert proof["first_attempt_grant"] is True
    database = (output.parent / "runtime" / "thalion.db").resolve(strict=True)
    with closing(sqlite3.connect(database.as_uri() + "?mode=ro", uri=True)) as db:
        rows = db.execute("SELECT status,payload_json,result_json,error FROM jobs ORDER BY rowid").fetchall()
    assert [row[0] for row in rows] == ["cancelled"] * 5 + ["paused"]
    requests = (output / "requests.log").read_text(encoding="utf-8")
    for status, payload, result, error in rows:
        data = json.loads(payload)
        assert set(data) == {"target", "attempt"} and data["attempt"] is None
        assert len(data["target"]) == 26 and data["target"] not in requests
        assert result is None and error is None


if __name__ == "__main__":
    check(Path(sys.argv[1]))
