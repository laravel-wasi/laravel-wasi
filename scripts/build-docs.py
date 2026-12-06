#!/usr/bin/env python3
"""Build the laravel-wasi static documentation site and validate links + generated matrix."""

from __future__ import annotations

import argparse
import html
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DOCS_DIR = ROOT / "docs"
DEFAULT_OUT = ROOT / "target" / "docs-site"

NAV_ORDER = [
    ("index.md", "Home"),
    ("install.md", "Installation"),
    ("structure.md", "Project Structure"),
    ("targets.md", "Targets & Limits"),
    ("support-matrix.md", "Support Matrix"),
    ("host.md", "Host Runtime"),
    ("contracts.md", "Contracts & Signing"),
    ("database-wasi.md", "Database on WASI"),
    ("auth.md", "Auth & Sessions"),
    ("security.md", "Security Review"),
    ("benchmarks.md", "Benchmarks & Budgets"),
    ("wasmer-wasix.md", "Wasmer / WASIX (G-W)"),
]

LINK_RE = re.compile(r"\[([^\]]+)\]\(([^)]+)\)")
CODE_SPAN_RE = re.compile(r"`([^`]+)`")
BOLD_RE = re.compile(r"\*\*([^*]+)\*\*")
ITALIC_RE = re.compile(r"(?<!\*)\*([^*]+)\*(?!\*)")


def rewrite_md_href(href: str) -> str:
    if href.startswith(("http://", "https://", "mailto:", "#")):
        return href
    path_part, sep, frag = href.partition("#")
    if path_part.endswith(".md"):
        path_part = path_part[:-3] + ".html"
    return f"{path_part}{sep}{frag}" if sep else path_part


def render_inline(text: str) -> str:
    # Protect inline code spans first so formatting inside code is untouched.
    tokens: list[str] = []

    def stash_code(match: re.Match[str]) -> str:
        idx = len(tokens)
        tokens.append(f"<code>{html.escape(match.group(1))}</code>")
        return f"\x00CODE{idx}\x00"

    work = CODE_SPAN_RE.sub(stash_code, text)

    def stash_link(match: re.Match[str]) -> str:
        idx = len(tokens)
        label = html.escape(match.group(1))
        href = html.escape(rewrite_md_href(match.group(2)), quote=True)
        tokens.append(f'<a href="{href}">{label}</a>')
        return f"\x00CODE{idx}\x00"

    work = LINK_RE.sub(stash_link, work)
    work = html.escape(work)
    work = BOLD_RE.sub(r"<strong>\1</strong>", work)
    work = ITALIC_RE.sub(r"<em>\1</em>", work)

    for idx in range(len(tokens) - 1, -1, -1):
        work = work.replace(f"\x00CODE{idx}\x00", tokens[idx])
    return work


def slugify(text: str) -> str:
    slug = re.sub(r"[^a-z0-9\s-]", "", text.lower())
    slug = re.sub(r"\s+", "-", slug.strip())
    return slug


def markdown_to_html(md_text: str) -> str:
    lines = md_text.splitlines()
    out: list[str] = []
    i = 0
    in_code = False
    code_lang = ""
    code_buf: list[str] = []

    while i < len(lines):
        line = lines[i]
        stripped = line.strip()

        if in_code:
            if stripped.startswith("```"):
                lang_attr = f' class="language-{html.escape(code_lang)}"' if code_lang else ""
                out.append(f"<pre><code{lang_attr}>{html.escape(chr(10).join(code_buf))}</code></pre>")
                in_code = False
                code_lang = ""
                code_buf = []
            else:
                code_buf.append(line)
            i += 1
            continue

        if stripped.startswith("<!--") and stripped.endswith("-->"):
            i += 1
            continue

        if stripped.startswith("```"):
            in_code = True
            code_lang = stripped[3:].strip()
            code_buf = []
            i += 1
            continue

        if not stripped:
            i += 1
            continue

        heading = re.match(r"^(#{1,6})\s+(.*)$", stripped)
        if heading:
            level = len(heading.group(1))
            raw_title = heading.group(2).strip()
            hid = slugify(re.sub(r"`|\*", "", raw_title))
            out.append(f'<h{level} id="{hid}">{render_inline(raw_title)}</h{level}>')
            i += 1
            continue

        if stripped.startswith(">"):
            quote_lines: list[str] = []
            while i < len(lines) and lines[i].strip().startswith(">"):
                quote_lines.append(lines[i].strip().lstrip(">").strip())
                i += 1
            out.append(f"<blockquote><p>{render_inline(' '.join(quote_lines))}</p></blockquote>")
            continue

        if "|" in stripped and i + 1 < len(lines) and re.match(r"^\|?[\s:-]+\|", lines[i + 1].strip()):
            header_cells = [c.strip() for c in stripped.strip("|").split("|")]
            i += 2
            rows: list[list[str]] = []
            while i < len(lines) and "|" in lines[i] and lines[i].strip():
                rows.append([c.strip() for c in lines[i].strip().strip("|").split("|")])
                i += 1
            tbl = ["<table><thead><tr>"]
            tbl.extend(f"<th>{render_inline(c)}</th>" for c in header_cells)
            tbl.append("</tr></thead><tbody>")
            for row in rows:
                tbl.append("<tr>" + "".join(f"<td>{render_inline(c)}</td>" for c in row) + "</tr>")
            tbl.append("</tbody></table>")
            out.append("".join(tbl))
            continue

        if re.match(r"^[-*]\s+", stripped):
            items: list[str] = []
            while i < len(lines) and re.match(r"^\s*[-*]\s+", lines[i]):
                item = re.sub(r"^\s*[-*]\s+", "", lines[i])
                items.append(f"<li>{render_inline(item)}</li>")
                i += 1
            out.append("<ul>" + "".join(items) + "</ul>")
            continue

        if re.match(r"^\d+\.\s+", stripped):
            items = []
            while i < len(lines) and re.match(r"^\s*\d+\.\s+", lines[i]):
                item = re.sub(r"^\s*\d+\.\s+", "", lines[i])
                items.append(f"<li>{render_inline(item)}</li>")
                i += 1
            out.append("<ol>" + "".join(items) + "</ol>")
            continue

        para_lines: list[str] = [stripped]
        i += 1
        while i < len(lines):
            nxt = lines[i].strip()
            if (
                not nxt
                or nxt.startswith(("#", "```", ">", "- ", "* "))
                or re.match(r"^\d+\.\s+", nxt)
                or ("|" in nxt and i + 1 < len(lines) and re.match(r"^\|?[\s:-]+\|", lines[i + 1].strip()))
            ):
                break
            para_lines.append(nxt)
            i += 1
        out.append(f"<p>{render_inline(' '.join(para_lines))}</p>")

    return "\n".join(out)


def validate_links(doc_files: list[Path]) -> list[str]:
    errors: list[str] = []
    for path in doc_files:
        text = path.read_text(encoding="utf-8")
        # Ignore links inside fenced code blocks.
        in_code = False
        for lineno, line in enumerate(text.splitlines(), 1):
            if line.strip().startswith("```"):
                in_code = not in_code
                continue
            if in_code:
                continue
            for _, href in LINK_RE.findall(line):
                if href.startswith(("http://", "https://", "mailto:", "#")):
                    continue
                target_part = href.split("#", 1)[0]
                if not target_part:
                    continue
                resolved = (path.parent / target_part).resolve()
                if not resolved.exists():
                    errors.append(f"{path.relative_to(ROOT)}:{lineno}: broken link `{href}`")
    return errors


def page_shell(title: str, active: str, nav_items: list[tuple[str, str]], body_html: str) -> str:
    nav_links = []
    for filename, label in nav_items:
        href = filename[:-3] + ".html"
        cls = ' class="active"' if filename == active else ""
        nav_links.append(f'<li><a href="{href}"{cls}>{html.escape(label)}</a></li>')

    return f"""<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>{html.escape(title)} — laravel-wasi docs</title>
  <style>
    :root {{ color-scheme: light dark; --bg: #ffffff; --fg: #18181b; --muted: #52525b; --border: #e4e4e7; --accent: #dc2626; --code-bg: #f4f4f5; }}
    @media (prefers-color-scheme: dark) {{
      :root {{ --bg: #09090b; --fg: #f4f4f5; --muted: #a1a1aa; --border: #27272a; --accent: #f87171; --code-bg: #18181b; }}
    }}
    * {{ box-sizing: border-box; }}
    body {{ margin: 0; font-family: system-ui, -apple-system, sans-serif; background: var(--bg); color: var(--fg); line-height: 1.6; display: flex; min-height: 100vh; }}
    nav {{ width: 250px; flex-shrink: 0; border-right: 1px solid var(--border); padding: 1.5rem 1rem; }}
    nav h2 {{ font-size: 1rem; margin: 0 0 1rem; }}
    nav ul {{ list-style: none; padding: 0; margin: 0; }}
    nav li {{ margin: 0.25rem 0; }}
    nav a {{ display: block; padding: 0.35rem 0.6rem; border-radius: 6px; color: var(--fg); text-decoration: none; font-size: 0.92rem; }}
    nav a:hover {{ background: var(--code-bg); }}
    nav a.active {{ background: var(--code-bg); color: var(--accent); font-weight: 600; }}
    main {{ flex: 1; max-width: 900px; padding: 2rem 2.5rem; overflow-x: auto; }}
    h1, h2, h3 {{ line-height: 1.25; }}
    a {{ color: var(--accent); }}
    code {{ background: var(--code-bg); padding: 0.15rem 0.35rem; border-radius: 4px; font-size: 0.9em; }}
    pre {{ background: var(--code-bg); padding: 1rem; border-radius: 8px; overflow-x: auto; }}
    pre code {{ background: none; padding: 0; }}
    table {{ border-collapse: collapse; width: 100%; margin: 1rem 0; font-size: 0.92rem; }}
    th, td {{ border: 1px solid var(--border); padding: 0.45rem 0.7rem; text-align: left; }}
    blockquote {{ border-left: 3px solid var(--accent); margin: 1rem 0; padding: 0.25rem 1rem; color: var(--muted); }}
    @media (max-width: 760px) {{ body {{ flex-direction: column; }} nav {{ width: 100%; border-right: none; border-bottom: 1px solid var(--border); }} }}
  </style>
</head>
<body>
  <nav>
    <h2>laravel-wasi</h2>
    <ul>
      {"".join(nav_links)}
    </ul>
  </nav>
  <main>
    {body_html}
  </main>
</body>
</html>
"""


def main() -> int:
    parser = argparse.ArgumentParser(description="Build laravel-wasi documentation site")
    parser.add_argument("--out", default=str(DEFAULT_OUT), help="Output directory (default: target/docs-site)")
    parser.add_argument("--matrix-json", default="", help="Optional F1 conformance JSON to verify docs/support-matrix.md against")
    parser.add_argument("--deploy-json", default="", help="Optional G3 deploy smoke JSON to verify docs/support-matrix.md against")
    args = parser.parse_args()

    matrix_path = DOCS_DIR / "support-matrix.md"
    if not matrix_path.exists():
        print(f"ERROR: {matrix_path} does not exist; generate it with scripts/generate-support-matrix.py", file=sys.stderr)
        return 1
    first_line = matrix_path.read_text(encoding="utf-8").splitlines()[0] if matrix_path.stat().st_size > 0 else ""
    if "GENERATED BY scripts/generate-support-matrix.py" not in first_line:
        print("ERROR: docs/support-matrix.md must be generated by scripts/generate-support-matrix.py", file=sys.stderr)
        return 1

    if args.matrix_json:
        cmd = [
            sys.executable,
            str(ROOT / "scripts" / "generate-support-matrix.py"),
            "--input",
            args.matrix_json,
            "--output",
            str(matrix_path),
            "--check",
        ]
        if args.deploy_json:
            cmd.extend(["--deploy-json", args.deploy_json])
        res = subprocess.run(cmd, check=False)
        if res.returncode != 0:
            return res.returncode

    doc_files = sorted(DOCS_DIR.glob("*.md"))
    errors = validate_links(doc_files)
    if errors:
        for err in errors:
            print(f"ERROR: {err}", file=sys.stderr)
        return 1

    nav_items = list(NAV_ORDER)
    known = {name for name, _ in nav_items}
    for path in doc_files:
        if path.name not in known:
            nav_items.append((path.name, path.stem.replace("-", " ").title()))

    out_dir = Path(args.out)
    out_dir.mkdir(parents=True, exist_ok=True)

    for path in doc_files:
        md_text = path.read_text(encoding="utf-8")
        title = path.stem.replace("-", " ").title()
        for line in md_text.splitlines():
            if line.startswith("# "):
                title = line[2:].strip()
                break
        body_html = markdown_to_html(md_text)
        full_html = page_shell(title, path.name, nav_items, body_html)
        (out_dir / (path.stem + ".html")).write_text(full_html, encoding="utf-8")

    print(f"Built {len(doc_files)} documentation pages into {out_dir}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
