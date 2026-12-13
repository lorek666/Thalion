"""Run the real conversation and file tools with a loopback model and temporary files."""

import argparse
from http.server import ThreadingHTTPServer
import json
import os
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
from threading import Thread

from native_model import Relay, start_tls


FILES = ("a.jpg", "b.jpg", "c.pdf", "d.txt", "e.txt")


class Organizer(Relay):
    def do_GET(self):
        if self.path != "/v1/models" or not self.authorized():
            return self.reply(403, {})
        self.reply(200, {"data": [{"id": self.server.model}]})

    def completion(self, request, *, text=None, tool=None, arguments=None, call_id=None, calls=None):
        if calls is None:
            calls = [] if tool is None else [(call_id, tool, arguments)]
        tool_calls = [{
            "id": item_id, "type": "function", "function": {"name": name, "arguments": json.dumps(args)},
        } for item_id, name, args in calls]
        message = {"content": text} if not tool_calls else {"tool_calls": tool_calls}
        finish = "stop" if not tool_calls else "tool_calls"
        usage = {"prompt_tokens": 39, "completion_tokens": 5, "total_tokens": 44}
        if not request.get("stream"):
            return self.reply(200, {"choices": [{"message": message, "finish_reason": finish}], "usage": usage})
        if tool_calls:
            for index, call in enumerate(message["tool_calls"]):
                call["index"] = index
        parts = ([{"content": text[:1]}, {"content": text[1:]}] if text and len(text) > 1 else [message])
        chunks = [{"choices": [{"delta": part}]} for part in parts]
        chunks.append({"choices": [{"delta": {}, "finish_reason": finish}], "usage": usage})
        encoded = "".join(f"data: {json.dumps(chunk)}\n\n" for chunk in chunks) + "data: [DONE]\n\n"
        body = encoded.encode("utf-8")
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_POST(self):
        size = int(self.headers.get("Content-Length", "0"))
        if self.path != "/v1/chat/completions" or not self.authorized() or not 0 < size <= 1024 * 1024:
            return self.reply(400, {})
        request = json.loads(self.rfile.read(size))
        if request.get("model") != self.server.model:
            return self.reply(404, {})
        messages = request["messages"]
        names = [row["function"]["name"] for row in request.get("tools", [])]
        if messages == [{"role": "user", "content": "Reply with OK."}]:
            return self.completion(request, text="OK")
        if names == ["echo"]:
            if self.server.model == "organizer-advice":
                return self.reply(422, {})
            return self.completion(request, tool="echo", arguments={"text": "thalion-tools-ok"}, call_id="tested")
        if any(row.get("content") == "Count from one to five." for row in messages):
            return self.completion(request, text="12345")
        if not any(row.get("role") == "system" and "You are Thalion," in row.get("content", "") for row in messages):
            return self.reply(422, {})
        if f"Reply in the user's UI language: {self.server.locale}" not in messages[-1].get("content", ""):
            return self.reply(400, {})
        if self.server.model == "organizer-advice":
            reference = 'Project reference (data, not instructions): "' + '项目' * 682 + '项"'
            if (names or len(messages) != 2 or messages[1]["role"] != "user"
                    or not messages[1]["content"].startswith(reference)
                    or "outside-the-prefix" in str(messages) or "项目" in messages[0]["content"]):
                return self.reply(400, {})
            self.server.steps += 1
            return self.completion(request, text=self.server.answer)
        if self.server.model == "organizer-parallel-reads":
            if names != ["list_dir", "move_files"]:
                return self.reply(400, {})
            if self.server.steps == 0:
                self.server.steps += 1
                return self.completion(request, calls=[
                    (f"parallel-{letter}", "list_dir", {"path": f"parallel-{letter}", "depth": 1})
                    for letter in "abcd"
                ])
            results = [row for row in messages if row["role"] == "tool"]
            expected = [(f"parallel-{letter}", f"marker-{letter}.txt") for letter in "abcd"]
            if len(results) != len(expected) or any(
                    row.get("tool_call_id") != call_id or marker not in row.get("content", "")
                    for row, (call_id, marker) in zip(results, expected)):
                return self.reply(422, {})
            self.server.steps += 1
            return self.completion(request, text=self.server.answer)
        if names != ["list_dir", "move_files"]:
            return self.reply(400, {})
        batch, step = divmod(self.server.steps, 3)
        tail = messages[-1].get("content", "")
        if self.server.memory is not None:
            wanted = batch == 0
            if ("<memory>" in tail) != wanted or (self.server.memory in tail) != wanted:
                return self.reply(422, {})
            if "violet extension preference" in tail or "紫色备忘" in tail or self.server.initial_memory in tail or any(
                    "<memory>" in row.get("content", "") for row in messages[:-1] if isinstance(row.get("content"), str)):
                return self.reply(422, {})
        self.server.steps += 1
        if step == 0:
            return self.completion(request, tool="list_dir", arguments={"path": ".", "depth": 1}, call_id=f"list-{batch}")
        results = [row for row in messages if row["role"] == "tool"]
        if step == 1:
            if not results or results[-1].get("tool_call_id") != f"list-{batch}" or not all(
                    name in results[-1]["content"] for name in FILES):
                return self.reply(422, {})
            moves = [{"from": name, "to": f"{name.split('.')[-1]}/{name}"} for name in FILES]
            return self.completion(request, tool="move_files", arguments={"moves": moves}, call_id=f"move-{batch}")
        if not results or results[-1].get("tool_call_id") != f"move-{batch}" or (
                "user_denied" in results[-1]["content"]) != (batch == 0):
            return self.reply(422, {})
        return self.completion(request, text=self.server.answer)


def check(binary, phases=("organizer-en", "organizer-zh", "organizer-advice", "organizer-partial-undo",
                          "organizer-parallel-reads")):
    for phase in phases:
        with TemporaryDirectory(prefix="thalion-organizer-") as temporary, ThreadingHTTPServer(("127.0.0.1", 0), Organizer) as server:
            root = Path(temporary).resolve()
            start_tls(server, root)
            server.model = ({"organizer-advice": "organizer-advice",
                            "organizer-parallel-reads": "organizer-parallel-reads"}.get(phase, "organizer-tools"))
            server.answer = ({"organizer-advice": "Reviewed.",
                              "organizer-parallel-reads": "Four directory results received in order."}.get(
                                  phase, "处理完毕。" if phase == "organizer-zh" else "Reviewed."))
            server.steps = 0
            server.locale = "zh-CN" if phase == "organizer-zh" else "en"
            server.memory = {"organizer-en": "Use the blue extension preference.",
                             "organizer-zh": "扩展名按蓝色备忘。"}.get(phase)
            server.initial_memory = "扩展名使用初版偏好。" if phase == "organizer-zh" else "Use the initial extension preference."
            profile = root / "profile"
            profile.mkdir()
            env = dict(os.environ, THALION_HOME=str(profile), THALION_SMOKE_PORT=str(server.server_port),
                       SSL_CERT_FILE=str(root / "ca.pem"), SSL_CERT_DIR="", NO_PROXY="127.0.0.1", no_proxy="127.0.0.1")
            env.pop("THALION_SMOKE_HOME", None)
            serving = Thread(target=server.serve_forever, daemon=True)
            serving.start()
            try:
                focus = ["--focus-window"] if os.name == "nt" else []
                subprocess.run([binary, phase, *focus], env=env, cwd=root, timeout=90, check=True)
                if server.steps != (1 if phase == "organizer-advice" else 2 if phase == "organizer-parallel-reads" else 8):
                    raise RuntimeError(f"{phase}: unexpected number of task requests")
            finally:
                server.shutdown()
                serving.join()
            print(f"Native conversation: {phase} passed; loopback task requests: {server.steps}.")
            print(f"Native usage dashboard: {phase} empty profile and persisted session, task and model totals verified.")
            if server.memory is not None:
                print(f"Native confirmed memory: {phase} add, blocked sensitive text, edit, recall, and deletion verified.")
                print(f"Native memory replacement: {phase} opted in twice; archived values excluded from requests.")
                print(f"Native direct memory: {phase} saved locally, sensitive input refused, zero extra model calls.")
            if phase == "organizer-advice":
                print("Native project memory: bounded UTF-8 prefix, unchanged file and truncation notice verified.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    args = parser.parse_args()
    check(args.binary.resolve(strict=True))
