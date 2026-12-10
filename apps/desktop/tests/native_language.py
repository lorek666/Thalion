"""Verify real native language selection across processes using a disposable profile."""

import argparse
from contextlib import closing
import os
from pathlib import Path
import sqlite3
import subprocess
from tempfile import TemporaryDirectory
from xml.etree import ElementTree


def verify_windows_manifest(binary, profile):
    kit = Path(os.environ["ProgramFiles(x86)"]) / "Windows Kits" / "10" / "bin"
    tools = sorted(kit.glob("10.*/x64/mt.exe"), reverse=True)
    if not tools:
        raise RuntimeError("the Windows SDK manifest tool is required for this build check")
    manifest = profile / "embedded.manifest"
    subprocess.run([tools[0], "-nologo", f"-inputresource:{binary};#1", f"-out:{manifest}"],
                   check=True, timeout=30)
    identities = ElementTree.parse(manifest).findall(".//{urn:schemas-microsoft-com:asm.v1}dependentAssembly/{urn:schemas-microsoft-com:asm.v1}assemblyIdentity")
    if not any(item.get("name") == "Microsoft.Windows.Common-Controls"
               and item.get("version") == "6.0.0.0"
               and item.get("publicKeyToken") == "6595b64144ccf1df" for item in identities):
        raise RuntimeError("executable lacks the native dialog's Common Controls v6 dependency")


def check(binary, focus_window):
    with TemporaryDirectory(prefix="thalion-language-") as temporary:
        profile = Path(temporary).resolve()
        if os.name == "nt":
            verify_windows_manifest(binary, profile)
            if os.environ.get("GITHUB_ACTIONS") == "true":
                verify_windows_manifest(binary.parent.parent / "thalion-desktop.exe", profile)
                print("Windows product and probe: embedded Common Controls v6 verified.", flush=True)
        (profile / ".thalion-language-smoke").write_bytes(b"temporary-language-probe-v1\n")
        env = dict(os.environ, THALION_SMOKE_HOME=str(profile), THALION_HOME=str(profile))

        def run(phase):
            window_args = ["--focus-window"] if focus_window and phase == "round-trip" else []
            subprocess.run([binary, phase, *window_args], check=True, timeout=90, env=env, cwd=profile)

        run("round-trip")
        database = profile / "thalion.db"
        if not database.is_file():
            raise RuntimeError("desktop did not persist the choice in its test profile")
        select = "SELECT record_version, locale FROM ui_language_preference WHERE id = 1"
        with closing(sqlite3.connect(database)) as observer:
            if observer.execute(select).fetchone() != (1, "zh-CN"):
                raise RuntimeError("first process did not save Chinese")
        run("chinese-to-english")
        run("read-english")
        with closing(sqlite3.connect(database)) as fixture:
            if fixture.execute(select).fetchone() != (1, "en"):
                raise RuntimeError("second process did not save English")
            fixture.execute("UPDATE ui_language_preference SET record_version=2, locale='future' WHERE id=1")
            fixture.commit()
        run("session-only")
        with closing(sqlite3.connect(database)) as observer:
            if observer.execute(select).fetchone() != (2, "future"):
                raise RuntimeError("an unsupported preference was changed")
        print("four native processes passed; saved languages reopened; unsupported record unchanged")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path, help="built native-language-smoke example")
    parser.add_argument("--focus-window", action="store_true", help="show and focus the probe's own Windows WebView2 for focus-event checks")
    args = parser.parse_args()
    check(args.binary.resolve(strict=True), args.focus_window)
