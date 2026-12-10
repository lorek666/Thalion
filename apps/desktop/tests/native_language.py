"""Verify real native language selection across processes using a disposable profile."""

import argparse
from contextlib import closing
import os
from pathlib import Path
import sqlite3
import subprocess
from tempfile import TemporaryDirectory


def check(binary):
    with TemporaryDirectory(prefix="thalion-language-") as temporary:
        profile = Path(temporary).resolve()
        (profile / ".thalion-language-smoke").write_bytes(b"temporary-language-probe-v1\n")
        env = dict(os.environ, THALION_SMOKE_HOME=str(profile), THALION_HOME=str(profile))

        def run(phase):
            subprocess.run([binary, phase], check=True, timeout=90, env=env, cwd=profile)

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
    check(parser.parse_args().binary.resolve(strict=True))
