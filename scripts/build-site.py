#!/usr/bin/env python3
"""Builds the GitLab Pages site: copies docs/ to a staging folder, points links that leave docs/ (examples, SDK
READMEs, source files) at the repository on GitLab, then runs mkdocs.

    python scripts/build-site.py            # writes public/

Needs `pip install mkdocs-material`. CI runs it in the `pages` job.
"""
import os
import re
import shutil
import subprocess
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
REPO = os.environ.get("DIBS_REPO_URL", "https://gitlab.com/mstransky/dibs-lock")
BRANCH = os.environ.get("DIBS_BRANCH", "main")
DOCS = os.path.join(ROOT, "docs")
STAGE = os.path.join(ROOT, ".site-src")
LINK = re.compile(r"(\]\()([^)\s#]+)(#[^)\s]*)?(\))")


def rewrite(md_path, text):
    here = os.path.dirname(md_path)

    def fix(m):
        target = m.group(2)
        if re.match(r"[a-z][a-z0-9+.-]*:", target) or target.startswith("/"):
            return m.group(0)  # a URL or an absolute path
        full = os.path.normpath(os.path.join(here, target))
        if full.startswith(DOCS + os.sep) and (os.path.exists(full)):
            return m.group(0)  # stays inside the site
        rel = os.path.relpath(full, ROOT).replace(os.sep, "/")
        if rel.startswith(".."):
            return m.group(0)
        kind = "tree" if os.path.isdir(full) else "blob"
        return f"{m.group(1)}{REPO}/-/{kind}/{BRANCH}/{rel}{m.group(3) or ''}{m.group(4)}"

    return LINK.sub(fix, text)


def main():
    shutil.rmtree(STAGE, ignore_errors=True)
    shutil.copytree(DOCS, STAGE)
    for dirpath, _, files in os.walk(DOCS):
        for name in files:
            if not name.endswith(".md"):
                continue
            src = os.path.join(dirpath, name)
            dst = os.path.join(STAGE, os.path.relpath(src, DOCS))
            with open(src, encoding="utf-8", newline="") as f:
                text = f.read()
            with open(dst, "w", encoding="utf-8", newline="") as f:
                f.write(rewrite(src, text))
    out = os.path.join(ROOT, "public")
    shutil.rmtree(out, ignore_errors=True)
    code = subprocess.call([sys.executable, "-m", "mkdocs", "build", "-f", os.path.join(ROOT, "mkdocs.yml"), "-d", out])
    shutil.rmtree(STAGE, ignore_errors=True)
    sys.exit(code)


if __name__ == "__main__":
    main()
