#!/usr/bin/env python3
"""Check that the Rust CLI locale files have the same translation keys."""

from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
LOCALES = ROOT / "crates" / "thalion-cli" / "locales"


def load_keys(path):
    parents = []
    keys = set()
    for line_number, raw_line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
        if not raw_line.strip() or raw_line.lstrip().startswith("#"):
            continue
        indent = len(raw_line) - len(raw_line.lstrip(" "))
        key, separator, value = raw_line.strip().partition(":")
        if not separator or not key:
            raise ValueError(f"{path}:{line_number}: expected a key-value entry")
        while parents and parents[-1][0] >= indent:
            parents.pop()
        full_key = ".".join([parent for _, parent in parents] + [key])
        if value.strip():
            if full_key in keys:
                raise ValueError(f"{path}:{line_number}: duplicate key {full_key}")
            keys.add(full_key)
        else:
            parents.append((indent, key))
    return keys


def main():
    english = load_keys(LOCALES / "en.yml")
    chinese = load_keys(LOCALES / "zh-CN.yml")
    if english != chinese:
        missing_english = sorted(chinese - english)
        missing_chinese = sorted(english - chinese)
        raise SystemExit(
            "i18n key mismatch: "
            f"missing in en={missing_english}, missing in zh-CN={missing_chinese}"
        )
    print(f"i18n keys match: {len(english)} in zh-CN and en")


if __name__ == "__main__":
    main()
