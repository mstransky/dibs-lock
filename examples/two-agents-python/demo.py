"""Two "agents" edit one shared record. Run it without and with Dibs and compare.

No LLM is involved: each agent reads the record, "thinks" for a moment (a sleep, standing in for a model call or a
slow tool) and writes its change back. That read, think, write gap is where concurrent agents lose each other's work.

    python demo.py            # without Dibs: one edit is usually lost
    python demo.py --dibs     # with Dibs (dibsd must be running): both edits survive

Needs only the standard library, plus the Python SDK (`pip install -e sdk/python` from the repository root) for --dibs.
"""
import argparse
import json
import os
import tempfile
import threading
import time

RECORD = os.path.join(tempfile.gettempdir(), "dibs-two-agents-record.json")


def read():
    with open(RECORD) as f:
        return json.load(f)


def write(doc):
    with open(RECORD, "w") as f:
        json.dump(doc, f)


def edit(name, field, think):
    """The agent's whole job: read the record, think, write it back with its own field added."""
    doc = read()
    time.sleep(think)
    doc[field] = f"set by {name}"
    write(doc)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--dibs", action="store_true", help="take a Dibs hold around each edit")
    ap.add_argument("--endpoint", default=os.environ.get("DIBS_ENDPOINT", "127.0.0.1:7878"))
    args = ap.parse_args()

    write({"title": "Quarterly report"})
    guard = lambda name: _nothing()
    if args.dibs:
        import dibs_lock as dibs

        dibs.connect(args.endpoint)
        guard = lambda name: dibs.hold("report/42", actor=name, window=10)

    def agent(name, field):
        with guard(name):
            edit(name, field, think=0.5)

    started = time.time()
    agents = [threading.Thread(target=agent, args=("agent-a", "summary")),
              threading.Thread(target=agent, args=("agent-b", "tags"))]
    for t in agents:
        t.start()
    for t in agents:
        t.join()

    final = read()
    lost = [f for f in ("summary", "tags") if f not in final]
    print(f"{'with' if args.dibs else 'without'} Dibs, {time.time() - started:.1f}s: {final}")
    print("LOST EDIT: " + ", ".join(lost) if lost else "both edits survived")
    if args.dibs:
        print("The second agent waited its turn instead of overwriting the first.")
    else:
        print("Both agents read the same starting record, so the later write erased the earlier one.")
    print("(Dibs orders the work. Your own write should still carry a version check: see docs/design.md.)")


class _nothing:
    def __enter__(self):
        return self

    def __exit__(self, *a):
        return False


if __name__ == "__main__":
    main()
