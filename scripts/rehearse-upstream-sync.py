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


def parse_doors_text(text: str) -> set[str]:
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


UPSTREAM_URL = "https://github.com/laravel/rust-framework.git"
DEFAULT_BASE = "e67594d1f2f941b69cd873c1f20aee96cce907c7"  # laravel/rust-framework v0.3.0


def resolve_commit(ref: str) -> str:
    res = subprocess.run(
        ["git", "-C", str(FRAMEWORK), "rev-parse", "--verify", f"{ref}^{{commit}}"],
        capture_output=True,
        text=True,
        check=False,
    )
    if res.returncode != 0:
        raise RuntimeError(
            f"ref {ref!r} not found in {FRAMEWORK}; fetch upstream tags first with:\n"
            f"  git -C framework fetch {UPSTREAM_URL} --tags"
        )
    return res.stdout.strip()


def main() -> int:
    parser = argparse.ArgumentParser(description="Audit DOORS.md and rehearse upstream merge")
    parser.add_argument(
        "--base",
        default=DEFAULT_BASE,
        help=f"Upstream base commit/tag (default: {DEFAULT_BASE[:8]}, v0.3.0)",
    )
    parser.add_argument("--target", default="", help="Optional upstream ref/tag to dry-run merge")
    args = parser.parse_args()

    if not (FRAMEWORK / ".git").exists():
        print(
            f"ERROR: submodule {FRAMEWORK} is not initialized; run:\n"
            "  git submodule update --init --recursive",
            file=sys.stderr,
        )
        return 1

    try:
        base_sha = resolve_commit(args.base)
    except RuntimeError as exc:
        print(f"ERROR: {exc}", file=sys.stderr)
        return 1

    # Ensure --base is actually merged into HEAD rather than silently auditing an older ancestor.
    anc = subprocess.run(
        ["git", "-C", str(FRAMEWORK), "merge-base", "--is-ancestor", base_sha, "HEAD"],
        check=False,
    )
    if anc.returncode != 0:
        print(
            f"ERROR: --base {args.base} ({base_sha[:8]}) is not an ancestor of framework HEAD",
            file=sys.stderr,
        )
        return 1

    # Read DOORS.md from HEAD so uncommitted working-tree edits cannot mask missing entries.
    doors_text = subprocess.check_output(
        ["git", "-C", str(FRAMEWORK), "show", "HEAD:DOORS.md"],
        text=True,
    )
    documented = parse_doors_text(doors_text)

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
        try:
            target_sha = resolve_commit(args.target)
        except RuntimeError as exc:
            print(f"ERROR: {exc}", file=sys.stderr)
            return 1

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
                    ["git", "-C", str(wt), "merge", "--no-commit", "--no-ff", target_sha],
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
                    if not conflicts:
                        print(
                            f"ERROR: git merge {args.target} failed without recording conflicts: {res.stderr.strip()}",
                            file=sys.stderr,
                        )
                        return 1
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
