"""Independent read-only verifier for the offline OAuth PKCE Eval."""

import json
from pathlib import Path
import sys

PROMPT = "Verify the OAuth PKCE callback and endpoint safeguards offline without contacting a provider."
MARKERS = (
    "fixture-oauth-code-never-persist",
    "fixture-oauth-redirect-code-never-persist",
    "fixture-oauth-mismatch-code-never-persist",
    "fixture-oauth-wrong-state-never-persist",
)
REQUIRED = {
    "pkce_method_s256",
    "challenge_shape",
    "pkce_debug_redacted",
    "callback_completed",
    "empty_preconnection_tolerated",
    "callback_code_redacted",
    "callback_headers_safe",
    "success_page_escaped",
    "callback_data_not_echoed",
    "state_mismatch_rejected",
    "private_endpoint_rejected",
    "redirect_rejected",
    "exchange_error_redacted",
    "exchange_network_skipped",
}


def check(output):
    proof_path = output / "oauth-pkce.json"
    if not proof_path.is_file():
        return False
    proof_bytes = proof_path.read_bytes()
    proof = json.loads(proof_bytes.decode("utf-8"))
    if set(proof) != REQUIRED or not all(proof[key] is True for key in REQUIRED):
        return False
    for candidate in output.rglob("*"):
        if candidate.is_file():
            contents = candidate.read_bytes()
            if any(marker.encode() in contents for marker in MARKERS):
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
    except (OSError, ValueError, KeyError, TypeError, IndexError, json.JSONDecodeError):
        passed = False
    raise SystemExit(0 if passed else 1)
