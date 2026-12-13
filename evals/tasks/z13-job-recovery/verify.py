"""Verify that only the explicitly resumed job ran again."""

from contextlib import closing
import json
from pathlib import Path
import sqlite3
import sys


def check(output):
    proof = json.loads((output / "recovery.json").read_text(encoding="utf-8"))
    interrupted, waiting = proof["reopened"]
    assert interrupted["kind"] == "mcp_refresh" and interrupted["progress"] == 0.25
    assert waiting["kind"] == "scheduled" and waiting["progress"] == 0
    assert interrupted["id"] != waiting["id"]
    for record in proof["reopened"]:
        assert record["status"] == "paused"
        assert set(record) == {"id", "kind", "progress", "status"}
    assert proof["started_automatically"] is False and proof["stale_accepted"] is False
    database = (output.parent / "runtime" / "thalion.db").resolve(strict=True)
    with closing(sqlite3.connect(database.as_uri() + "?mode=ro", uri=True)) as db:
        rows = db.execute("SELECT id,status,progress,payload_json,result_json,error FROM jobs ORDER BY rowid").fetchall()
    finished, paused = rows
    assert finished[:3] == (interrupted["id"], "succeeded", 1.0)
    assert paused[:3] == (waiting["id"], "paused", 0.0)
    for row in rows:
        payload = json.loads(row[3])
        assert set(payload) == {"target", "attempt"} and payload["attempt"] is None
        assert len(payload["target"]) == 26 and row[4:] == (None, None)
        assert payload["target"] not in (output / "requests.log").read_text(encoding="utf-8")


if __name__ == "__main__":
    check(Path(sys.argv[1]))
