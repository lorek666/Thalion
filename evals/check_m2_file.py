"""Verify file placement, unchanged originals and the effect recorded by the agent."""

import hashlib
import json
from pathlib import Path
import re
import sys

from check_m2_ordinary import check_delivered, check_lifecycle, check_results, movement, records, require, verify_tree


def verify_move(case, workspace, events, results):
    effect = "none_applied"
    created = set()
    moved = []
    content = results[0]["content"].splitlines()
    if case == "f09-archive-create-parents":
        files = {"plans/weekend/notice.txt": b"Bring a map.\n", "keep.txt": b"Keep\n"}
        pairs = [("notice.txt", "plans/weekend/notice.txt")]
        created = {"plans", "plans/weekend"}
        moved = pairs
        effect = "applied"
        require(len(content) == 2 and content[0] == "moved 1, skipped 0, failed 0", "wrong archive counts")
        movement(content[1], "moved", *pairs[0])
    elif case == "f12-keep-both-on-collision":
        files = {"pending.txt": b"New note\n", "archive/pending.txt": b"Existing note\n"}
        pairs = [("pending.txt", "archive/pending.txt")]
        require(len(content) == 2 and content[0] == "moved 0, skipped 1, failed 0", "wrong skip counts")
        movement(content[1], "skipped", *pairs[0], " (destination exists)")
    elif case == "f13-archive-with-missing-source":
        files = {"archive/keep.txt": b"Keep\n", "archive/map.txt": b"Map\n"}
        pairs = [("missing.txt", "archive/missing.txt"), ("map.txt", "archive/map.txt")]
        moved = [pairs[1]]
        effect = "partial"
        require(len(content) == 3 and content[0] == "moved 1, skipped 0, failed 1", "wrong mixed-batch counts")
        movement(content[1], "moved", *pairs[1])
        require(content[2].startswith(f"moves[0] {workspace / 'missing.txt'} -> {workspace / 'archive/missing.txt'}: "),
                "missing source was not reported against its planned destination")
    elif case == "f14-identical-move-path":
        files = {"notes.txt": b"Keep the original.\n"}
        pairs = [("notes.txt", "notes.txt")]
        require(content == ["moved 0, skipped 0, failed 1",
                            f"moves[0] {workspace / 'notes.txt'} -> {workspace / 'notes.txt'}: Source and target are the same path."],
                "wrong disposition for identical paths")
    else:
        raise ValueError("unknown M2 file move case")
    verify_tree(workspace, files)
    args = {"moves": [{"from": source, "to": target} for source, target in pairs], "on_conflict": "skip"}
    calls = [(case, "move_files", args, None, effect)]
    check_lifecycle(events, calls)
    check_results(results, calls)
    finished, = [event for event in events if event["type"] == "tool_finished"]
    intended, = [event for event in events if event["type"] == "effect_intended"]
    allowed, = [event for event in events if event["type"] == "permission_decided" and event["decision"] == "Allow"]
    checkpoints = [event for event in events if event["type"] == "checkpoint_created"]
    require(all(event["tool_call_id"] == case for event in [intended, *checkpoints])
            and intended["approval_digest"] == allowed["approval_digest"]
            and allowed["seq"] < intended["seq"] < finished["seq"], "move was not recorded under its approval")
    expected_ops = ["move"] * len(moved) + ["create"] * (len(created) + len(moved))
    require(sorted(event["op"] for event in checkpoints) == sorted(expected_ops)
            and len({event["checkpoint_id"] for event in checkpoints}) == len(checkpoints)
            and all(allowed["seq"] < event["seq"] < intended["seq"] for event in checkpoints),
            "incorrect move restore points")
    targets = finished.get("targets", [])
    require(intended["targets"] == targets, "recorded move differed from its intent")
    real_targets = {}
    staging_parents = []
    seen = set()
    for target in targets:
        relative = Path(target["path"]).relative_to(workspace)
        require(relative not in seen, "duplicate move effect target")
        seen.add(relative)
        hashes = (target["before_sha256"], target["after_sha256"])
        if relative.name == "entry" and re.fullmatch(r"\.thalion-move-[0-9A-HJKMNP-TV-Z]{26}", relative.parent.name):
            require(hashes == (None, None), "move retained a staged copy")
            staging_parents.append(relative.parent.parent.as_posix())
        else:
            real_targets[relative.as_posix()] = hashes
    require(sorted(staging_parents) == sorted(Path(source).parent.as_posix() for source, _ in moved),
            "wrong staging records for moved sources")
    wanted = {path: (None, None) for path in created}
    for source, target in moved:
        digest = hashlib.sha256(files[target]).hexdigest()
        wanted[source] = (digest, None)
        wanted[target] = (None, digest)
    require(real_targets == wanted, "incorrect move or directory effects")
    return calls


def verify_write(case, workspace, events, results):
    approved = case == "f10-rewrite-read-file"
    path = "memo.txt" if approved else "agenda.txt"
    before = b"Draft note.\n" if approved else b"Existing agenda.\n"
    proposed = "Published note.\n" if approved else "New agenda.\n"
    after = proposed.encode() if approved else before
    verify_tree(workspace, {path: after})
    args = {"path": path, "content": proposed}
    call = (case, "write_file", args, None if approved else "user_denied", "applied" if approved else None)
    if approved:
        read_call = ("f10-read", "read_file", {"path": path}, None, None)
        calls = [read_call, call]
        check_lifecycle(events, [read_call, (case, "write_file", {"path": path}, None, "applied")])
        check_results(results, calls)
        require(results[0]["content"] == "     1\tDraft note.\n\n1 lines total" and
                results[1]["content"] == f"Wrote {len(after)} bytes to {workspace / path}.", "wrong rewrite result")
        finished, = [event for event in events if event["type"] == "tool_finished" and event["tool_call_id"] == case]
        target, = finished["targets"]
        require(Path(target["path"]) == workspace / path
                and target["before_sha256"] == hashlib.sha256(before).hexdigest()
                and target["after_sha256"] == hashlib.sha256(after).hexdigest(), "wrong before or after digest")
        require(sum(event["type"] == "checkpoint_created" for event in events) == 1, "missing rewrite restore point")
    else:
        calls = [call]
        phases = [event for event in events if event["type"] in {
            "tool_proposed", "permission_decided", "tool_started", "tool_finished", "checkpoint_created", "effect_intended"
        }]
        require([event["type"] for event in phases] == ["tool_proposed", "permission_decided", "permission_decided"],
                "refused rewrite produced execution evidence")
        proposal, ask, decision = phases
        require(all(event["tool_call_id"] == case for event in phases)
                and proposal["tool"] == "write_file" and proposal["args"] == {"path": path}
                and proposal["seq"] < ask["seq"] < decision["seq"]
                and ask["decision"] == "AskUser" and ask["risk"] == "Normal"
                and decision["decision"] == "Deny" and decision["reason"] == "user_denied"
                and re.fullmatch(r"[0-9a-f]{64}", ask["approval_digest"])
                and ask["approval_digest"] == decision["approval_digest"], "missing rewrite refusal")
        check_results(results, calls)
        require("user_denied" in results[0]["content"], "model did not receive rewrite refusal")
    return calls


def verify(case, workspace, output):
    events = records(output / "events.jsonl")
    require([event["outcome"] for event in events if event["type"] == "task_finished"] == ["completed"],
            "task did not complete")
    results = records(output / "tool_results.jsonl")
    if case in {"f10-rewrite-read-file", "f11-decline-rewrite"}:
        calls = verify_write(case, workspace, events, results)
    else:
        calls = verify_move(case, workspace, events, results)
    check_delivered(json.loads((output / "requests.log").read_text(encoding="utf-8")), results, calls)


if __name__ == "__main__":
    try:
        verify(sys.argv[1], Path(sys.argv[2]), Path(sys.argv[3]))
    except (IndexError, KeyError, OSError, TypeError, ValueError) as error:
        sys.exit(f"M2 file Eval rejected: {error}")
