"""Cross-check the synthetic two-account cache against the real Eval requests."""

from contextlib import closing
import hashlib
import json
from pathlib import Path
import sqlite3
import sys

REQUIRED = (
    "token_redacted",
    "account_partition_isolated",
    "cache_cleared",
    "credential_deleted",
    "token_absent_from_cache",
    "retry_reasked",
)
ACCOUNTS = ("eval-account-a", "eval-account-b")
TOKEN = "sk-test-" + "mcp-oauth-eval-account-a"
LABELS = ("office__calendar", "office__availability")
PROMPT = "Verify account-specific MCP credentials and cached tool labels remain private."


def partition(account):
    return hashlib.sha256(b"thalion/mcp/private-directory/v1\0" + account.encode()).hexdigest()


def rows(path, forbidden):
    raw = path.read_bytes()
    if any(value.encode() in raw for value in forbidden):
        raise ValueError("unexpected private data in cache")
    with closing(sqlite3.connect(path.resolve(strict=True).as_uri() + "?mode=ro", uri=True)) as db:
        db.execute("PRAGMA trusted_schema=OFF")
        return db.execute("SELECT service, partition, version, names FROM private_mcp_directories "
                          "ORDER BY id").fetchall()


def check(output):
    proof = json.loads((output / "mcp_auth_cache.json").read_text(encoding="utf-8"))
    if set(proof) != set(REQUIRED) or not all(proof[key] is True for key in REQUIRED):
        return False
    a, b = map(partition, ACCOUNTS)
    private = (TOKEN, *ACCOUNTS)
    expected = [("office", digest, "1", json.dumps([label]))
                for digest, label in zip((a, b), LABELS)]
    if rows(output / "mcp-before-clear.db", private) != expected:
        return False
    database = output.parent / "runtime" / "mcp-private-directory-v1.db"
    if rows(database, (*private, a, LABELS[0])) != expected[1:]:
        return False
    raw = (output / "requests.log").read_text(encoding="utf-8")
    requests = json.loads(raw)
    if not isinstance(requests, list) or not requests:
        return False
    if any(marker in raw or marker in json.dumps(requests) for marker in (*private, a, b, *LABELS)):
        return False
    message = requests[-1]["messages"][-1]
    return message["role"] == "user" and message["parts"] == [{"text": PROMPT}]


if __name__ == "__main__":
    try:
        passed = check(Path(sys.argv[1]))
    except (OSError, sqlite3.Error, ValueError, KeyError, TypeError, IndexError):
        passed = False
    raise SystemExit(0 if passed else 1)
