"""Read-only verifier for the offline MCP runtime lifecycle Eval."""

from contextlib import closing
import hashlib
import json
from pathlib import Path
import sqlite3
import sys

PROMPT = "Verify the offline MCP runtime lifecycle and private account cache isolation."
MARKERS = (
    "fixture-mcp-runtime-account-a-token",
    "fixture-mcp-runtime-account-b-token",
    "fixture-mcp-runtime-docs-token",
    "account-a",
    "account-b",
    "account-docs",
    "https://8.8.8.8/mcp",
    "SYNTHETIC_MCP_RUNTIME_SECRET",
)
REQUIRED = {
    "endpoint_policy",
    "duplicate_error",
    "debug_redacted",
    "service_ids_initial",
    "contains_initial",
    "cache_mail_account_a",
    "unknown_tool_error",
    "disconnect_preserved",
    "switch_account",
    "revoke",
    "remove_public",
    "shutdown",
    "cache_db",
    "network_discovery_skipped",
}


def partition(account):
    return hashlib.sha256(
        b"thalion/mcp/private-directory/v1\0" + account.encode()
    ).hexdigest()


def immutable_rows(database):
    raw_paths = [database, database.with_name(database.name + "-wal"),
                 database.with_name(database.name + "-shm")]
    for path in raw_paths:
        if path.exists():
            raw = path.read_bytes()
            if any(marker.encode() in raw for marker in MARKERS):
                raise ValueError("private MCP marker leaked into SQLite bytes")
    uri = database.resolve(strict=True).as_uri() + "?immutable=1"
    with closing(sqlite3.connect(uri, uri=True)) as db:
        db.execute("PRAGMA trusted_schema=OFF")
        return db.execute(
            "SELECT service, partition, version, names "
            "FROM private_mcp_directories ORDER BY id"
        ).fetchall()


def check(output):
    proof_path = output / "mcp-runtime.json"
    database = output.parent / "runtime" / "mcp-private-directory-v1.db"
    if not proof_path.is_file() or not database.is_file():
        return False
    proof_bytes = proof_path.read_bytes()
    proof = json.loads(proof_bytes.decode("utf-8"))
    if set(proof) != REQUIRED:
        return False
    serialized = proof_bytes.decode("utf-8")
    if any(marker in serialized for marker in MARKERS):
        return False
    endpoint = proof["endpoint_policy"]
    if endpoint != {
        "accepted_public": True,
        "rejected": {
            "http": True,
            "loopback_v4": True,
            "loopback_v6": True,
            "private_v4": True,
            "private_192": True,
            "link_local": True,
            "userinfo": True,
        },
    }:
        return False
    if proof["duplicate_error"] != "already_registered" or proof["debug_redacted"] is not True:
        return False
    if proof["service_ids_initial"] != ["docs", "mail", "public-ref"]:
        return False
    if proof["contains_initial"] != {"docs": True, "mail": True, "public-ref": True, "missing": False}:
        return False
    if proof["unknown_tool_error"] != "mcp_not_found" or proof["disconnect_preserved"] is not True:
        return False
    if proof["cache_mail_account_a"] != ["mail__calendar", "mail__inbox"]:
        return False
    if proof["switch_account"] != {
        "old_partition_cleared": True,
        "new_partition_retained": True,
        "docs_partition_retained": True,
        "cache_mail_account_b": ["mail__calendar", "mail__inbox"],
    }:
        return False
    if proof["revoke"] != {
        "mail_partition_cleared": True,
        "credential_deleted": True,
        "docs_partition_retained": True,
        "mail_removed": True,
        "remove_after_revoke": "not_found",
    }:
        return False
    if proof["remove_public"] != {"ok": True, "public_removed": True}:
        return False
    if proof["shutdown"] != {
        "service_ids": [],
        "register": "closed",
        "disconnect": "closed",
        "switch_account": "closed",
        "revoke": "closed",
    }:
        return False
    if proof["cache_db"] != "runtime/mcp-private-directory-v1.db":
        return False
    if proof["network_discovery_skipped"] is not True:
        return False
    rows = immutable_rows(database)
    expected = [
        ("docs", partition("account-docs"), "1", json.dumps(["docs__search"])),
    ]
    if rows != expected:
        return False
    for service, _, _, names in rows:
        if service != "docs" or names != json.dumps(["docs__search"]):
            return False
    for path in (output, output.parent / "runtime"):
        for candidate in path.rglob("*"):
            if not candidate.is_file():
                continue
            raw = candidate.read_bytes()
            if any(marker.encode() in raw for marker in MARKERS):
                return False
    requests = output / "requests.log"
    if not requests.is_file():
        return False
    payload = json.loads(requests.read_text(encoding="utf-8"))
    if not isinstance(payload, list) or not payload:
        return False
    message = payload[-1].get("messages", [{}])[-1]
    return message.get("role") == "user" and message.get("parts") == [{"text": PROMPT}]


if __name__ == "__main__":
    try:
        passed = check(Path(sys.argv[1]).resolve(strict=True))
    except (OSError, sqlite3.Error, ValueError, KeyError, TypeError, IndexError, json.JSONDecodeError):
        passed = False
    raise SystemExit(0 if passed else 1)
