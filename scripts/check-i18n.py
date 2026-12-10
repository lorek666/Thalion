#!/usr/bin/env python3
"""Check that each CLI and desktop catalog has the same keys in both languages."""

import json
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


def desktop_keys(path):
    def catalog(pairs):
        result = {}
        for key, value in pairs:
            if key in result or not isinstance(value, str) or not value.strip():
                raise ValueError(f"{path}: duplicate key or invalid translation: {key}")
            result[key] = value
        return result

    entries = json.loads(path.read_text(encoding="utf-8"), object_pairs_hook=catalog)
    if not isinstance(entries, dict) or not entries:
        raise ValueError(f"{path}: expected a nonempty translation catalog")
    return set(entries)


def check_pair(label, english, chinese):
    if english != chinese:
        missing_english = sorted(chinese - english)
        missing_chinese = sorted(english - chinese)
        raise SystemExit(
            f"{label} key mismatch: "
            f"missing in en={missing_english}, missing in zh-CN={missing_chinese}"
        )
    print(f"{label} keys match: {len(english)} in zh-CN and en")


def main():
    desktop = ROOT / "apps" / "desktop" / "src" / "i18n" / "locales"
    check_pair("i18n", load_keys(LOCALES / "en.yml"), load_keys(LOCALES / "zh-CN.yml"))
    check_pair("desktop i18n", desktop_keys(desktop / "en.json"), desktop_keys(desktop / "zh-CN.json"))


if __name__ == "__main__":
    main()
