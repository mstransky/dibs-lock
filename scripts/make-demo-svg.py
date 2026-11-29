#!/usr/bin/env python3
"""Records the quick-start demo as an animated terminal SVG (docs/img/demo.svg) from real command output.

    python scripts/make-demo-svg.py --dibsd target/release/dibsd --dibs target/release/dibs

It starts a throwaway `dibsd --dev` on a free port, runs the commands below, and writes each line of the real output
into an SVG that types them out one after another (CSS only, so it plays inside a README image). Nothing is invented:
if a command changes its output, run this again.
"""
import argparse
import os
import re
import socket
import subprocess
import sys
import time
from xml.sax.saxutils import escape

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
MAX_COLS = 108


def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def run(cmd, env):
    p = subprocess.run(cmd, capture_output=True, text=True, env=env, cwd=ROOT)
    return [ln for ln in (p.stdout + p.stderr).splitlines() if ln.strip()]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--dibsd", required=True)
    ap.add_argument("--dibs", required=True)
    ap.add_argument("--out", default=os.path.join(ROOT, "docs", "img", "demo.svg"))
    args = ap.parse_args()

    args.dibsd, args.dibs = os.path.abspath(args.dibsd), os.path.abspath(args.dibs)
    addr = f"127.0.0.1:{free_port()}"
    server = subprocess.Popen([args.dibsd, "--dev", "--listen", addr], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    env = dict(os.environ, DIBS_ADDR=addr, DIBS_ENDPOINT=addr, PYTHONPATH=os.path.join(ROOT, "sdk", "python"))
    try:
        time.sleep(1.5)
        demo = "examples/two-agents-python/demo.py"
        steps = [
            ("dibs acquire order/42 --actor ana --kind human --no-wait", [args.dibs, "acquire", "order/42", "--actor", "ana", "--kind", "human", "--no-wait"], 99),
            ("dibs acquire order/42 --actor agent-1 --kind autonomous --no-wait", [args.dibs, "acquire", "order/42", "--actor", "agent-1", "--kind", "autonomous", "--no-wait"], 99),
            ("dibs status order/42", [args.dibs, "status", "order/42"], 99),
            ("python demo.py            # two agents, no Dibs", [sys.executable, demo], 2),
            ("python demo.py --dibs     # the same two agents, with Dibs", [sys.executable, demo, "--dibs"], 2),
        ]
        lines = []  # (kind, text)
        for shown, cmd, keep in steps:
            lines.append(("cmd", shown))
            for ln in run(cmd, env)[:keep]:
                lines.append(("bad" if "LOST" in ln else "ok" if "survived" in ln else "out", ln))
    finally:
        server.kill()

    lines = [(k, re.sub(r"\d{9,}", "...", t)) for k, t in lines]
    lines = [(k, t if len(t) <= MAX_COLS else t[: MAX_COLS - 1] + "…") for k, t in lines]

    lh, top, w = 24, 56, 1000
    h = top + lh * len(lines) + 28
    total = 1.0 * len(lines) + 5  # seconds per loop
    css = []
    body = []
    for i, (kind, text) in enumerate(lines):
        start = (i * 1.0 + 0.5) / total * 100
        fade = start + 0.8
        css.append(f".l{i}{{animation:l{i} {total:.1f}s infinite}}@keyframes l{i}{{0%,{start:.2f}%{{opacity:0}}{fade:.2f}%,94%{{opacity:1}}98%,100%{{opacity:0}}}}")
        y = top + lh * i
        if kind == "cmd":
            body.append(f'<text class="l{i} cmd" x="24" y="{y}"><tspan class="pr">$ </tspan>{escape(text)}</text>')
        else:
            body.append(f'<text class="l{i} {kind}" x="24" y="{y}">{escape(text)}</text>')

    svg = f'''<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {w} {h}" width="{w}" height="{h}" role="img" aria-labelledby="t d">
  <title id="t">Dibs in a terminal</title>
  <desc id="d">Ana takes a record, an agent is told it is busy and who owns it, then two agents edit one record: without Dibs one edit is lost, with Dibs both survive.</desc>
  <style>
    text {{ font-family: ui-monospace, "Cascadia Mono", Menlo, Consolas, "DejaVu Sans Mono", monospace; font-size: 15px; fill: #d6dde5; white-space: pre; }}
    .cmd {{ fill: #ffffff; font-weight: 700; }} .pr {{ fill: #6fbf73; }} .out {{ fill: #aeb9c5; }}
    .ok {{ fill: #6fbf73; }} .bad {{ fill: #ff7b72; }} .bar {{ fill: #98a3b0; font-size: 13px; }}
    {"".join(css)}
    @media (prefers-reduced-motion: reduce) {{ text {{ animation: none !important; opacity: 1 !important; }} }}
  </style>
  <rect x="0" y="0" width="{w}" height="{h}" rx="12" fill="#161b22"/>
  <rect x="0" y="0" width="{w}" height="36" rx="12" fill="#21262d"/><rect x="0" y="24" width="{w}" height="12" fill="#21262d"/>
  <circle cx="22" cy="18" r="6" fill="#ff5f56"/><circle cx="42" cy="18" r="6" fill="#ffbd2e"/><circle cx="62" cy="18" r="6" fill="#27c93f"/>
  <text class="bar" x="{w // 2}" y="23" text-anchor="middle">dibsd --dev</text>
  {chr(10).join("  " + b for b in body)}
</svg>
'''
    with open(args.out, "w", encoding="utf-8", newline="\n") as f:
        f.write(svg)
    print(f"wrote {args.out}: {len(lines)} lines, {total:.0f}s loop")


if __name__ == "__main__":
    main()
