import json
from pathlib import Path
import sys


REQUIRED = (
    "token_redacted",
    "account_partition_isolated",
    "cache_cleared",
    "credential_deleted",
    "token_absent_from_cache",
    "retry_reasked",
)


def main() -> int:
    proof = json.loads((Path(sys.argv[1]) / "mcp_auth_cache.json").read_text(encoding="utf-8"))
    return 0 if all(proof.get(key) is True for key in REQUIRED) else 1


if __name__ == "__main__":
    raise SystemExit(main())
