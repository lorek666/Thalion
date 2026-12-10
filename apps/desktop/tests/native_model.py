"""Drive the shipped model page against a loopback HTTPS relay with a synthetic key."""

import argparse
from contextlib import closing
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import sqlite3
import ssl
import subprocess
import sys
from tempfile import TemporaryDirectory
from threading import Thread


class Relay(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def reply(self, status, data):
        payload = json.dumps(data).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)

    def authorized(self):
        return self.headers.get("Authorization") == "Bearer sk-test-model-window"

    def do_GET(self):
        if self.path != "/v1/models" or not self.authorized():
            return self.reply(403, {})
        self.server.discoveries += 1
        self.reply(200, {"data": [{"id": f"fixture-{number:02}"} for number in range(1, 11)]})

    def do_POST(self):
        size = int(self.headers.get("Content-Length", "0"))
        if self.path != "/v1/chat/completions" or not self.authorized() or not 0 < size <= 1024 * 1024:
            return self.reply(400, {})
        request = json.loads(self.rfile.read(size))
        if request.get("model") != "manual-chat-only":
            return self.reply(404, {})
        if request.get("messages") == [{"role": "user", "content": "Reply with OK."}]:
            self.server.chats += 1
            return self.reply(200, {"choices": [{"message": {"content": "OK"}, "finish_reason": "stop"}]})
        self.server.checks += 1
        self.reply(422, {})


def start_tls(server, folder):
    def openssl(*args):
        subprocess.run(["openssl", *args], cwd=folder, check=True, capture_output=True, timeout=30)

    openssl("req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1", "-subj", "/CN=Thalion fixture CA",
            "-addext", "basicConstraints=critical,CA:TRUE", "-keyout", "ca.key", "-out", "ca.pem")
    openssl("req", "-newkey", "rsa:2048", "-nodes", "-subj", "/CN=localhost", "-keyout", "server.key", "-out", "leaf.csr")
    (folder / "leaf.ext").write_text("basicConstraints=CA:FALSE\nextendedKeyUsage=serverAuth\nsubjectAltName=IP:127.0.0.1\n", encoding="ascii")
    openssl("x509", "-req", "-in", "leaf.csr", "-CA", "ca.pem", "-CAkey", "ca.key", "-CAcreateserial",
            "-days", "1", "-extfile", "leaf.ext", "-out", "server.pem")
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.load_cert_chain(folder / "server.pem", folder / "server.key")
    server.socket = context.wrap_socket(server.socket, server_side=True)


def check(binary, publish):
    if publish and os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted":
        raise RuntimeError("Only a disposable hosted runner may write the synthetic system credential")
    with TemporaryDirectory(prefix="thalion-model-test-") as temporary, ThreadingHTTPServer(("127.0.0.1", 0), Relay) as server:
        folder = Path(temporary).resolve()
        profile = folder / "profile"
        profile.mkdir()
        (profile / ".thalion-language-smoke").write_bytes(b"temporary-language-probe-v1\n")
        start_tls(server, folder)
        server.discoveries = server.chats = server.checks = 0
        env = dict(os.environ, THALION_SMOKE_HOME=str(profile), THALION_HOME=str(profile),
                   THALION_SMOKE_PORT=str(server.server_port), SSL_CERT_FILE=str(folder / "ca.pem"),
                   SSL_CERT_DIR="", NO_PROXY="127.0.0.1", no_proxy="127.0.0.1")
        serving = Thread(target=server.serve_forever, daemon=True)
        serving.start()
        try:
            for phase in (["model-save", "model-reopen"] if publish else ["model-check"]):
                subprocess.run([binary, phase], check=True, timeout=90, env=env, cwd=profile)
                with closing(sqlite3.connect(profile / "thalion.db")) as reader:
                    current = reader.execute("SELECT length(selection_ref) FROM desktop_model_selection").fetchall()
                if current != ([(16,)] if publish else []):
                    raise RuntimeError("Unexpected saved selection")
            if server.discoveries != (2 if publish else 1) or server.chats != 1 or server.checks < 4:
                raise RuntimeError("Unexpected relay request counts")
        finally:
            server.shutdown()
            serving.join()
        print(f"Native model page: {server.discoveries} catalogs, local search, manual ID and chat-only fallback verified.")
        if publish:
            print("Confirmed selection and blank-key reuse verified across native processes on the disposable runner.")
        else:
            print("Left without saving; no selection was published.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--publish-on-disposable-runner", action="store_true")
    options = parser.parse_args()
    check(options.binary.resolve(strict=True), options.publish_on_disposable_runner)
    subprocess.run([sys.executable, Path(__file__).with_name("native_organizer.py"),
                    options.binary.resolve(strict=True)], check=True)
