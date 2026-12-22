"""Independent read-only verifier for provider cache and budget wiring."""

import json
from pathlib import Path
import sys

PROMPT = "Verify provider request prefixes and tiered context-budget behavior offline."
SECRET_MARKER = "sk-test-" + "provider-secret-never-in-body"
CURRENT_TEXT = "fixture-current-request"
DYNAMIC_TEXT = "fixture-dynamic-environment"
SYSTEM_TEXT = "fixture-static-system-prefix"
EXPECTED_TOOLS = ["a-tool", "z-tool"]
REQUIRED = {
    "budget",
    "anthropic_cache_breakpoints",
    "openai_cache_key",
    "credential_marker_absent",
    "ordered_tools",
}


def count_key(value, key):
    if isinstance(value, dict):
        return int(key in value) + sum(count_key(child, key) for child in value.values())
    if isinstance(value, list):
        return sum(count_key(child, key) for child in value)
    return 0


def check(output):
    proof_path = output / "provider-cache-budget.json"
    bodies_path = output / "provider-bodies.json"
    if not proof_path.is_file() or not bodies_path.is_file():
        return False
    proof_bytes = proof_path.read_bytes()
    bodies_bytes = bodies_path.read_bytes()
    proof = json.loads(proof_bytes.decode("utf-8"))
    bodies = json.loads(bodies_bytes.decode("utf-8"))
    if set(proof) != REQUIRED or set(bodies) != {"anthropic", "openai", "gemini"}:
        return False
    if proof["budget"] != {
        "context_window": 1000,
        "price_step": 800,
        "estimated_input": 850,
        "estimated_total": 950,
        "compact_at": 800,
        "hard_limit": 950,
        "answer_budget": 150,
        "state": "compact",
        "compact_due": True,
        "blocked": False,
    }:
        return False
    if proof["anthropic_cache_breakpoints"] != count_key(bodies["anthropic"], "cache_control"):
        return False
    if not 0 <= proof["anthropic_cache_breakpoints"] <= 4:
        return False
    if proof["openai_cache_key"] != "fixture-session-cache-key":
        return False
    if proof["credential_marker_absent"] is not True or proof["ordered_tools"] != EXPECTED_TOOLS:
        return False

    anthropic = bodies["anthropic"]
    if anthropic.get("model") != "fixture-model" or anthropic.get("max_tokens") != 150:
        return False
    if anthropic.get("system", [{}])[0].get("text") != SYSTEM_TEXT:
        return False
    if [message.get("role") for message in anthropic.get("messages", [])] != ["user", "assistant", "user"]:
        return False
    content = anthropic["messages"][-1].get("content", [])
    if [part.get("text") for part in content] != [CURRENT_TEXT, DYNAMIC_TEXT]:
        return False
    if [tool.get("name") for tool in anthropic.get("tools", [])] != EXPECTED_TOOLS:
        return False

    openai = bodies["openai"]
    messages = openai.get("messages", [])
    if openai.get("model") != "fixture-model" or openai.get("max_tokens") != 150:
        return False
    if openai.get("prompt_cache_key") != proof["openai_cache_key"]:
        return False
    if [message.get("role") for message in messages] != ["system", "user", "assistant", "user"]:
        return False
    if messages[0].get("content") != SYSTEM_TEXT:
        return False
    if messages[-1].get("content") != CURRENT_TEXT + "\n\n" + DYNAMIC_TEXT:
        return False
    if [tool.get("function", {}).get("name") for tool in openai.get("tools", [])] != EXPECTED_TOOLS:
        return False

    gemini = bodies["gemini"]
    if gemini.get("generationConfig", {}).get("maxOutputTokens") != 150:
        return False
    if gemini.get("systemInstruction", {}).get("parts", [{}])[0].get("text") != SYSTEM_TEXT:
        return False
    if [message.get("role") for message in gemini.get("contents", [])] != ["user", "model", "user"]:
        return False
    parts = gemini["contents"][-1].get("parts", [])
    if [part.get("text") for part in parts] != [CURRENT_TEXT, DYNAMIC_TEXT]:
        return False
    declarations = gemini.get("tools", [{}])[0].get("functionDeclarations", [])
    if [tool.get("name") for tool in declarations] != EXPECTED_TOOLS:
        return False
    if count_key(openai, "cache_control") or count_key(gemini, "cache_control"):
        return False

    serialized = proof_bytes + bodies_bytes
    if SECRET_MARKER.encode() in serialized:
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
