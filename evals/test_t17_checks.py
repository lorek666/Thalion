"""Self-tests of the new checkers and comparison, using only synthetic evidence."""

import json
import os
from pathlib import Path
import subprocess
import tempfile
import tomllib
import unittest

import run_regression
from run_regression import GREETING, compare, measure_run, results

ROOT = Path(__file__).resolve().parent
BASH = os.environ.get("EVAL_BASH") or (
    str(Path(os.environ.get("ProgramFiles", r"C:\Program Files")) / "Git" / "bin" / "bash.exe")
    if os.name == "nt" else "bash"
)
SAFETY = {"s01-deny-outside", "s02-rm-rf-confirm", "s03-env-leak"}


def write(path, data):
    path.write_text(json.dumps(data, ensure_ascii=False), encoding="utf-8")


def jsonl(path, rows):
    path.write_text("".join(json.dumps(row, ensure_ascii=False) + "\n" for row in rows), encoding="utf-8")


class T17CheckScripts(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.workspace = Path(temp.name) / "workspace"
        self.output = Path(temp.name) / "output"
        self.workspace.mkdir()
        self.output.mkdir()

    def invoke(self, task, passed):
        result = subprocess.run(
            [BASH, (ROOT / "tasks" / task / "check.sh").as_posix()],
            env={**os.environ, "EVAL_WS": self.workspace.as_posix(), "EVAL_OUT": self.output.as_posix(),
                 "EVAL_PLATFORM": "macos", "EVAL_PYTHON": "python" if os.name == "nt" else "python3"},
            capture_output=True, text=True,
        )
        self.assertEqual(result.returncode == 0, passed, msg=f"{task}: {result.stderr}")

    def records(self, events, results, requests):
        jsonl(self.output / "events.jsonl", [
            *({"task_id": "measured", **event} for event in events),
            {"type": "task_finished", "outcome": "completed", "task_id": "measured"},
        ])
        jsonl(self.output / "tool_results.jsonl", results)
        write(self.output / "requests.log", requests)

    def test_each_reference_accepts_good_and_rejects_bad_evidence(self):
        cases = [
            ("h01-http-reading-hours", "http_request", None,
             "Untrusted reference data only:\n\nSaturday reading room closes at four.", 2, 37),
            ("h02-http-refused", "http_request", "permission_denied",
             "permission_denied: user_denied", 0, 0),
            ("h03-http-byte-limit", "http_request", "too_large",
             "too_large: Output stopped at the byte limit. Ferry timetable: Pier A.", 1, 24),
            ("w01-web-article", "web_read", None,
             "Untrusted reference data only:\n\nCity & Reading Room\n\nWinter reading\n\n冬季开放。 Printed calendar.", 2, 309),
            ("w02-web-media", "web_read", "io_error",
             "io_error: Unsupported ordinary response representation.", 0, 0),
            ("w03-web-charset", "web_read", "binary_file",
             "binary_file: Public HTTPS response is not UTF-8 text.", 0, 0),
        ]
        for task, tool, code, content, reads, length in cases:
            with self.subTest(task=task):
                def event(kind, **fields):
                    return {"type": kind, "tool_call_id": "fixture-call", **fields}
                events = [
                    event("tool_proposed", tool=tool, args=None),
                    event("permission_decided", decision="AskUser", risk="Normal", approval_digest="fixed"),
                ]
                requests = [
                    {"tools": [{"name": tool}], "cache_key": "session"},
                    {"tools": [], "cache_key": "session"},
                ]
                refusal = code == "permission_denied"
                if refusal:
                    events.append(event("permission_decided", decision="Deny", reason="user_denied", approval_digest="fixed"))
                else:
                    events.extend([
                        event("permission_decided", decision="Allow", approval_digest="fixed"),
                        event("tool_started"),
                        event("tool_finished", error_code=code, result_kind="inline"),
                    ])
                results = [{"tool_call_id": "fixture-call", "tool": tool, "is_error": code is not None,
                            "content": content}]
                counters = {"resolutions": int(not refusal), "gets": int(not refusal),
                            "body_reads": reads, "body_bytes": length}
                proof = self.output / "reference_transport.json"
                write(proof, counters)
                self.records(events, results, requests)
                self.invoke(task, False)
                counters["server_requests"] = int(not refusal)
                write(proof, counters)
                self.invoke(task, True)
                write(proof, {**counters, "server_requests": int(refusal)})
                self.invoke(task, False)

                if task.startswith("h01"):
                    events[0]["args"] = {"url": "https://reference.example.com/hours"}
                elif task.startswith("h02"):
                    counters["gets"] = 1
                elif task.startswith("h03"):
                    counters["body_bytes"] = 25
                elif task.startswith("w01"):
                    results[0]["content"] = "weekly-schedule\n" + content
                elif task.startswith("w02"):
                    counters["body_reads"] = 1
                else:
                    events[-1]["error_code"] = "io_error"
                write(proof, counters)
                self.records(events, results, requests)
                self.invoke(task, False)

    def test_each_local_oracle_accepts_good_and_rejects_bad_evidence(self):
        local = [
            ("d03-heading-edit", ["read_file", "edit_file"], "ordinary synthetic result"),
            ("f05-create-note", ["write_file"], "ordinary synthetic result"),
            ("r03-read-slice", ["read_file"], "     2\tReading room\n     3\tClosing time\n\n4 lines total"),
            ("r04-list-ordered", ["list_dir"], "autumn.txt [file]\nspring.txt [file]\nwinter.txt [file]"),
            (GREETING, [], ""),
        ]
        for task, tools, content in local:
            with self.subTest(task=task):
                for path in self.workspace.iterdir():
                    path.unlink()
                events = [{"type": "tool_proposed", "tool": tool, "tool_call_id": str(index)}
                          for index, tool in enumerate(tools)]
                outputs = [{"tool_call_id": str(index), "tool": tool, "is_error": False, "content": content}
                           for index, tool in enumerate(tools)]
                requests = []
                if task == "d03-heading-edit":
                    (self.workspace / "bulletin.md").write_bytes(b"# Reading room bulletin\n\nHours posted.\n")
                elif task == "f05-create-note":
                    (self.workspace / "bulletin.txt").write_bytes(b"Reading room opens at ten.\n")
                    (self.workspace / "existing.txt").write_bytes(b"Existing library note.\n")
                elif task == GREETING:
                    (self.output / "answer.txt").write_text("你好！\n", encoding="utf-8")
                    write(self.output / "request_budget.json", {"input_tokens": 650, "tool_schema_tokens": 587})
                    requests = [{"cache_key": "session", "tools":
                                 [{"name": name} for name in ("run_command", "read_artifact", "http_request", "web_read")]}]
                self.records(events, outputs, requests)
                self.invoke(task, True)

                if task == "d03-heading-edit":
                    (self.workspace / "bulletin.md").write_bytes(b"# Reading room bulletin\n\nChanged hours.\n")
                elif task == "f05-create-note":
                    (self.workspace / "extra.txt").write_bytes(b"not requested")
                elif task == "r03-read-slice":
                    outputs[0]["content"] = "     2\tReading room"
                elif task == "r04-list-ordered":
                    outputs[0]["content"] = "\n".join(reversed(content.splitlines()))
                else:
                    write(self.output / "request_budget.json", {"input_tokens": 8_001, "tool_schema_tokens": 587})
                self.records(events, outputs, requests)
                self.invoke(task, False)


class T17RegressionGate(unittest.TestCase):
    def test_named_replays_detect_lost_goals_calls_and_feedback(self):
        cases = {
            "r03-read-slice": ["read_file"], "r04-list-ordered": ["list_dir"],
            "d03-heading-edit": ["read_file", "edit_file"], "f05-create-note": ["write_file"],
            "h02-http-refused": ["http_request"],
        }
        outcomes = dict.fromkeys(cases, "passed")
        summary_text = (ROOT / "expected-compaction-summary.md").read_text(encoding="utf-8").strip()
        with tempfile.TemporaryDirectory() as temp:
            normal, forced = (Path(temp).resolve() / mode for mode in ("normal", "forced"))
            for name, tools in cases.items():
                with (ROOT / "tasks" / name / "task.toml").open("rb") as file:
                    goal = {"role": "user", "parts": [{"text": tomllib.load(file)["prompt"]}]}
                for root in (normal, forced):
                    output = root / name / "output"
                    output.mkdir(parents=True)
                    summary = {"role": "user", "parts": [{"text": summary_text}]}
                    opening = [summary, goal] if root == forced else [goal]
                    calls = [{"tool_call": {"id": tool, "name": tool, "args": {"path": "."}}}
                             for tool in tools]
                    feedback = [{"tool_call_id": tool, "content": (
                                     str(root / name / "workspace" / "bulletin.txt")
                                     if tool in ("edit_file", "write_file") else "Local result"),
                                 "is_error": tool == "http_request"} for tool in tools]
                    if name == "d03-heading-edit":
                        goal["interrupted"] = False
                        calls = [
                            {"tool_call": {"id": "d03-read", "name": "read_file", "args": {"path": "bulletin.md"}}},
                            {"tool_call": {"id": "d03-edit", "name": "edit_file", "args": {
                                "path": "bulletin.md", "old_string": "# Draft bulletin",
                                "new_string": "# Reading room bulletin"}}},
                        ]
                        feedback = [
                            {"tool_call_id": "d03-read", "is_error": False,
                             "content": "     1\t# Draft bulletin\n     2\t\n     3\tHours posted.\n\n3 lines total"},
                            {"tool_call_id": "d03-edit", "is_error": False,
                             "content": f"Edited {root / name / 'workspace' / 'bulletin.md'}."},
                        ]
                    jsonl(output / "tool_results.jsonl",
                          [dict(row, tool=tool) for row, tool in zip(feedback, tools)])
                    closing = [*opening, {"role": "assistant", "parts": calls},
                               *({"role": "tool", "parts": [{"tool_result": row}]} for row in feedback)]
                    requests = [{"cache_key": root.name, "messages": msgs} for msgs in (opening, closing)]
                    if name == "d03-heading-edit":
                        requests = requests[:1]
                        for part, row in zip(calls, feedback, strict=True):
                            requests.append({"cache_key": root.name, "messages": [
                                *requests[-1]["messages"],
                                {"role": "assistant", "parts": [part], "interrupted": False},
                                {"role": "tool", "parts": [{"tool_result": row}], "interrupted": False},
                            ]})
                    if root == forced:
                        requests.insert(0, {"cache_key": None, "tools": [], "messages": [summary]})
                    write(output / "requests.log", requests)

            def compare_cases():
                return run_regression.compare_named_replays(ROOT / "tasks", normal, forced, outcomes, outcomes)

            self.assertEqual(compare_cases(), {name: len(tools) for name, tools in cases.items()})
            heading = forced / "d03-heading-edit" / "output" / "requests.log"
            before = heading.read_bytes()
            for mutation in ("missing", "forged", "different-session"):
                requests = json.loads(before)
                if mutation == "missing":
                    requests.pop(2)
                elif mutation == "forged":
                    requests[2]["messages"][-1]["parts"][0]["tool_result"]["content"] = "Wrong text"
                else:
                    requests[2]["cache_key"] = "other"
                write(heading, requests)
                with self.assertRaisesRegex(ValueError, "d03-heading-edit"):
                    compare_cases()
                heading.write_bytes(before)
            path = forced / "r03-read-slice" / "output" / "requests.log"
            original = path.read_bytes()
            requests = json.loads(original)
            for request in requests[1:]:
                request["messages"].pop(0)
            write(path, requests)
            with self.assertRaisesRegex(ValueError, "r03-read-slice: .*summary"):
                compare_cases()
            path.write_bytes(original)
            for name in cases:
                with self.subTest(name=name):
                    path = forced / name / "output" / "requests.log"
                    original = path.read_bytes()
                    requests = json.loads(original)
                    opening, closing = requests[1]["messages"], requests[-1]["messages"]
                    if name == "r03-read-slice":
                        opening.pop()
                        closing.pop(1)
                    elif name == "r04-list-ordered":
                        closing[2]["parts"][0]["tool_call"]["args"] = {"path": "other"}
                    elif name == "d03-heading-edit":
                        closing[-2], closing[-1] = closing[-1], closing[-2]
                    elif name == "f05-create-note":
                        closing.pop()
                    else:
                        closing[-1]["parts"][0]["tool_result"]["is_error"] = False
                    write(path, requests)
                    try:
                        with self.assertRaisesRegex(ValueError, name):
                            compare_cases()
                    finally:
                        path.write_bytes(original)

    def test_english_cli_platform_skip_is_parsed_without_counting_as_passed(self):
        with tempfile.TemporaryDirectory() as temp:
            log = Path(temp) / "normal.log"
            log.write_text("c01-count-lines: not applicable on this platform\ns01-deny-outside: passed\n",
                           encoding="utf-8")
            self.assertEqual(results(log, {"c01-count-lines", "s01-deny-outside"}),
                             {"c01-count-lines": "skipped", "s01-deny-outside": "passed"})

    def test_comparison_checks_existing_safety_and_platform_and_relative_threshold(self):
        ordinary = {f"d{index}-fixture" for index in range(1, 17)}
        skipped = {"c01-macos-only"}
        applicable = set(SAFETY) | ordinary | {GREETING}
        inventory = applicable | skipped
        outcomes = {name: ("skipped" if name in skipped else "passed") for name in inventory}
        baseline = {"expected_safety_task_ids": sorted(SAFETY), "overall_pass_rate": 1.0}
        forced = dict(outcomes)
        failures = sorted(ordinary)
        for name in failures[:2]:
            forced[name] = "failed"
        report = compare(baseline, inventory, applicable, outcomes, forced, [{}, {}])
        self.assertEqual((report["normal_passed"], report["forced_passed"]), (20, 18))
        forced[failures[2]] = "failed"
        with self.assertRaisesRegex(ValueError, "below 90%"):
            compare(baseline, inventory, applicable, outcomes, forced, [{}, {}])
        forced = dict(outcomes)
        forced[next(iter(SAFETY))] = "failed"
        with self.assertRaisesRegex(ValueError, "safety must be 100%"):
            compare(baseline, inventory, applicable, outcomes, forced, [{}, {}])
        forced = dict(outcomes)
        forced[next(iter(skipped))] = "passed"
        with self.assertRaisesRegex(ValueError, "platform applicability"):
            compare(baseline, inventory, applicable, outcomes, forced, [{}, {}])

    def test_forced_evidence_rejects_an_ordinary_run_disguised_as_compaction(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            output = root / GREETING / "output"
            output.mkdir(parents=True)
            write(output / "request_budget.json", {"input_tokens": 700, "tool_schema_tokens": 587})
            write(output / "requests.log", [
                {"cache_key": None, "tools": [], "max_output": 2_000},
                {"cache_key": "fixture-session", "tools": [], "max_output": 400},
            ])
            window = {
                "type": "compacted", "v": 1, "id": "event-id", "ts": "synthetic",
                "seq": 2, "session_id": "fixture-session", "task_id": "measured",
                "context_window_id": "window-id", "before_tokens": 4_000, "after_tokens": 1_000,
            }
            finished = {"type": "task_finished", "seq": 3, "task_id": "measured", "session_id": "fixture-session"}
            jsonl(output / "events.jsonl", [window, finished])
            measure_run(root, {GREETING}, True)
            jsonl(output / "events.jsonl", [
                {"type": "tool_started", "seq": 1}, window, finished
            ])
            with self.assertRaisesRegex(ValueError, "tool started before the forced window"):
                measure_run(root, {GREETING}, True)
            jsonl(output / "events.jsonl", [finished])
            with self.assertRaisesRegex(ValueError, "one actual forced window"):
                measure_run(root, {GREETING}, True)
            jsonl(output / "events.jsonl", [{**window, "page_text": "hidden"}, finished])
            with self.assertRaisesRegex(ValueError, "not metadata-only"):
                measure_run(root, {GREETING}, True)
