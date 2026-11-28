"""Notes API with Dibs as a sidecar (Python, standard library only).

The same API as examples/notes-sidecar-react-ts/server/src/index.ts, so the React screen in ../notes-sidecar-react-ts/web
works against it unchanged. People edit through a session (one Dibs hold per person and note, kept alive by the tab's
pings); agents and jobs hold the note for one write and wait in line.

On top of that, what you add when humans, agents and jobs all edit at once (the "advanced" part of the TypeScript
example): a live view per open page (/events, server-sent events), urgency (X-Urgency: high), short work cutting in
(X-Work: short), promotion by a person (/promote) and the order with reasons (/queue).

    python server.py            # needs dibsd on $DIBS_ENDPOINT or 127.0.0.1:7878, and sdk/python on the path
"""
import json
import os
import re
import select
import socket
import sys
import threading
import time
from http import HTTPStatus
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlparse

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "sdk", "python"))
import dibs_lock as dibs
from dibs_lock.api import DibsApi

NOTES = {}                                    # stand-in for your database: id -> {"text", "version"}
DB = threading.Lock()                         # makes the version check and the write one step, as a database would
SESSIONS = {}                                 # (actor id, note id) -> [lease, last_seen]
SESSION_IDLE = 30.0
ROUTE = re.compile(r"^/api/notes/([^/]+)(?:/(claim|release|queue|promote|events))?$")


def note(id):
    return NOTES.get(id, {"text": "", "version": 0})


class Api(BaseHTTPRequestHandler):
    client = None                             # set by make_server

    # Stand-in for your real authentication. Take the actor from the session, never from a header you do not trust.
    def actor(self):
        # (the live stream cannot send headers, so it passes ?user= and ?kind=)
        q = parse_qs(urlparse(self.path).query)
        return dibs.Actor(self.headers.get("x-user") or q.get("user", ["anonymous"])[0],
                          self.headers.get("x-user-kind") or q.get("kind", ["human"])[0])

    def reply(self, status, body, headers=None):
        data = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        for k, v in (headers or {}).items():
            self.send_header(k, v)
        self.end_headers()
        self.wfile.write(data)

    def refuse(self, e):
        if isinstance(e, dibs.DibsBusy):
            owner = e.owner and {"id": e.owner.id, "kind": e.owner.kind}
            return self.reply(423, {"error": "locked", "owner": owner}, {"Retry-After": str(max(1, -(-e.expires_in_ms // 1000)))})
        if isinstance(e, dibs.DibsWaitTimeout):
            return self.reply(423, {"error": "locked"})                       # still held after the whole wait
        if isinstance(e, (dibs.DibsUnavailable, dibs.DibsProtocolError)):
            return self.reply(503, {"error": "dibs_unavailable"})             # fail closed
        raise e

    def dispatch(self, method):
        m = ROUTE.match(self.path.split("?")[0])
        if not m:
            return self.reply(404, {"error": "not_found"})
        id, sub = m.groups()
        try:
            actor = self.actor()
        except ValueError as e:
            return self.reply(400, {"error": "bad_actor_kind", "hint": str(e)})
        try:
            handler = {("GET", None): self.read, ("GET", "claim"): self.claim_of, ("POST", "claim"): self.claim,
                       ("POST", "release"): self.release, ("PUT", None): self.write, ("GET", "queue"): self.queue,
                       ("POST", "promote"): self.promote, ("GET", "events"): self.events}.get((method, sub))
            if handler is None:
                return self.reply(405, {"error": "method_not_allowed"})
            handler(id, actor)
        except (dibs.DibsError) as e:
            self.refuse(e)

    do_GET = lambda self: self.dispatch("GET")
    do_POST = lambda self: self.dispatch("POST")
    do_PUT = lambda self: self.dispatch("PUT")

    def read(self, id, actor):
        self.reply(200, {"id": id, **note(id)})

    # who is editing right now. Separate from the note, so reading a note never needs Dibs.
    def claim_of(self, id, actor):
        rec = self.client.status(f"note/{id}")
        owner = rec and rec.get("owner")
        self.reply(200, {"claim": owner and {"by": owner["actor"]["id"], "kind": owner["actor"]["kind"]}})

    def claim(self, id, actor):                # start (or keep alive) an edit session
        k = (actor.id, id)
        s = SESSIONS.get(k)
        if s and not s[0].is_lost:
            s[1] = time.monotonic()
        else:
            # queue=False, so the person is told at once who has it. The hold lasts 15 s without the backend and is renewed for you.
            SESSIONS[k] = [self.client.hold(f"note/{id}", queue=False, window=15, actor=actor), time.monotonic()]
        self.reply(200, {"claim": {"by": actor.id, "kind": actor.kind}})

    def release(self, id, actor):
        s = SESSIONS.pop((actor.id, id), None)
        if s:
            s[0].release()
        self.reply(200, {"ok": True})

    # who is next, and why (urgent, aged, cut_in, fifo)
    def queue(self, id, actor):
        self.reply(200, {"queue": self.client.queue(f"note/{id}")})

    # a person moves a waiting agent or job up; Dibs audits it and every open page sees the new order at once
    def promote(self, id, actor):
        key = f"note/{id}"
        who = str(self.body().get("actor", ""))
        waiter = next((w for w in self.client.queue(key) if w["actor"] == who), None)
        if waiter is None:
            return self.reply(404, {"error": "not waiting"})
        self.client.reprioritize(key, waiter["token"], "high", actor)
        self.reply(200, {"ok": True, "queue": self.client.queue(key)})

    # the live view: one stream per open page, fed by a Dibs observer (read presence). The SDK's DibsApi already
    # speaks the stream; your own code only decides who may open it.
    def events(self, id, actor):
        reply = DibsApi(self.client).handle("GET", "/observe", {"key": [f"note/{id}"]}, None, actor)
        self.send_response(reply.status)
        for k, v in reply.headers.items():
            self.send_header(k, v)
        self.end_headers()
        try:
            for chunk in reply.stream:
                self.wfile.write(chunk)
                self.wfile.flush()
        except OSError:
            pass                               # the page went away
        finally:
            reply.stream.close()
        self.close_connection = True

    def body(self):
        return json.loads(self.rfile.read(int(self.headers.get("content-length", 0)) or 0) or b"{}")

    # write. Your version check stays: Dibs orders writers, it does not make a write correct.
    def write(self, id, actor):
        try:
            sent = int(self.headers.get("if-match", "").strip('"'))
        except ValueError:
            return self.reply(428, {"error": "send If-Match with the version you read"})
        text = str(self.body().get("text", ""))

        def save(lease=None):
            with DB:
                cur = note(id)
                if cur["version"] != sent:
                    return self.reply(409, {"error": "stale", "version": cur["version"]})
                NOTES[id] = {"text": text, "version": cur["version"] + 1}
                if lease:
                    lease.report(cur["version"] + 1, ["text"])
                self.reply(200, NOTES[id])

        s = SESSIONS.get((actor.id, id))
        if s:                                  # the person is in an edit session: they already hold the note
            if s[0].is_lost:
                return self.reply(409, {"error": "your edit session ended; reload"})
            s[1] = time.monotonic()
            return save()
        # an agent or a job: hold it for this one write, wait up to 10 s in line. `X-Urgency: high` goes ahead of normal
        # waiters; `X-Work: short` (a one-field patch) may cut in under a cap; a caller that hangs up leaves the line.
        gone = threading.Event()
        threading.Thread(target=self.watch_hangup, args=(gone,), daemon=True).start()
        try:
            lease = self.client.hold(f"note/{id}", window=10, wait_timeout=10, actor=actor, cancel=gone, intent=["text"],
                                     urgency="high" if self.headers.get("x-urgency") == "high" else "normal",
                                     short=self.headers.get("x-work") == "short")
        except dibs.DibsCancelled:
            return                             # the caller is gone: nobody to answer
        finally:
            gone.set()                         # stops the hang-up watcher
        with lease:
            if lease.is_lost:
                return self.reply(409, {"error": "hold ended; retry"})
            save(lease)

    def watch_hangup(self, gone):
        """Set `gone` when the caller closes its end while we wait (the request body is already read)."""
        while not gone.is_set():
            r, _, _ = select.select([self.connection], [], [], 0.2)
            if r:
                try:
                    if not self.connection.recv(1, socket.MSG_PEEK):
                        gone.set()
                except OSError:
                    gone.set()
                return

    def log_message(self, *a):
        pass


def reap():
    while True:
        time.sleep(5)
        for k, s in list(SESSIONS.items()):
            if s[0].is_lost or time.monotonic() - s[1] > SESSION_IDLE:
                SESSIONS.pop(k, None)
                s[0].release()


def make_server(client, host="127.0.0.1", port=3000):
    handler = type("Handler", (Api,), {"client": client})
    threading.Thread(target=reap, daemon=True).start()
    return ThreadingHTTPServer((host, port), handler)


if __name__ == "__main__":
    c = dibs.connect()                         # $DIBS_ENDPOINT, else 127.0.0.1:7878; fails at startup if Dibs is not there
    print("notes api on 127.0.0.1:3000")
    make_server(c).serve_forever()
