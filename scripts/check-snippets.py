#!/usr/bin/env python3
"""Fail if a code block in the docs has drifted from the tested code it is copied from.

In a doc, put `<!-- docs:NAME -->` right before a fenced block. In a test file, wrap the same code in
`docs:NAME` ... `docs:end` comment lines. The test runs in CI, so the doc shows code that compiles and works.
A first line that only names the language (`// TypeScript`, `# Python`) is ignored.

    python scripts/check-snippets.py
"""
import pathlib, re, sys, textwrap

ROOT = pathlib.Path(__file__).resolve().parents[1]
DOCS = [ROOT / "README.md", *sorted((ROOT / "docs").glob("*.md")), *sorted((ROOT / "sdk").glob("*/README.md"))]
SOURCE_DIRS = [ROOT / "sdk", ROOT / "examples"]
SOURCE_EXT = {".ts", ".py", ".java", ".cs"}
SKIP = {"node_modules", "dist", "target", "bin", "obj", "out", "__pycache__"}
LABEL = re.compile(r"^\s*(//|#)\s*(TypeScript|Python|Java|C#|\.NET)\s*$")


def norm(text: str) -> str:
    return "\n".join(l.rstrip() for l in textwrap.dedent(text).strip("\n").splitlines())


def source_regions() -> dict:
    found = {}
    for base in SOURCE_DIRS:
        for p in base.rglob("*"):
            if p.suffix not in SOURCE_EXT or SKIP & set(p.parts):
                continue
            name, lines = None, []
            for line in p.read_text(encoding="utf-8", errors="replace").splitlines():
                m = re.search(r"docs:([\w-]+)\s*$", line)
                if m and m.group(1) != "end" and name is None and re.match(r"\s*(//|#)\s*docs:", line):
                    name, lines = m.group(1), []
                elif name and re.match(r"\s*(//|#)\s*docs:end\s*$", line):
                    found.setdefault(name, []).append((p, norm("\n".join(lines))))
                    name = None
                elif name:
                    lines.append(line)
    return found


def doc_blocks():
    for d in DOCS:
        text = d.read_text(encoding="utf-8").replace("\r\n", "\n")
        for m in re.finditer(r"<!-- docs:([\w-]+) -->\n```[^\n]*\n(.*?)\n```", text, re.S):
            body = m.group(2).split("\n")
            if body and LABEL.match(body[0]):
                body = body[1:]
            yield d, m.group(1), norm("\n".join(body))


def sdk_source() -> str:
    parts = []
    for p in (ROOT / "sdk").rglob("*"):
        if p.suffix in SOURCE_EXT and not SKIP & set(p.parts) and "test" not in p.name.lower():
            parts.append(p.read_text(encoding="utf-8", errors="replace"))
    return "\n".join(parts)


def table_names() -> int:
    """The Dibs names in the docs/sdks.md tables (errors, one-line guards) must exist in the SDK sources."""
    src = sdk_source()
    bad = 0
    for line in (ROOT / "docs" / "sdks.md").read_text(encoding="utf-8").splitlines():
        if not line.startswith("|"):
            continue
        for code in re.findall(r"`([^`]+)`", line):
            for ident in re.findall(r"DibsException\.\w+|Dibs[A-Z]\w*|WithDibs|Held\b", code):
                if ident.split(".")[-1] not in src:
                    print(f"docs/sdks.md: `{ident}` is in a table but not in any SDK source")
                    bad += 1
    return bad


def main() -> int:
    regions = source_regions()
    bad = table_names()
    seen = set()
    for doc, name, body in doc_blocks():
        seen.add(name)
        if name not in regions:
            print(f"{doc.relative_to(ROOT)}: docs:{name} has no tested source (add docs:{name} ... docs:end to a test)")
            bad += 1
        elif not any(body == src for _, src in regions[name]):
            where = ", ".join(str(p.relative_to(ROOT)) for p, _ in regions[name])
            print(f"{doc.relative_to(ROOT)}: docs:{name} differs from the tested code in {where}")
            bad += 1
    for name, items in regions.items():
        if name not in seen:
            print(f"{items[0][0].relative_to(ROOT)}: docs:{name} is not used by any doc")
            bad += 1
    print(f"{len(seen)} doc snippet(s) checked" + (f", {bad} problem(s)" if bad else ", all match"))
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
