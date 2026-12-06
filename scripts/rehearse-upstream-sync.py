#!/usr/bin/env python3
"""G4 upstream sync rehearsal helper.

Verifies that:
1. Every file modified on `framework/` (`wasi` branch) relative to the base upstream tag
   is documented in `framework/DOORS.md`.
2. Optionally dry-run merges a target upstream ref/tag in a detached git worktree and
   asserts that any merge conflicts occur ONLY in files listed in `framework/DOORS.md`.
"""

from __future__ import annotations

import argparse
import re
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
FRAMEWORK = ROOT / "framework"


def expand_braces(pattern: str) -> list[str]:
    m = re.search(r"\{([^{}]+)\}", pattern)
    if not m:
        return [pattern]
    prefix = pattern[: m.start()]
    suffix = pattern[m.end() :]
    results: list[str] = []
    for part in m.group(1).split(","):
        results.extend(expand_braces(prefix + part.strip() + suffix))
    return results


def parse_doors(doors_path: Path) -> set[str]:
    text = doors_path.read_text(encoding="utf-8")
    documented: set[str] = set()
    for code in re.findall(r"`([^`]+)`", text):
        if "/" in code or code.endswith((".toml", ".lock", ".md", ".rs")) or code == ".gitignore":
            for expanded in expand_braces(code):
                documented.add(expanded.rstrip("/"))
    return documented


def is_documented(path: str, documented: set[str]) -> bool:
    if path in documented:
        return True
    parts = path.split("/")
    for i in range(1, len(parts)):
        prefix = "/".join(parts[:i])
        if prefix in documented:
            return True
    return False


def main() -> int:
    parser = argparse.ArgumentParser(description="Audit DOORS.md and rehearse upstream merge")
    parser.add_argument("--base", default="v0.1.6", help="Upstream base ref/tag (default: v0.1.6)")
    parser.add_argument("--target", default="", help="Optional upstream ref/tag to dry-run merge")
    args = parser.parse_args()

    doors_path = FRAMEWORK / "DOORS.md"
    documented = parse_doors(doors_path)

    base_sha = subprocess.check_output(
        ["git", "-C", str(FRAMEWORK), "merge-base", args.base, "HEAD"],
        text=True,
    ).strip()
    diff_out = subprocess.check_output(
        ["git", "-C", str(FRAMEWORK), "diff", "--name-status", f"{base_sha}..HEAD"],
        text=True,
    )
    undocumented: list[str] = []
    modified_count = 0
    for line in diff_out.splitlines():
        if not line.strip():
            continue
        st, path = line.split("\t", 1)
        if st == "M":
            modified_count += 1
        if not is_documented(path, documented):
            undocumented.append(f"{st} {path}")

    print(f"G4 DOORS.md audit vs {args.base} ({base_sha[:8]}): {modified_count} modified upstream files checked")
    if undocumented:
        print("ERROR: undocumented files on wasi branch:", file=sys.stderr)
        for item in undocumented:
            print(f"  {item}", file=sys.stderr)
        return 1
    print("G4 DOORS.md audit: PASS (all modified/added files documented)")

    if args.target:
        with tempfile.TemporaryDirectory(prefix="laravel-wasi-g4-") as tmp:
            wt = Path(tmp) / "wt"
            subprocess.run(
                ["git", "-C", str(FRAMEWORK), "worktree", "add", "--detach", str(wt), "HEAD"],
                check=True,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
            try:
                res = subprocess.run(
                    ["git", "-C", str(wt), "merge", "--no-commit", "--no-ff", args.target],
                    capture_output=True,
                    text=True,
                    check=False,
                )
                conflicts: list[str] = []
                if res.returncode != 0:
                    c_out = subprocess.check_output(
                        ["git", "-C", str(wt), "diff", "--name-only", "--diff-filter=U"],
                        text=True,
                    )
                    conflicts = [c.strip() for c in c_out.splitlines() if c.strip()]
                subprocess.run(
                    ["git", "-C", str(wt), "merge", "--abort"],
                    check=False,
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                )
                non_door = [c for c in conflicts if not is_documented(c, documented)]
                print(f"G4 merge rehearsal ({args.target}): {len(conflicts)} conflict(s): {conflicts or 'none'}")
                if non_door:
                    print(f"ERROR: conflicts outside DOORS.md: {non_door}", file=sys.stderr)
                    return 1
                print("G4 merge rehearsal: PASS (all conflicts inside DOORS.md)")
            finally:
                subprocess.run(
                    ["git", "-C", str(FRAMEWORK), "worktree", "remove", "--force", str(wt)],
                    check=False,
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                )

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
