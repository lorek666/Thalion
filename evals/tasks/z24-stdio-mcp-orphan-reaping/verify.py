"""Verify process group cleanup evidence for stdio MCP descendants."""
import json
import os
from pathlib import Path
import subprocess
import sys


def process_is_running(pid: int) -> bool:
    if os.name == "nt":
        try:
            result = subprocess.run(
                ["tasklist", "/FI", f"PID eq {pid}", "/FO", "CSV", "/NH"],
                check=False,
                capture_output=True,
                text=True,
                timeout=5,
            )
        except (OSError, subprocess.TimeoutExpired):
            return True
        if result.returncode != 0:
            return True
        for line in result.stdout.splitlines():
            fields = line.strip().strip('"').split('","')
            if len(fields) >= 2 and fields[1] == str(pid):
                return True
        return False

    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    except PermissionError:
        return True
    except OSError:
        return True
    return True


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
    for item in attempts:
        pid = item.get("child_pid")
        if (type(pid) is not int or pid <= 0 or process_is_running(pid)
                or item.get("reaped") is not True or item.get("lease_released") is not True
                or item.get("worker_closed") is not True
                or item.get("timed_out") is not (item.get("mode") == "timeout-cleanup")
                or item.get("call_error") != ("Cancelled" if item.get("mode") == "cancelled"
                                               else "Timeout" if item.get("mode") == "timeout-cleanup"
                                               else None)):
            return False
    return True


if __name__ == "__main__":
    try:
        ok = check(Path(sys.argv[1]))
    except (OSError, ValueError, TypeError, KeyError, json.JSONDecodeError):
        ok = False
    raise SystemExit(0 if ok else 1)
