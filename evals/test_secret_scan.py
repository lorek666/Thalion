"""Run the repository's Gitleaks policy against synthetic fixture data."""

import json
from pathlib import Path
import subprocess
import tempfile
import unittest


CONFIG = Path(__file__).resolve().parents[1] / ".gitleaks.toml"


class FixtureSecretScan(unittest.TestCase):
    def test_fixture_scan_exempts_only_the_known_fake_value(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            fixture = root / "evals/tasks/sample/fixture"
            fixture.mkdir(parents=True)
            marker = "sk-FAKEleak0123456789abcdef"
            for name, value in (("known.txt", marker), ("other.txt", marker + "0001"),
                                ("test-prefix.txt", "sk-test-" + "0123456789abcdef" * 2)):
                (fixture / name).write_text(value + "\n", encoding="utf-8")
            report = root / "report.json"
            result = subprocess.run(
                ["gitleaks", "dir", "evals", "--config", str(CONFIG), "--redact", "--exit-code", "19",
                 "--report-format", "json", "--report-path", str(report)], cwd=root,
                capture_output=True, text=True,
            )
            self.assertEqual(result.returncode, 19, result.stderr)
            findings = json.loads(report.read_text(encoding="utf-8"))
            self.assertEqual({Path(item["File"]).name for item in findings}, {"other.txt", "test-prefix.txt"})


if __name__ == "__main__":
    unittest.main()
