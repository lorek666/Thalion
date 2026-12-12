"""Compare the isolated memory database with the mock provider's real requests."""

from contextlib import closing
import json
from pathlib import Path
import sqlite3
import sys


def replacement(db, tail):
    rows = db.execute("SELECT id, scope, content, status, source FROM memories ORDER BY status").fetchall()
    current, previous = rows
    assert current[1] == previous[1] and current[1].startswith("workspace:")
    assert current[2:] == ("Use blue calendar headings.", "active", "explicit")
    assert previous[2:] == ("Use coral calendar headings.", "archived", "explicit")
    assert current[0] != previous[0]
    assert tail.count(f'- [m_{current[0]}] "{current[2]}" (workspace)') == 1
    assert tail.count("- [m_") == 1 and previous[0] not in tail and "coral" not in tail
    ((session, task, payload),) = db.execute(
        "SELECT session_id, task_id, payload_json FROM events WHERE type='memory_superseded'"
    ).fetchall()
    event = json.loads(payload)
    assert set(event) == {"id", "session_id", "seq", "ts", "type", "v", "previous_id", "replacement_id"}
    assert task is None and event["type"] == "memory_superseded" and event["v"] == 1
    assert event["session_id"] == session and event["seq"] == 1
    assert event["previous_id"] == previous[0] and event["replacement_id"] == current[0]
    assert db.execute("SELECT 1 FROM events WHERE session_id=? AND type='usage_recorded' AND seq>1",
                      (session,)).fetchone()


def inbox(db, tail):
    current, candidate = db.execute("SELECT scope, content, status, source FROM memories ORDER BY status").fetchall()
    assert current[0] == candidate[0] and current[0].startswith("workspace:")
    assert current[1:] == ("Use blue calendar headings.", "active", "explicit")
    assert candidate[1:] == ("Use plum calendar headings.", "inbox", "auto")
    assert "plum" not in tail and tail.count("- [m_") == 1
    assert tail.count('"Use blue calendar headings." (workspace)') == 1


def budget(db, tail, output):
    confirmed = db.execute("SELECT id, content FROM memories WHERE status='active'").fetchall()
    assert len(confirmed) == 5
    included = [item for item, content in confirmed if f'- [m_{item}] "{content}" (workspace)' in tail]
    assert 0 < len(included) == tail.count("- [m_") < 5
    proof = json.loads((output / "budget.json").read_text(encoding="utf-8"))
    assert proof["matched"] == 5 and proof["content_tokens"] > 800
    assert 0 < proof["injected_tokens"] <= 800


def check(output, case):
    requests = json.loads((output / "requests.log").read_text(encoding="utf-8"))
    assert requests
    for request in requests:
        prefix = json.dumps([request["system"], request["messages"], request["tools"]], ensure_ascii=False)
        assert "<memory>" not in prefix and "calendar headings." not in prefix and "龘麤鱻" not in prefix
    for summary in requests[:-1]:
        assert "<memory>" not in summary.get("dynamic_environment", "")
    environment = requests[-1]["dynamic_environment"]
    assert environment.count("<memory>") == 1 and environment.endswith("</memory>")
    tail = environment[environment.index("<memory>"):]
    database = (output.parent / "runtime" / "thalion.db").resolve(strict=True)
    with closing(sqlite3.connect(database.as_uri() + "?mode=ro", uri=True)) as db:
        if case == "budget":
            budget(db, tail, output)
        else:
            {"replacement": replacement, "inbox": inbox}[case](db, tail)


if __name__ == "__main__":
    check(Path(sys.argv[1]), sys.argv[2])
