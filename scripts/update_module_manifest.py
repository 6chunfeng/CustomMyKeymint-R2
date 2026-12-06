#!/usr/bin/env python3
"""Refresh the Magisk update manifest from a built module package."""

from __future__ import annotations

import argparse
import json
import re
from pathlib import Path

PACKAGE_PATTERN = re.compile(
    r"^CustomMyKeymint-(?P<version>[0-9.]+)-(?P<count>\d+)-(?P<hash>[0-9a-f]+)"
    r"(?:-dirty)?-release\.zip$"
)
# Must match build.py: the manager compares versionCode, and the bare commit count
# starts below the 290 the upstream module shipped.
VERSION_CODE_BASE = 1000


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--manifest", required=True)
    parser.add_argument("--zip-name", required=True)
    parser.add_argument("--tag", required=True)
    parser.add_argument("--repo", required=True)
    parser.add_argument("--changelog-branch", default="changelog")
    args = parser.parse_args()

    match = PACKAGE_PATTERN.match(args.zip_name)
    if match is None:
        raise SystemExit(f"unexpected package name: {args.zip_name}")

    manifest = Path(args.manifest)
    data = json.loads(manifest.read_text(encoding="utf-8")) if manifest.is_file() else {}
    data["version"] = args.tag
    data["versionCode"] = VERSION_CODE_BASE + int(match.group("count"))
    data["zipUrl"] = (
        f"https://github.com/{args.repo}/releases/download/{args.tag}/{args.zip_name}"
    )
    data["changelog"] = (
        f"https://raw.githubusercontent.com/{args.repo}/{args.changelog_branch}/changelog.md"
    )
    manifest.write_text(
        json.dumps(data, indent=2, ensure_ascii=False) + "\n", encoding="utf-8"
    )
    print(f"update.json -> {data['version']} (versionCode {data['versionCode']})")


if __name__ == "__main__":
    main()
