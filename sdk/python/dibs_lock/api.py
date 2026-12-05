"""The whole Dibs client as a small HTTP API, for a page, an agent or a script that talks to your backend.

Off unless you ask. With the web middleware::

    app = DibsASGI(app, rules, expose="read")          # or "all"; WSGI the same: DibsWSGI(app, rules, expose="all")

``read`` serves ``/dibs/ping``, ``status``, ``status-many``, ``queue``, ``outcome``, ``poll`` and the live
``observe`` stream (server-sent events). ``all`` adds ``hold`` (with a lease you heartbeat and release),
``reprioritize``, ``request-turn`` (a waiter asks the owner for a turn), ``leases/{id}/decline``, ``policy`` and the offline reservations (``leases/{id}/reserve``, ``reservations/extend``,
``reservations/release``; ``GET reservation`` is in ``read``). The routes, bodies and events are in ``docs/sdk-spec.md`` ("Exposed API").
Your own authentication goes in front: Dibs does not check who may call these routes.

A lease taken over HTTP lives here; this object renews it with Dibs and releases it when the caller stops sending
heartbeats for ``lease_ttl`` seconds, or the lease is lost.
"""
from __future__ import annotations

import json
import queue as _queue
import secrets
import threading
import time
from typing import Any, Dict, Iterator, List, Optional

from . import (Actor, Client, DibsBusy, DibsError, DibsProtocolError, DibsUnavailable, DibsWaitTimeout, KINDS)

__all__ = ["DibsApi", "Reply"]

_ROUTES = {"ping", "status", "status-many", "queue", "outcome", "poll", "observe",
           "hold", "leases", "reservation", "reservations", "reprioritize", "request-turn", "policy"}


class Reply:
    """A status, headers and a JSON body; or, when ``stream`` is set, an iterator of server-sent-event bytes
    (blocks between events; call ``close()`` on it when the reader is gone)."""

    def __init__(self, status: int, body: Optional[dict] = None, headers: Optional[Dict[str, str]] = None,
                 stream: Optional[Iterator[bytes]] = None):
        self.status, self.body, self.headers, self.stream = status, body, headers or {}, stream

    def bytes(self) -> bytes:
        return json.dumps(self.body).encode()


def _err(status: int, code: str, hint: str, headers: Optional[dict] = None) -> Reply:
    return Reply(status, {"error": code, "code": code, "hint": hint}, headers)


def _owner_of(rec: Optional[dict]) -> Optional[str]:
    o = (rec or {}).get("owner")
    return ((o or {}).get("actor") or {}).get("id")


class DibsApi:
    def __init__(self, client: Client, mode: str = "read", lease_ttl: float = 30.0):
        if mode not in ("read", "all"):
            raise ValueError("mode must be 'read' or 'all'")
        self.client, self.mode, self.lease_ttl = client, mode, lease_ttl
        self._held: Dict[str, list] = {}  # id -> [lease, owner id, last heartbeat]
        self._lock = threading.Lock()
        self._reaper: Optional[threading.Thread] = None
        self._stop = threading.Event()

    # ---- routing ---------------------------------------------------------------------

    @staticmethod
    def is_route(sub_path: str) -> bool:
        return sub_path.strip("/").split("/")[0] in _ROUTES

    def handle(self, method: str, sub_path: str, query: Dict[str, List[str]], body: Optional[bytes],
               actor: Actor) -> Reply:
        """``sub_path`` is the path after your prefix, e.g. ``/status``; ``query`` maps a name to its values."""
        try:
            return self._route(method.upper(), sub_path.strip("/").split("/"), query, body, actor)
        except DibsBusy as b:
            return Reply(423, {"error": "locked", "code": "locked", "key": b.key,
                               "owner": b.owner and {"id": b.owner.id, "kind": b.owner.kind},
                               "expires_in_ms": b.expires_in_ms, "queue_depth": b.queue_depth,
                               "hint": "another actor owns this record; retry after expires_in_ms, or send queue:true to wait in line."},
                         {"Retry-After": str(max(1, -(-b.expires_in_ms // 1000)))})
        except DibsWaitTimeout:
            return _err(423, "wait_timeout", "the record stayed busy for the whole wait; retry shortly.", {"Retry-After": "1"})
        except DibsUnavailable:
            return _err(503, "dibs_unavailable", "the Dibs server cannot be reached (fail closed); retry shortly.", {"Retry-After": "1"})
        except DibsProtocolError as e:
            return _err(409, e.code, e.hint or e.message or e.code)
        except (ValueError, KeyError, TypeError) as e:
            return _err(400, "bad_request", str(e.args[0]) if e.args else "bad request")
        except DibsError as e:
            return _err(500, "dibs_error", str(e))

    def _route(self, method: str, p: List[str], q: Dict[str, List[str]], body: Optional[bytes], actor: Actor) -> Reply:
        c = self.client
        if p[0] in ("ping", "status", "status-many", "queue", "outcome", "observe"):
            if method != "GET":
                return _wrong_method("GET")
            if p[0] == "ping":
                return Reply(200, c.ping())
            if p[0] == "status":
                return Reply(200, {"record": c.status(_one(q, "key"))})
            if p[0] == "status-many":
                return Reply(200, {"records": c.status_many(q.get("key", []))})
            if p[0] == "queue":
                return Reply(200, {"queue": c.queue(_one(q, "key"))})
            if p[0] == "outcome":
                return Reply(200, {"outcome": c.outcome(_one(q, "idempotency_key"))})
            fields = [f.strip() for v in q.get("fields", []) for f in v.split(",") if f.strip()]
            return Reply(200, None, {"Content-Type": "text/event-stream", "Cache-Control": "no-cache",
                                     "X-Accel-Buffering": "no"}, self._observe(_one(q, "key"), fields, actor))
        if p[0] == "reservation":
            if method != "GET":
                return _wrong_method("GET")
            x = c.reservation(_one(q, "key"))
            return Reply(200, {"reservation": x and {
                "key": x.key, "token": x.token, "expires_at": x.expires_at, "first_at": x.first_at,
                "remaining_ms": None if x.remaining is None else round(x.remaining * 1000)}})
        if p[0] == "poll":
            if method != "POST":
                return _wrong_method("POST")
            b = _json(body)
            r = c.poll(_strings(b.get("keys")), b.get("last") or {})
            return Reply(200, {"changed": r.changed, "state": r.state})
        if self.mode != "all":
            return _err(403, "not_exposed", "this route changes records; expose mode 'all' serves it.")
        if p[0] == "hold":
            if method != "POST":
                return _wrong_method("POST")
            return self._hold(_json(body), actor)
        if p[0] == "leases":
            return self._lease(method, p, _json(body), actor)
        if p[0] == "reservations":
            return self._reservations(method, p, _json(body), actor)
        if p[0] == "reprioritize":
            if method != "POST":
                return _wrong_method("POST")
            b = _json(body)
            c.reprioritize(_need(b, "key"), int(_need(b, "token")), _need(b, "urgency"), actor)
            return Reply(200, {"ok": True})
        if p[0] == "request-turn":
            if method != "POST":
                return _wrong_method("POST")
            b = _json(body)
            need = b.get("need_ms")
            c.request_turn(_need(b, "key"), int(_need(b, "token")), b.get("reason"), None if need is None else need / 1000, actor)
            return Reply(200, {"ok": True})
        if p[0] == "policy":
            if method == "PUT":
                b = _json(body)
                c.set_policy(_need(b, "prefix"), b.get("cutin_cap_ms"), b.get("age_to_high_ms"), reserve_max_total_ms=b.get("reserve_max_total_ms"))
                return Reply(200, {"ok": True})
            if method == "DELETE":
                c.set_policy(_one(q, "prefix"), remove=True)
                return Reply(200, {"ok": True})
            return _wrong_method("PUT, DELETE")
        return _err(404, "not_found", "no such route")

    # ---- leases ----------------------------------------------------------------------

    def _hold(self, b: dict, actor: Actor) -> Reply:
        key = _need(b, "key")
        lease = self.client.hold(
            key, queue=bool(b.get("queue", False)), actor=actor,
            window=b["window_ms"] / 1000 if b.get("window_ms") else None,
            wait_timeout=b["wait_timeout_ms"] / 1000 if b.get("wait_timeout_ms") else None,
            short=bool(b.get("short_work", False)), urgency=b.get("urgency") or "normal", intent=_strings(b.get("intent")))
        lid = secrets.token_hex(16)
        with self._lock:
            self._held[lid] = [lease, actor.id, time.monotonic()]
            if self._reaper is None:
                self._reaper = threading.Thread(target=self._reap, daemon=True, name="dibs-api-reaper")
                self._reaper.start()
        return Reply(200, {"lease": lid, "key": key, "token": lease.token, "idempotency_key": lease.idempotency_key})

    def _lease(self, method: str, p: List[str], b: dict, actor: Actor) -> Reply:
        if len(p) < 2:
            return _err(404, "not_found", "name a lease: /leases/{id}")
        with self._lock:
            held = self._held.get(p[1])
        if held is None:
            return _err(404, "unknown_lease", "that lease was released, lost or timed out; hold again.")
        if held[1] != actor.id:
            return _err(403, "not_your_lease", "only the actor that took this lease may use it.")
        held[2] = time.monotonic()
        lease = held[0]
        if len(p) == 2 and method == "DELETE":
            with self._lock:
                self._held.pop(p[1], None)
            lease.release()
            return Reply(200, {"released": True})
        if len(p) == 3 and method == "POST":
            if p[2] == "heartbeat":
                return Reply(200, {"ok": not lease.is_lost, "lost": lease.is_lost, "reason": lease.lost_reason})
            if p[2] == "report":
                lease.report(_need(b, "version"), _strings(b.get("fields")))
                return Reply(200, {"ok": True})
            if p[2] == "reserve":
                res = lease.reserve(_duration(b))
                with self._lock:
                    self._held.pop(p[1], None)  # the reservation outlives this adapter lease
                return Reply(200, {"key": res.key, "token": res.token, "expires_at": res.expires_at})
            if p[2] == "delegate":
                lease.delegate(int(_need(b, "to")))
                return Reply(200, {"ok": True})
            if p[2] == "decline":
                self.client.decline_turn(lease.key, lease.token, int(_need(b, "to")), b.get("note"))
                return Reply(200, {"ok": True})
        return _err(404, "not_found", "no such lease route")

    def _reservations(self, method: str, p: List[str], b: dict, actor: Actor) -> Reply:
        """A stored reservation has no lease here: the token plus the actor it was issued to is the proof, from any device."""
        if method != "POST" or len(p) != 2 or p[1] not in ("extend", "release"):
            return _err(404, "not_found", "no such reservation route")
        key, token = _need(b, "key"), int(_need(b, "token"))
        o = (self.client.status(key) or {}).get("owner")
        if not o or o.get("token") != token:
            return _err(404, "unknown_token", "that token does not hold this key any more; it ended or was released.")
        if (o.get("actor") or {}).get("id") != actor.id:
            return _err(403, "not_your_lease", "only the actor the reservation was issued to may use it.")
        if p[1] == "extend":
            res = self.client.extend(key, token, _duration(b))
            return Reply(200, {"key": key, "token": token, "expires_at": res.expires_at})
        self.client.release(key, token, b.get("version"), _strings(b.get("fields")))
        return Reply(200, {"released": True})

    def _reap(self) -> None:
        every = max(0.1, self.lease_ttl / 4)
        while not self._stop.wait(every):
            now = time.monotonic()
            with self._lock:
                dead = [i for i, h in self._held.items() if now - h[2] > self.lease_ttl or h[0].is_lost]
                gone = [self._held.pop(i)[0] for i in dead]
            for lease in gone:
                try:
                    lease.release()
                except DibsError:
                    pass  # it expires by itself

    def close(self) -> None:
        self._stop.set()
        with self._lock:
            gone = [h[0] for h in self._held.values()]
            self._held.clear()
        for lease in gone:
            try:
                lease.release()
            except DibsError:
                pass

    # ---- observe (server-sent events) -------------------------------------------------

    def _observe(self, key: str, fields: List[str], actor: Actor) -> Iterator[bytes]:
        c = self.client
        events: "_queue.Queue[tuple]" = _queue.Queue()

        def on_event(e: dict) -> None:
            ev = e.get("event")
            if ev == "queue_changed":
                events.put(("queue", {"depth": e.get("depth"), "queue": e.get("queue"), "bypassed_by": e.get("bypassed_by")}, True))
            elif ev == "changed":
                m: dict = {"by": e.get("token")}
                m.update(e.get("change") or {})
                events.put(("changed", m, True))
            elif ev in ("viewer_joined", "viewer_left"):
                events.put(("presence", e, False))
            else:
                events.put((None, None, True))  # granted, ended...: look at the owner

        def on_gap() -> None:
            events.put(("reload", None, True))

        def sse(name: str, data: Any) -> bytes:
            return f"event: {name}\ndata: {json.dumps(data)}\n\n".encode()

        # the observation starts first so nothing is missed; its events wait in the queue until hello is out
        ob = c.observe(key, on_event, fields=fields, window=15.0, actor=actor, on_gap=on_gap)
        try:
            rec = c.status(key)
            last = _owner_of(rec)
            yield sse("hello", {"record": rec, "queue": c.queue(key)})
            ticks = 0.0
            while True:
                try:
                    name, data, check_owner = events.get(timeout=1.0)
                except _queue.Empty:
                    ticks += 1
                    if ticks % 2 == 0:
                        check_owner = True
                        name = data = None
                    else:
                        yield b": keep-alive\n\n"
                        continue
                if name == "reload":
                    try:
                        data = c.status(key)
                    except DibsError:
                        data = None
                if name:
                    yield sse(name, data)
                if check_owner:
                    try:
                        now = _owner_of(c.status(key))
                    except DibsError:
                        continue
                    if now != last:
                        last = now
                        yield sse("owner", {"owner": now})
        finally:
            ob.close()


# ---- helpers --------------------------------------------------------------------------

def _wrong_method(allow: str) -> Reply:
    return _err(405, "method_not_allowed", f"use {allow} for this route", {"Allow": allow})


def _one(q: Dict[str, List[str]], name: str) -> str:
    v = q.get(name)
    if not v or not v[0]:
        raise ValueError(f"query parameter '{name}' is required")
    return v[0]


def _duration(b: dict) -> float:
    d = b.get("duration_ms")
    if isinstance(d, bool) or not isinstance(d, (int, float)) or d <= 0:
        raise ValueError("'duration_ms' must be a positive number of milliseconds")
    return d / 1000


def _need(b: dict, name: str) -> Any:
    v = b.get(name)
    if v is None or v == "":
        raise ValueError(f"'{name}' is required")
    return v


def _json(body: Optional[bytes]) -> dict:
    if not body or not body.strip():
        return {}
    try:
        b = json.loads(body)
    except ValueError:
        raise ValueError("the body must be a JSON object")
    if not isinstance(b, dict):
        raise ValueError("the body must be a JSON object")
    return b


def _strings(v: Any) -> List[str]:
    if v is None:
        return []
    if not isinstance(v, list):
        raise ValueError("expected a list of strings")
    return [str(x) for x in v]
