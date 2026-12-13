#!/usr/bin/env python3
"""Prepend a release section to the module changelog.

The module updater renders whatever ``update.json:changelog`` points at, so the
file has to be refreshed for every release. Keeping the newest section on top
lets the publish job prepend automatically instead of relying on manual edits.
"""

import argparse
import pathlib
import sys

HEADER = "# 更新日志"


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--path", required=True, type=pathlib.Path)
    parser.add_argument("--tag", required=True)
    parser.add_argument("--section-file", required=True, type=pathlib.Path)
    args = parser.parse_args()

    section = args.section_file.read_text(encoding="utf-8").strip()
    if not section:
        print("empty section; nothing to do", file=sys.stderr)
        return 0

    existing = args.path.read_text(encoding="utf-8") if args.path.exists() else HEADER + "\n"
    if any(line.strip() == f"## {args.tag}" for line in existing.splitlines()):
        print(f"{args.path} already contains {args.tag}")
        return 0

    lines = existing.splitlines()
    if lines and lines[0].startswith("# "):
        head, body = lines[0], lines[1:]
    else:
        head, body = HEADER, lines
    body_text = "\n".join(body).strip("\n")

    parts = [head, "", f"## {args.tag}", "", section]
    if body_text:
        parts += ["", body_text]
    args.path.write_text("\n".join(parts) + "\n", encoding="utf-8")
    print(f"prepended {args.tag} to {args.path}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
