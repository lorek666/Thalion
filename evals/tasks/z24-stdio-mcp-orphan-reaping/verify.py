"""Verify process group cleanup evidence for stdio MCP descendants."""
import json
from pathlib import Path
import sys


def check(output: Path) -> bool:
    output = output.resolve(strict=True)
    proof_path = output / "z24-stdio.json"
    if not proof_path.is_file():
        return False
    proof = json.loads(proof_path.read_text(encoding="utf-8"))
    expected_fields = {
        "schema", "attempts", "process_group_cleanup", "timeout_reaped",
        "pool_close_reaped", "drop_reaped", "retry_delays_ms",
    }
    if set(proof) != expected_fields or proof["schema"] != 2:
        return False
    if any(proof[key] is not True for key in
           ("process_group_cleanup", "timeout_reaped", "pool_close_reaped", "drop_reaped")):
        return False
    if proof["retry_delays_ms"] != [1000, 2000, 4000, 8000]:
        return False
    expected = {"cancelled", "drop", "pool-close", "timeout-cleanup"}
    attempts = proof["attempts"]
    if len(attempts) != 4 or {item.get("mode") for item in attempts} != expected:
        return False
    return all(type(item.get("child_pid")) is int and item["child_pid"] > 0
               and item.get("reaped") is True and item.get("lease_released") is True
               and item.get("worker_closed") is True
               and item.get("timed_out") is (item.get("mode") == "timeout-cleanup")
               and item.get("call_error") == ("Cancelled" if item.get("mode") == "cancelled"
                                                else "Timeout" if item.get("mode") == "timeout-cleanup"
                                                else None)
               for item in attempts)


if __name__ == "__main__":
    try:
        ok = check(Path(sys.argv[1]))
    except (OSError, ValueError, TypeError, KeyError, json.JSONDecodeError):
        ok = False
    raise SystemExit(0 if ok else 1)
