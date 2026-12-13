"""Evaluate the real desktop export with an isolated profile and fixed save-picker outcomes."""

import argparse
from hashlib import sha256
from http.server import ThreadingHTTPServer
import json
import os
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
from threading import Thread
from zipfile import ZIP_STORED, ZipFile

from native_organizer import Organizer, start_tls


MEMBERS = ("system.json", "capabilities.json", "events.json", "trace.json", "recent-errors.json")
EMPTY = "not_observed"


def check_archive(filename):
    raw = filename.read_bytes()
    assert len(raw) <= 8192
    with ZipFile(filename) as archive:
        assert tuple(archive.namelist()) == (*MEMBERS, "manifest.json")
        assert not archive.comment and archive.testzip() is None
        for entry in archive.infolist():
            assert not entry.extra and not entry.comment
            assert entry.compress_type == ZIP_STORED
            assert entry.date_time == (1980, 1, 1, 0, 0, 0)
        contents = {name: archive.read(name) for name in MEMBERS}
        assert json.loads(archive.read("manifest.json")) == {
            "format": "thalion-local-diagnostics-v1",
            "sha256": {name: sha256(data).hexdigest() for name, data in contents.items()},
        }
    system, capabilities, events, trace, errors = (json.loads(contents[name]) for name in MEMBERS)
    assert set(system) == {"platform", "app_version"} and system["platform"] == "macos"
    assert capabilities["coverage"] == "authorized_model_only" and capabilities["tools"] == "unsupported"
    assert set(capabilities) == {"coverage", "tools", "streaming", "long_context", "prompt_cache"}
    assert all(capabilities[key] in ("supported", "unsupported", "unknown")
               for key in ("streaming", "long_context", "prompt_cache"))
    assert events == {"coverage": "observed_rows_only", "signals": {
        "starts": "one", "completed": "one", **dict.fromkeys((
            "denials", "tool_errors", "applied", "partial", "no_effect", "undo_restores", "undo_conflicts",
            "stopped", "reported_errors",
        ), EMPTY),
    }}
    assert trace == {"coverage": "observed_rows_only", "signals": {
        "model_call": {"success": "one", "error": EMPTY, "cancelled": EMPTY},
        "tool_call": dict.fromkeys(("success", "error", "cancelled"), EMPTY),
    }}
    assert errors == {"coverage": "recent_observed_errors_only", "signals":
                      dict.fromkeys(("timeout", "connection", "permission", "other_known"), EMPTY)}
    for private in (b"sk-test-model-window", b"organizer-advice", b"127.0.0.1", b"a.jpg", b"Synthetic answer",
                    "项目".encode(), b"outside-the-prefix", b"THALION.md"):
        assert private not in raw
    return raw


def run(binary, language):
    with TemporaryDirectory(prefix="thalion-diagnostics-") as temporary, ThreadingHTTPServer(("127.0.0.1", 0), Organizer) as server:
        root = Path(temporary).resolve()
        start_tls(server, root)
        server.model = "organizer-advice"
        server.answer = f"Synthetic answer {language}"
        server.steps = 0
        server.locale = "zh-CN" if language == "zh" else "en"
        probe = root / "probe"
        probe.mkdir()
        (probe / ".thalion-language-smoke").write_bytes(b"temporary-language-probe-v1\n")
        env = dict(os.environ, THALION_HOME=str(probe), THALION_SMOKE_HOME=str(probe),
                   THALION_SMOKE_PORT=str(server.server_port), SSL_CERT_FILE=str(root / "ca.pem"),
                   SSL_CERT_DIR="", NO_PROXY="127.0.0.1", no_proxy="127.0.0.1")
        serving = Thread(target=server.serve_forever, daemon=True)
        serving.start()
        try:
            subprocess.run([binary, f"organizer-diagnostics-{language}"], env=env, cwd=probe, timeout=90, check=True)
            assert server.steps == 1
            archive = check_archive(probe / "materials" / "thalion-diagnostics.zip")
        finally:
            server.shutdown()
            serving.join()
    print("Diagnostics probe (synthetic picker, loopback model; not a system dialog): "
          f"{language}: concurrent export refused, late selection revoked, "
          "cancel left no file, occupied bytes preserved, one validated ZIP.")
    return archive


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    args = parser.parse_args()
    if sys.platform != "darwin":
        parser.error("this export probe requires macOS local-volume verification")
    executable = args.binary.resolve(strict=True)
    assert run(executable, "en") == run(executable, "zh")
    print("Diagnostics probe (synthetic picker, loopback model; not a system dialog): "
          "changing the locale and private reply preserves every ZIP byte.")
