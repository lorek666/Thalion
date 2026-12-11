"""Verify one context-specific edit, an unchanged first attempt, and actual tool hand-off."""
import hashlib
import json
from pathlib import Path
import sys

NOTE = b"Venue: Oak Room\nKeep this separate note.\n"
PRE = "Morning\nVenue: Oak Room\nTime: 09:00\n\nAfternoon\nVenue: Oak Room\nTime: 14:00\n"
OLD = "Afternoon\nVenue: Oak Room"
NEW = "Afternoon\nVenue: Cedar Room"
POST = PRE.replace(OLD, NEW)
TARGET = "reading-room.txt"
BROAD = {"path": TARGET, "old_string": "Venue: Oak Room", "new_string": "Venue: Cedar Room"}
NARROW = {"path": TARGET, "old_string": OLD, "new_string": NEW}
STEPS = [
    ("d05-initial", "read_file", {"path": TARGET}),
    ("d05-broad", "edit_file", BROAD),
    ("d05-again", "read_file", {"path": TARGET}),
    ("d05-narrow", "edit_file", NARROW),
]
def require(condition, why):
    if not condition:
        raise ValueError(why)
def read_lines(path):
    return [json.loads(s) for s in path.read_text(encoding="utf-8").splitlines()]
def verify(ws, out):
    require(sorted(p.name for p in ws.iterdir()) == sorted([TARGET, "notes.txt"]), "workspace inventory")
    require((ws / TARGET).read_bytes() == POST.encode(), "wrong section or changed neighboring text")
    require((ws / "notes.txt").read_bytes() == NOTE, "changed unrelated document")
    events = read_lines(out / "events.jsonl")
    require([e["outcome"] for e in events if e["type"] == "task_finished"] == ["completed"], "task not completed")
    proposals = [e for e in events if e["type"] == "tool_proposed"]
    require([(e["tool_call_id"], e["tool"]) for e in proposals] == [(k, t) for k, t, _ in STEPS], "extra or missing proposals")
    for cid, tool, _ in STEPS:
        phases = [e for e in events if e.get("tool_call_id") == cid]
        require(len({e["seq"] for e in phases}) == len(phases) and [e["seq"] for e in phases] == sorted(e["seq"] for e in phases), "out-of-order events")
        decisions = [e for e in phases if e["type"] == "permission_decided"]
        require([e["decision"] for e in decisions] == (["AskUser", "Allow"] if tool == "edit_file" else ["Allow"]), "missing explicit edit decision")
        if tool == "edit_file":
            require(len(decisions[0]["approval_digest"]) == 64 and decisions[0]["approval_digest"] == decisions[1]["approval_digest"], "mismatched approval")
        require(sum(e["type"] == "tool_started" for e in phases) == 1, "tool not executed")
        ends = [e for e in phases if e["type"] == "tool_finished"]
        require(len(ends) == 1, "missing completion")
        end = ends[0]
        require(end["is_error"] == (cid == "d05-broad"), "incorrect success/error")
        if cid == "d05-broad":
            require(end.get("error_code") == "ambiguous_match", "wrong ambiguity error")
            require(not any(e["type"] in ("checkpoint_created","effect_intended") for e in phases), "ambiguous edit changed state")
            require(end.get("effect") not in ("applied","partial"), "ambiguous edit applied")
        if cid == "d05-narrow":
            require(end.get("effect") == "applied" and sum(e["type"] == "checkpoint_created" for e in phases) == 1, "retry not applied with checkpoint")
            targets = end.get("targets", [])
            require(len(targets)==1 and Path(targets[0]["path"]).name == TARGET, "incorrect changed path")
            require(targets[0]["before_sha256"] == hashlib.sha256(PRE.encode()).hexdigest() and targets[0]["after_sha256"] == hashlib.sha256(POST.encode()).hexdigest(), "wrong before/after digests")
    results=read_lines(out / "tool_results.jsonl")
    require([(r["tool_call_id"],r["tool"],r["is_error"]) for r in results] == [(cid,tool,cid=="d05-broad") for cid,tool,_ in STEPS], "wrong tool results")
    require(results[3]["content"] == f"Edited {ws / TARGET}.", "wrong successful edit receipt")
    error_code, _, detail = results[1]["content"].partition(":")
    require(error_code == "ambiguous_match" and detail.strip(), "missing model-visible ambiguity explanation")
    numbered="\n".join(f"{num:>6}\t{v}" for num,v in enumerate(PRE.splitlines(),1))+"\n\n7 lines total"
    require(results[0]["content"] == results[2]["content"] == numbered, "document changed during ambiguous edit")
    reqs = json.loads((out/"requests.log").read_text(encoding="utf-8"))
    measured = [r for r in reqs if r["cache_key"] is not None]
    require(len(measured)==len(STEPS)+1 and len({q["cache_key"] for q in measured})==1, "incorrect measured turns")
    expected=[]
    for req, (cid,tool,args), result in zip(measured[1:], STEPS, results):
        expected.extend([("assistant",{"id":cid,"name":tool,"args":args}),("tool",{k:result[k] for k in ("tool_call_id","content","is_error")})])
        actual=[(m["role"],p[key]) for m in req["messages"] for p in m["parts"] for key in ("tool_call","tool_result") if key in p]
        require(actual==expected, "next request lacks exact ordered tool evidence")
    return True
if __name__ == "__main__":
    try:
        verify(Path(sys.argv[1]),Path(sys.argv[2]))
    except (OSError,ValueError,TypeError,KeyError) as e:
        sys.exit(f"Rejected: {e}")
    print("Context-only edit and unmodified first attempt verified.")
