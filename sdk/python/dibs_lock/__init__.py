"""Dibs client for Python: take a record while you edit it, see who has it.

One line to connect, one line to guard a function::

    import dibs_lock as dibs

    dibs.connect("127.0.0.1:7878")

    @dibs.held("order/{order_id}")
    def save_order(order_id, changes): ...

or around any block::

    with dibs.hold(f"order/{order_id}") as lease:
        version = save(order, expected_version)   # your write, with your own version check
        lease.report(version)

Dibs orders the writers; your database still decides whether a write is correct,
so keep the version check. If Dibs cannot be reached, ``hold`` raises
:class:`DibsUnavailable`: refuse the write and keep reads working (fail closed).
"""
from __future__ import annotations

import functools
import inspect
import itertools
import json
import os
import random
import socket
import ssl
import threading
import time
import uuid
from contextlib import asynccontextmanager, contextmanager
from typing import Any, Callable, Iterable, NamedTuple, Optional

__all__ = [
    "Client", "Lease", "Actor", "Reservation", "TurnRequest", "OpenRequest", "connect", "hold", "hold_all", "guard_all", "ahold", "held", "status", "queue", "reprioritize", "set_policy", "default_client",
    "reserve", "extend", "renew", "break_", "reservation", "release", "request_turn", "decline_turn", "requests",
    "DibsError", "DibsUnavailable", "DibsBusy", "DibsBusyAll", "DibsWaitTimeout", "DibsCancelled", "DibsProtocolError", "DibsLeaseLost", "DibsConflict", "retry_conflicts",
    "Observation", "observe", "Poll", "fingerprint",
]

KINDS = ("human", "assisted", "autonomous", "code")


class Reservation(NamedTuple):
    """A key held for offline work: no heartbeat, ends at ``expires_at`` (server epoch milliseconds) unless extended.
    Keep ``key`` and ``token`` (for example next to the draft): they are all you need to come back."""
    key: str
    token: int
    expires_at: int
    first_at: Optional[int] = None
    remaining: Optional[float] = None   # seconds left, when known (``Client.reservation``)


class TurnRequest(NamedTuple):
    """A waiter's request for a turn (ADR 0013). ``at`` and ``expires_at`` are server epoch milliseconds, ``need`` is seconds."""
    actor: str
    reason: Optional[str]
    need: Optional[float]
    at: int
    expires_at: int


class OpenRequest(NamedTuple):
    """An open request as an administrator sees it (:meth:`Client.requests`). ``reserved_left`` (seconds) is set when
    the owner holds an offline reservation, which cannot be delegated."""
    key: str
    token: int
    waiter: str
    request: TurnRequest
    owner: Optional[str] = None
    reserved_left: Optional[float] = None


class Poll(NamedTuple):
    """The result of ``Client.poll``: the records that changed (``None`` = went idle) and the state to pass back."""
    changed: dict
    state: dict


def fingerprint(rec: dict) -> str:
    """Who owns, waits, views and the version, without the lease clocks that change on every renewal. Same text in every SDK."""
    def t(c: Any) -> str:
        return str(c["token"]) if c and c.get("token") is not None else "-"
    def ts(items: Any) -> str:
        return ",".join(t(c) for c in items or [])
    v = rec.get("version")
    return f"o{t(rec.get('owner'))}|s{t(rec.get('suspended'))}|q{ts(rec.get('queue'))}|v{'-' if v is None else v}|w{ts(rec.get('viewers'))}"


class DibsError(Exception):
    pass


class DibsUnavailable(DibsError):
    """Dibs cannot be reached. Fail closed: refuse the write (HTTP 503)."""


class DibsWaitTimeout(DibsError):
    pass


class DibsCancelled(DibsError):
    """The ``cancel`` event was set while waiting in line. The claim has left the queue."""


class DibsConflict(DibsError):
    """Raise this from your write when your own version check fails; :func:`retry_conflicts` retries on it."""


class DibsLeaseLost(DibsError):
    pass


class DibsProtocolError(DibsError):
    def __init__(self, code: str, message: str = "", hint: str = "", retry_after_ms: int = 0, leader: Optional[str] = None):
        super().__init__(f"{code}: {message} {hint}".strip())
        self.code, self.message, self.hint, self.retry_after_ms = code, message, hint, retry_after_ms
        self.leader = leader  # on `not_leader`: the leader's client address, if the node knows it


class DibsBusy(DibsError):
    """The key is held and ``queue=False`` was asked for."""

    def __init__(self, key: str, owner: Optional["Actor"], expires_in_ms: int, queue_depth: int):
        super().__init__(f"'{key}' is held by {owner.id if owner else 'someone'}")
        self.key, self.owner, self.expires_in_ms, self.queue_depth = key, owner, expires_in_ms, queue_depth


class DibsBusyAll(DibsError):
    """:meth:`Client.hold_all` found keys held by others. Nothing is held: the keys it took were given back.
    ``blocked`` has every blocked key as a :class:`DibsBusy`, in key order (``expires_in_ms`` is an estimate)."""

    def __init__(self, blocked: "list[DibsBusy]"):
        who = ", ".join(f"{x.key} by {x.owner.id if x.owner else 'someone'}" for x in blocked)
        super().__init__(f"{len(blocked)} key(s) are held by others: {who}")
        self.blocked = list(blocked)


class Actor:
    def __init__(self, id: str, kind: str = "human", principal: Optional[str] = None):
        if kind not in KINDS:
            raise ValueError(f"kind must be one of {', '.join(KINDS)} (an AI working alone is 'autonomous', a job is 'code')")
        self.id, self.kind, self.principal = id, kind, principal

    def to_json(self) -> dict:
        d = {"id": self.id, "kind": self.kind}
        if self.principal:
            d["principal"] = self.principal
        return d

    def __repr__(self) -> str:
        return f"Actor({self.id!r}, {self.kind!r})"


def _tls_context(tls: "bool | str | ssl.SSLContext | None") -> Optional[ssl.SSLContext]:
    """``None``/``False``: plain TCP (or ``$DIBS_TLS_CA``'s file when set). ``True``: TLS with the system CAs. A path:
    TLS trusting that CA file. Or pass your own ``ssl.SSLContext`` (e.g. one that also loads a client certificate)."""
    if isinstance(tls, ssl.SSLContext):
        return tls
    if tls is None:
        tls = os.environ.get("DIBS_TLS_CA") or None
    if not tls:
        return None
    return ssl.create_default_context(cafile=None if tls is True else tls)


class _Conn:
    """One TCP connection, NDJSON, requests multiplexed by id, one reader thread."""

    def __init__(self, endpoint: str, timeout: float, token: Optional[str] = None,
                 tls: Optional[ssl.SSLContext] = None, on_refused: Optional[Callable[[], None]] = None):
        host, _, port = endpoint.rpartition(":")
        host = host or "127.0.0.1"
        try:
            self.sock = socket.create_connection((host, int(port)), timeout=timeout)
            if tls is not None:
                self.sock = tls.wrap_socket(self.sock, server_hostname=host)
        except OSError as e:
            raise DibsUnavailable(f"cannot connect to dibs at {endpoint}: {e}") from e
        self.sock.settimeout(None)
        self.sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        self._ids = itertools.count(1)
        self._pending: dict[int, dict] = {}
        self._cv = threading.Condition()
        self._wlock = threading.Lock()
        self.grants: dict[int, dict] = {}
        self.ended: dict[int, str] = {}
        self.dead = False
        self.refused = False  # the server was at --max-connections and said so before closing
        self._on_refused = on_refused
        self.on_event: Optional[Callable[[dict], None]] = None
        threading.Thread(target=self._read, daemon=True, name="dibs-reader").start()
        if token:  # must be the first request on the connection
            try:
                self.request({"op": "auth", "token": token}, timeout)
            except DibsError:
                self.close()
                raise

    def _read(self) -> None:
        try:
            with self.sock.makefile("rb") as f:
                for line in f:
                    line = line.strip()
                    if not line:
                        continue
                    try:
                        m = json.loads(line)
                    except ValueError:
                        continue
                    if m.get("code") == "too_many_connections" and "id" not in m:
                        self.refused = True
                        if self._on_refused:
                            self._on_refused()
                    with self._cv:
                        if "event" in m:
                            tok = m.get("token")
                            if m["event"] == "granted" and tok is not None:
                                self.grants[tok] = m
                            elif m["event"] == "ended" and tok is not None:
                                self.ended[tok] = m.get("reason", "ended")
                        elif isinstance(m.get("id"), int) and m["id"] in self._pending:
                            self._pending[m["id"]] = m
                        self._cv.notify_all()
                    if "event" in m and self.on_event:
                        try:
                            self.on_event(m)
                        except Exception:
                            pass
        except OSError:
            pass
        finally:
            with self._cv:
                self.dead = True
                self._cv.notify_all()

    def request(self, req: dict, timeout: float = 10.0) -> dict:
        """Send ``req`` and wait for its reply. A ``rate_limited`` reply means the server did not run it, so wait as
        long as it says and send it again, within ``timeout``."""
        end = time.monotonic() + timeout
        while True:
            try:
                return self._request_once(req, max(end - time.monotonic(), 0.001))
            except DibsProtocolError as e:
                wait = min(max(e.retry_after_ms, 10), 2000) / 1000 * (1 + random.random() / 4)
                if e.code != "rate_limited" or time.monotonic() + wait >= end:
                    raise
                time.sleep(wait)

    def _request_once(self, req: dict, timeout: float) -> dict:
        rid = next(self._ids)
        req["id"] = rid
        with self._cv:
            if self.dead:
                raise DibsUnavailable(self._closed_why())
            self._pending[rid] = {}
        try:
            with self._wlock:
                self.sock.sendall((json.dumps(req) + "\n").encode())
        except OSError as e:
            self.close()
            raise DibsUnavailable(f"dibs connection lost: {e}") from e
        end = time.monotonic() + timeout
        with self._cv:
            while not self._pending[rid]:
                if self.dead:
                    self._pending.pop(rid, None)
                    raise DibsUnavailable(self._closed_why())
                left = end - time.monotonic()
                if left <= 0:
                    self._pending.pop(rid, None)
                    raise DibsUnavailable("dibs did not answer in time")
                self._cv.wait(left)
            reply = self._pending.pop(rid)
        if reply.get("result") == "error":
            raise DibsProtocolError(reply.get("code", "unknown"), reply.get("message", ""), reply.get("hint", ""),
                                    int(reply.get("retry_after_ms", 0)), reply.get("leader"))
        return reply

    def _closed_why(self) -> str:
        return "dibs is at its connection limit (too_many_connections)" if self.refused else "dibs connection closed"

    def wait_granted(self, token: int, timeout: Optional[float]) -> bool:
        end = None if timeout is None else time.monotonic() + timeout
        with self._cv:
            while token not in self.grants:
                if self.dead:
                    raise DibsUnavailable("dibs connection closed while waiting in line")
                left = None if end is None else end - time.monotonic()
                if left is not None and left <= 0:
                    return False
                self._cv.wait(0.25 if left is None else min(left, 0.25))
            self.grants.pop(token)
            return True

    def close(self) -> None:
        try:
            self.sock.shutdown(socket.SHUT_RDWR)
        except OSError:
            pass
        try:
            self.sock.close()
        except OSError:
            pass


def _ms(seconds: float) -> int:
    if seconds <= 0:
        raise ValueError("duration is in seconds and must be positive")
    return max(1, int(round(seconds * 1000)))


def _actor(r: dict) -> Optional[Actor]:
    return Actor(r.get("id", ""), r.get("kind", "human"), r.get("principal")) if isinstance(r, dict) else None


class Lease:
    """A held key. Renewed every window/3 until released. Dibs never takes a hold away
    mid-write, so check :attr:`lost` before writing and stop if it is set."""

    def __init__(self, client: "Client", key: str, token: int, window: float, idem: str):
        self._client, self.key, self.token, self._window, self.idempotency_key = client, key, token, window, idem
        self._lost = threading.Event()
        self.lost_reason: Optional[str] = None
        self._stop = threading.Event()
        self._change: Optional[dict] = None
        self._ok_at = time.monotonic()
        self._released = False
        self._thread = threading.Thread(target=self._beat, daemon=True, name="dibs-lease")

    @property
    def lost(self) -> threading.Event:
        """Set when the hold ended or the connection stayed down for a whole window."""
        return self._lost

    @property
    def is_lost(self) -> bool:
        return self._lost.is_set()

    def delegate(self, to_token: int) -> None:
        """Hand the key to a specific waiter (``token`` from ``Client.queue(key)``) until it releases; then it returns
        to you. Keep this lease open: it renews as usual while the delegate works. A delegate cannot delegate again."""
        self._client.delegate(self.key, self.token, to_token)

    def reserve(self, duration: float) -> Reservation:
        """Keep this key for ``duration`` seconds of offline work and stop the heartbeat. Dibs holds it with no
        renewals (capped by the server, ``reserve_max_ms``, and by the total limit); others queue behind it. Store the
        returned ``key`` and ``token``; come back with :meth:`Client.extend` and finish with :meth:`Client.release`.
        After this the lease no longer renews or releases: leaving a ``with`` block keeps the reservation. The save
        still needs your own version check. Needs the ``+reserve`` capability when the server uses an auth file."""
        res = self._client.reserve(self.key, self.token, duration)
        self._stop.set()
        self._released = True   # the reservation outlives this object
        self._client._leases.pop(self.token, None)
        return res

    def detach(self) -> int:
        """Stop the heartbeat and hand the lease to you: Dibs keeps the key until the window ends, and from now on
        :meth:`Client.renew` (by ``key`` and ``token``, from any process) keeps it alive and :meth:`Client.release` ends
        it. Leaving a ``with`` block afterwards does nothing. Unlike :meth:`reserve` it needs no ``--data`` and no
        capability, and the window stays the one you asked for. Returns the ``token``: store it."""
        self._stop.set()
        self._released = True   # the caller owns the hold now
        self._client._leases.pop(self.token, None)
        return self.token

    def report(self, version: Any, fields: Iterable[str] = ()) -> None:
        """Say which version (and fields) you committed; sent with the release."""
        self._change = {"version": str(version), "fields": list(fields)}

    def _fail(self, reason: str) -> None:
        if not self._lost.is_set():
            self.lost_reason = reason
            self._lost.set()

    def _beat(self) -> None:
        while not self._stop.wait(self._window / 3):
            if self._lost.is_set():
                return
            try:
                r = self._client._request({"op": "renew", "key": self.key, "token": self.token}, reconnect=True)
                if r.get("result") in ("owner", "ok"):
                    self._ok_at = time.monotonic()
                else:
                    self._fail(f"renew answered {r.get('result')}")
            except DibsProtocolError as e:
                self._fail(e.code)
            except DibsUnavailable:
                if time.monotonic() - self._ok_at > self._window:
                    self._fail("connection lost for a whole lease window")
            c = self._client._conn
            if c is not None and self.token in c.ended:
                self._fail(c.ended.pop(self.token))

    def release(self) -> None:
        if self._released:
            return
        self._released = True
        self._stop.set()
        self._client._leases.pop(self.token, None)
        req: dict = {"op": "release", "key": self.key, "token": self.token, "idempotency_key": self.idempotency_key}
        if self._change:
            req["change"] = self._change
        try:
            self._client._request(req)
        except DibsProtocolError:
            pass  # already ended or expired: the version check decides

    def __enter__(self) -> "Lease":
        return self

    def __exit__(self, *exc) -> None:
        self.release()


class Observation:
    """A viewer claim: renewed, deduplicated by ``seq``, resumed after a reconnect. Created by :meth:`Client.observe`.

    ``on_event`` runs on the observation's own reader thread, one event at a time; keep it short.
    """

    def __init__(self, client: "Client", key: str, on_event: Callable[[dict], None], on_gap: Optional[Callable[[], None]],
                 fields: Iterable[str], window: float, actor: Actor):
        self.key, self._client, self._on_event, self._on_gap = key, client, on_event, on_gap
        self._fields, self._window, self._actor = list(fields), window, actor
        self._conn: Optional[_Conn] = None
        self._token = 0
        self._last = -1
        self._renewed = 0.0
        self._stop = threading.Event()
        self._lock = threading.Lock()
        self._thread = threading.Thread(target=self._run, daemon=True, name=f"dibs-observe-{key}")

    def _start(self) -> None:
        self._attach(first=True)
        self._thread.start()

    def _claim(self, c: _Conn) -> None:
        v = c.request({"op": "observe", "key": self.key, "actor": self._actor.to_json(),
                       "window_ms": int(self._window * 1000), "fields": self._fields})
        self._token = v["token"]
        self._renewed = time.monotonic()

    def _attach(self, first: bool) -> None:
        c = self._client._dial()
        c.on_event = self._deliver
        try:
            # First time: a since far past the head makes the server answer gap{seq: head}, which is our baseline.
            since = 2 ** 53 if first else (self._last if self._last >= 0 else None)
            w = c.request({"op": "watch", "key": self.key, "since": since})
            if w.get("result") == "gap":
                self._last = max(self._last, int(w.get("seq", -1)))
                if not first and self._on_gap:
                    self._safely(self._on_gap)
            self._claim(c)
        except Exception:
            c.close()
            raise
        self._conn = c

    def _deliver(self, m: dict) -> None:
        if self._stop.is_set() or m.get("key") != self.key:
            return
        with self._lock:
            seq = m.get("seq")
            if isinstance(seq, int):
                if seq <= self._last:
                    return
                self._last = seq
        change = m.get("change") or {}
        # watch turns the server-side field filter off, so filter here
        if m.get("event") == "changed" and self._fields and change.get("fields") and not set(change["fields"]) & set(self._fields):
            return
        self._safely(lambda: self._on_event(m))

    @staticmethod
    def _safely(f: Callable[[], None]) -> None:
        try:
            f()
        except Exception:
            pass  # a bad handler must not stop the stream

    def _run(self) -> None:
        tick = min(self._window / 3, 1.0)
        while not self._stop.wait(tick):
            try:
                if self._conn is None or self._conn.dead:
                    self._attach(first=False)
                elif time.monotonic() - self._renewed >= self._window / 3:
                    try:
                        self._conn.request({"op": "renew", "key": self.key, "token": self._token})
                        self._renewed = time.monotonic()
                    except DibsProtocolError:   # the claim expired while we were away: take a new one
                        self._claim(self._conn)
            except DibsError:
                pass  # Dibs is away: try again next tick; the server expires the claim by itself

    def close(self) -> None:
        """Stop observing: sends ``leave`` and closes the connection."""
        if self._stop.is_set():
            return
        self._stop.set()
        self._client._observers.discard(self)
        c = self._conn
        if c is not None and not c.dead and self._token:
            try:
                c.request({"op": "leave", "key": self.key, "token": self._token}, 2.0)
            except DibsError:
                pass
        if c is not None:
            c.close()

    def __enter__(self) -> "Observation":
        return self

    def __exit__(self, *exc) -> None:
        self.close()


class Client:
    """One multiplexed connection with lazy reconnect. Thread-safe."""

    def __init__(self, endpoints: "str | Iterable[str]" = "127.0.0.1:7878", actor: "Actor | str | None" = None,
                 window: float = 30.0, connect_timeout: float = 2.0, token: Optional[str] = None,
                 tls: "bool | str | ssl.SSLContext | None" = None):
        self.token = token or os.environ.get("DIBS_SECRET") or None
        self._tls = _tls_context(tls)
        self.endpoints = [endpoints] if isinstance(endpoints, str) else list(endpoints)
        if actor is None:
            actor = Actor(os.environ.get("DIBS_ACTOR", f"{os.path.basename(os.sys.argv[0] or 'python')}-{os.getpid()}"),
                          os.environ.get("DIBS_ACTOR_KIND", "code"))
        self.actor = Actor(actor) if isinstance(actor, str) else actor
        self.window, self.connect_timeout = window, connect_timeout
        self._conn: Optional[_Conn] = None
        self._lock = threading.Lock()
        self._leases: dict[int, Lease] = {}
        self._observers: "set[Observation]" = set()
        self._ep = 0
        self._lock_refused = threading.Lock()
        self._refused_n = 0       # connections the server turned away since one last worked
        self._many_off_until = 0.0  # monotonic time before which hold_all does not try the server's acquire_many
        self._refused_until = 0.0
        self._request({"op": "ping"})  # fail early if nobody is there

    def _note_refused(self) -> None:
        """The server is full: do not dial again at once. Wait 0.1 s, doubling to 5 s, with jitter."""
        with self._lock_refused:
            self._refused_n += 1
            self._refused_until = time.monotonic() + min(0.1 * 2 ** (self._refused_n - 1), 5.0) * (0.5 + random.random() / 2)

    def _check_refused(self) -> None:
        left = self._refused_until - time.monotonic()
        if left > 0:
            raise DibsUnavailable(f"dibs is at its connection limit (too_many_connections); not dialing for {left:.1f}s")

    def _open(self, ep: str) -> _Conn:
        """Connect to ``ep``; if it is a cluster follower that names the leader, move to the leader (writes only work there)."""
        c = _Conn(ep, self.connect_timeout, self.token, self._tls, self._note_refused)
        try:
            for _ in range(2):
                p = c.request({"op": "ping"}, 2.0)
                hint = p.get("leader")
                if p.get("role") != "follower" or not isinstance(hint, str) or hint == ep:
                    break
                c.close()
                ep = hint
                c = _Conn(ep, self.connect_timeout, self.token, self._tls, self._note_refused)
        except DibsProtocolError:
            pass  # a node that will not ping is not ours to second-guess; the real request reports the error
        except DibsUnavailable:
            c.close()
            raise
        return c

    def _connect(self) -> _Conn:
        with self._lock:
            if self._conn and not self._conn.dead:
                return self._conn
            self._check_refused()
            last: Optional[Exception] = None
            for _ in range(len(self.endpoints)):
                ep = self.endpoints[self._ep % len(self.endpoints)]
                self._ep += 1
                try:
                    c = self._open(ep)
                except DibsUnavailable as e:
                    last = e
                    continue
                for lease in list(self._leases.values()):  # claims are server state: renew what we hold
                    if lease.is_lost:
                        continue
                    try:
                        c.request({"op": "renew", "key": lease.key, "token": lease.token}, 2.0)
                        lease._ok_at = time.monotonic()
                    except DibsProtocolError as e:
                        lease._fail(e.code)
                    except DibsUnavailable:
                        pass
                self._conn = c
                return c
            raise last or DibsUnavailable("no dibs endpoint")

    def _dial(self) -> _Conn:
        """A fresh connection of its own (observers keep theirs), trying each endpoint in turn."""
        self._check_refused()
        last: Optional[Exception] = None
        for _ in range(len(self.endpoints)):
            with self._lock:
                ep = self.endpoints[self._ep % len(self.endpoints)]
                self._ep += 1
            try:
                return self._open(ep)
            except DibsUnavailable as e:
                last = e
        raise last or DibsUnavailable("no dibs endpoint")

    def observe(self, key: str, on_event: Callable[[dict], None], *, fields: Iterable[str] = (),
                window: Optional[float] = None, actor: "Actor | str | None" = None,
                on_gap: Optional[Callable[[], None]] = None) -> Observation:
        """Say you are looking at ``key`` (read presence) and get its events: ``changed``, ``granted``, ``ended``,
        ``queue_changed``, ``viewer_joined``, ``viewer_left``. Viewers never queue or block anyone.

        The claim is renewed for you and re-taken after a reconnect; missed changes are replayed, and ``on_gap``
        is called when they cannot be (re-read the record from your database then). Only ``changed`` events that
        touch one of ``fields`` are delivered (none given: all). Call ``close()`` or use ``with`` to leave."""
        who = Actor(actor) if isinstance(actor, str) else (actor or self.actor)
        ob = Observation(self, key, on_event, on_gap, fields, window or self.window, who)
        ob._start()
        self._observers.add(ob)
        return ob

    def _request(self, req: dict, reconnect: bool = True, timeout: float = 10.0) -> dict:
        for attempt in range(4):
            c = self._connect() if reconnect else self._conn
            if c is None:
                raise DibsUnavailable("no connection to dibs")
            try:
                reply = c.request(req, timeout)
            except DibsProtocolError as e:
                # The leader moved: nothing was applied. Drop this connection and let the next one find the leader.
                if e.code != "not_leader" or not reconnect or attempt == 3:
                    raise
                c.close()
                time.sleep(0.05 * (attempt + 1))
                continue
            self._refused_n = 0  # a connection that works: forget the backoff
            return reply
        raise DibsUnavailable("no dibs leader")

    # ---- the two calls most apps need -------------------------------------------

    def hold(self, key: str, *, queue: bool = True, window: Optional[float] = None, wait_timeout: Optional[float] = None,
             actor: "Actor | str | None" = None, short: bool = False, urgency: str = "normal", intent: Iterable[str] = (),
             on_queued: Optional[Callable[[int], None]] = None, cancel: Optional[threading.Event] = None) -> Lease:
        """Wait for ``key`` to be free, then hold it. Use as ``with dibs.hold(key) as lease:``.

        ``urgency="high"`` goes ahead of ``normal`` waiters (a waiter also becomes high after waiting long enough).
        ``queue=False`` raises :class:`DibsBusy` at once instead of waiting in line. Set the ``cancel`` event
        (for example when the caller hangs up) to stop waiting: the claim leaves the queue and
        :class:`DibsCancelled` is raised."""
        if cancel is not None and cancel.is_set():
            raise DibsCancelled(f"cancelled before waiting for '{key}'")
        a = Actor(actor) if isinstance(actor, str) else (actor or self.actor)
        win = window or self.window
        req: dict = {"op": "acquire", "key": key, "actor": a.to_json(), "window_ms": int(win * 1000),
                     "class": "short" if short else "long", "urgency": urgency}
        if not queue:
            req["wait"] = False
        if intent:
            req["intent"] = list(intent)
        r = self._request(req)
        res = r.get("result")
        if res == "busy":
            raise DibsBusy(key, _actor(r.get("owner")), int(r.get("expires_in_ms", 0)), int(r.get("queue_depth", 0)))
        if res == "queued" and not queue:  # the same actor already waits in line (rule 1): that claim is not ours to wait on
            raise DibsBusy(key, None, 0, int(r.get("position", 0)))
        token = int(r["token"])
        lease = Lease(self, key, token, win, str(uuid.uuid4()))
        self._leases[token] = lease
        try:
            if res == "queued":
                if on_queued:
                    on_queued(int(r.get("position", 0)))
                how = self._wait_turn(lease, wait_timeout, cancel)
                if how != "granted":
                    self._abandon(lease)
                    if how == "cancelled":
                        raise DibsCancelled(f"cancelled while waiting for '{key}'")
                    raise DibsWaitTimeout(f"gave up waiting for '{key}' after {wait_timeout}s")
            # the ack after a grant (design rule 5), then keep it alive
            self._request({"op": "renew", "key": key, "token": token})
            lease._ok_at = time.monotonic()
            lease._thread.start()
            if res == "queued" and cancel is not None and cancel.is_set():  # granted as the caller left: give it back
                lease.release()
                raise DibsCancelled(f"cancelled while waiting for '{key}'")
            return lease
        except BaseException:
            self._leases.pop(token, None)
            raise

    HOLD_ALL_MAX_KEYS = 32

    def hold_all(self, keys: Iterable[str], **kw) -> "list[Lease]":
        """Hold every key, or none. Tries the keys in sorted order without waiting; on the first busy key it gives
        back the ones it took and raises :class:`DibsBusyAll`, which names every blocked key and its owner. The call
        only ever gives back what it took itself: a key this client already holds, and a key the same actor already
        holds through another client or process, are returned as they are and never released by the undo or by
        :meth:`guard_all`. Not atomic: others may see part of the set for a moment, and if this process dies half way
        the taken keys lapse with their window. A set is never queued (waiting for several keys can deadlock), so a
        ``queue`` argument is ignored. Duplicates count once; at most :attr:`HOLD_ALL_MAX_KEYS` keys. The leases come
        back in sorted key order."""
        return self._hold_all_parts(keys, kw)[0]

    @staticmethod
    def _order(key: str) -> bytes:
        return key.encode("utf-16-be", "surrogatepass")  # the same order as the other SDKs (UTF-16 code units)

    def _hold_all_parts(self, keys: Iterable[str], kw: dict) -> tuple:
        kw = {k: v for k, v in kw.items() if k != "queue"}
        wanted = sorted(set(keys), key=self._order)
        if not wanted:
            raise ValueError("hold_all needs at least one key")
        if len(wanted) > self.HOLD_ALL_MAX_KEYS:
            raise ValueError(f"hold_all takes at most {self.HOLD_ALL_MAX_KEYS} keys")
        have = {lease.key: lease for lease in list(self._leases.values()) if lease._thread.is_alive() and not lease.lost.is_set()}
        todo = [k for k in wanted if k not in have]
        who = kw.get("actor")
        who = Actor(who) if isinstance(who, str) else (who or self.actor)
        already = set()
        if todo:
            for k, rec in self.status_many(todo).items():
                owner = ((rec or {}).get("owner") or {}).get("actor") or {}
                if owner.get("id") == who.id:
                    already.add(k)
        got: dict = {}
        taken: list = []
        borrowed: list = []
        blocked: list = []
        if todo and time.monotonic() >= self._many_off_until:
            fast = self._take_many(todo, kw, who, already)
            if fast is not None:  # the server took the whole set in one step (or said who is in the way)
                for lease in fast:
                    (borrowed if lease.key in already else taken).append(lease)
                    got[lease.key] = lease
                for k in wanted:
                    got.setdefault(k, have.get(k))
                return [got[k] for k in wanted], taken, borrowed
        try:
            for key in wanted:
                if key in have:
                    got[key] = have[key]
                    continue
                try:
                    lease = self.hold(key, queue=False, **kw)
                except DibsBusy as busy:
                    blocked.append(busy)
                    break
                (borrowed if key in already else taken).append(lease)
                got[key] = lease
        except BaseException:
            _undo(taken, borrowed)
            raise
        if not blocked:
            return [got[k] for k in wanted], taken, borrowed
        _undo(taken, borrowed)
        first = self._order(blocked[0].key)
        rest = [k for k in wanted if self._order(k) > first and k not in have]
        if rest:
            try:
                now = time.time() * 1000
                for k, rec in self.status_many(rest).items():
                    owner = (rec or {}).get("owner")
                    if owner:
                        blocked.append(DibsBusy(k, _actor(owner.get("actor")), max(int(owner.get("expires_at", 0) - now), 0), len(rec.get("queue") or [])))
                blocked.sort(key=lambda x: self._order(x.key))
            except DibsError:
                pass  # the first blocker is enough
        raise DibsBusyAll(blocked)

    def _take_many(self, keys: "list[str]", kw: dict, who: "Actor", already: set) -> "Optional[list[Lease]]":
        """Try the server's ``acquire_many`` (all or nothing, one step). Returns the leases, raises
        :class:`DibsBusyAll` when keys are in the way, and returns ``None`` when the server cannot do it (an older
        version, ``--disable-acquire-many``, or a cluster that is not ready yet): then the caller takes the keys one by one."""
        win = kw.get("window") or self.window
        req: dict = {"op": "acquire_many", "keys": keys, "actor": who.to_json(), "window_ms": int(win * 1000),
                     "class": "short" if kw.get("short") else "long", "urgency": kw.get("urgency", "normal")}
        if kw.get("intent"):
            kw["intent"] = req["intent"] = list(kw["intent"])  # a one-shot iterable must survive for the fallback
        try:
            r = self._request(req)
        except DibsProtocolError as e:
            if e.code != "bad_request":
                raise
            self._many_off_until = time.monotonic() + 30  # try again later: "not available yet" passes once every node is upgraded
            return None
        if r.get("result") == "busy_many":
            raise DibsBusyAll([DibsBusy(b["key"], _actor(b.get("owner")), int(b.get("expires_in_ms", 0)), int(b.get("queue_depth", 0)))
                               for b in sorted(r.get("blockers") or [], key=lambda b: self._order(b["key"]))])
        made: list = []
        try:
            for o in r["owners"]:  # every grant is known to the undo before the first ack, so a failed ack leaves none behind
                lease = Lease(self, o["key"], int(o["token"]), win, str(uuid.uuid4()))
                self._leases[lease.token] = lease
                made.append(lease)
            for lease in made:
                self._request({"op": "renew", "key": lease.key, "token": lease.token})  # the ack after a grant (design rule 5)
                lease._ok_at = time.monotonic()
                lease._thread.start()
        except BaseException:
            for lease in made:
                self._leases.pop(lease.token, None)
            _undo([l for l in made if l.key not in already], [l for l in made if l.key in already])
            raise
        return made

    @contextmanager
    def guard_all(self, keys: Iterable[str], **kw):
        """``with client.guard_all(keys) as leases:`` holds every key (see :meth:`hold_all`) and, on exit, releases the
        ones it took. A key this client or the same actor already held stays held."""
        leases, taken, borrowed = self._hold_all_parts(keys, kw)
        try:
            yield leases
        finally:
            _undo(taken, borrowed)

    def _wait_turn(self, lease: Lease, timeout: Optional[float], cancel: Optional[threading.Event] = None) -> str:
        end = None if timeout is None else time.monotonic() + timeout
        every = lease._window / 3
        renewed_at = time.monotonic()
        while True:
            if cancel is not None and cancel.is_set():
                return "cancelled"
            # wake often enough to notice a cancel (0.2 s), but renew the queued claim only every window/3
            step = min(0.2 if cancel is not None else every, max(renewed_at + every - time.monotonic(), 0))
            if end is not None:
                step = min(step, max(end - time.monotonic(), 0))
            c = self._connect()
            if c.wait_granted(lease.token, step):
                return "granted"
            if cancel is not None and cancel.is_set():
                return "cancelled"
            if end is not None and time.monotonic() >= end:
                return "timeout"
            if time.monotonic() - renewed_at >= every:
                r = self._request({"op": "renew", "key": lease.key, "token": lease.token})  # keeps a queued claim alive
                renewed_at = time.monotonic()
                if r.get("result") == "owner":
                    return "granted"

    def _abandon(self, lease: Lease) -> None:
        lease._stop.set()
        try:
            self._request({"op": "leave", "key": lease.key, "token": lease.token})
        except DibsError:
            pass

    def status(self, key: str) -> Optional[dict]:
        """The key's record (``owner``, ``queue``, ``viewers``), or ``None`` when nobody holds it."""
        return self._request({"op": "status", "key": key}).get("record")

    def set_policy(self, prefix: str, cutin_cap_ms: "int | None" = None, age_to_high_ms: "int | None" = None,
                   remove: bool = False, reserve_max_total_ms: "int | None" = None) -> None:
        """Override the cut-in cap and the aging time for every key under ``prefix`` (the longest matching prefix wins;
        fields you leave out use the server value; ``age_to_high_ms=0`` switches aging off). ``remove=True`` removes
        the override. An operator action: in your app, check who may call it."""
        req: dict = {"op": "set_policy", "prefix": prefix}
        if not remove:
            req["policy"] = {k: v for k, v in (("cutin_cap_ms", cutin_cap_ms), ("age_to_high_ms", age_to_high_ms), ("reserve_max_total_ms", reserve_max_total_ms)) if v is not None}
        self._request(req)

    def reserve(self, key: str, token: int, duration: float) -> Reservation:
        """Make the lease ``token`` on ``key`` an offline reservation of ``duration`` seconds (see :meth:`Lease.reserve`)."""
        return self._reservation(key, self._request({"op": "reserve", "key": key, "token": token, "duration_ms": _ms(duration)}))

    def extend(self, key: str, token: int, duration: float) -> Reservation:
        """Move the end of a reservation to ``duration`` seconds from now. It never moves earlier, and it is cut at the
        total limit (``DibsProtocolError`` code ``limit_exceeded`` when that is used up). Call it when you come back.
        Only the actor the token was issued to may use it, from any device."""
        return self._reservation(key, self._request({"op": "extend", "key": key, "token": token, "duration_ms": _ms(duration)}))

    def renew(self, key: str, token: int) -> int:
        """One heartbeat from a stored ``key`` and ``token`` (a lease from :meth:`Lease.detach`, or any claim you hold):
        moves the end to now plus the window you asked for at acquire and returns the new end (server epoch ms). It
        does not take a window, the server keeps it. ``DibsProtocolError`` ``unknown_token`` or ``not_owner`` means the
        hold is gone; a claim that is only queued or viewing is not a hold and gets ``not_owner`` too. Call it about
        every third of the window."""
        r = self._request({"op": "renew", "key": key, "token": token})
        if r.get("result") != "owner":
            raise DibsProtocolError("not_owner", f"renew answered {r.get('result')}")
        return int(r["expires_at"])

    def release(self, key: str, token: int, version: Any = None, fields: Iterable[str] = ()) -> None:
        """Give the key back from a stored ``key`` and ``token`` (a reservation you come back to). Pass the version you
        saved so watchers see it."""
        req: dict = {"op": "release", "key": key, "token": token}
        if version is not None:
            req["change"] = {"version": str(version), "fields": list(fields)}
        self._request(req)

    def break_(self, key: str, then: Optional[int] = None) -> None:
        """End the hold on ``key``, a lease or a reservation, whoever holds it. ``then`` (a queued token) goes next;
        without it the usual order applies. An administrator action: needs the ``+break`` capability;
        ``DibsProtocolError`` code ``unknown_token`` when nobody holds the key, ``not_queued`` when ``then`` is not
        waiting. The audit log names who broke it."""
        req: dict = {"op": "break", "key": key}
        if then is not None:
            req["then"] = then
        self._request(req)

    def request_turn(self, key: str, token: int, reason: Optional[str] = None, need: Optional[float] = None,
                     by: "Actor | str | None" = None) -> None:
        """A waiter asks the owner for a turn (ADR 0013). ``token`` is the waiter's own (from :meth:`queue`). Nothing is
        taken from anyone: the owner accepts with ``lease.delegate`` or declines with :meth:`decline_turn`, and a silent
        owner lets it lapse. ``need`` is the seconds the waiter expects to need. One open request per claim; a new one
        replaces it after the server's gap (``limit_exceeded`` if too soon or ``reason`` is too long). ``by`` is who asks:
        a human may ask for an agent."""
        who = Actor(by) if isinstance(by, str) else (by or self.actor)
        req: dict = {"op": "request_turn", "key": key, "token": token, "actor": who.to_json()}
        if reason is not None:
            req["reason"] = reason
        if need is not None:
            req["need_ms"] = _ms(need)
        self._request(req)

    def decline_turn(self, key: str, token: int, to: int, note: Optional[str] = None) -> None:
        """The owner (``token``) declines the request of the waiter ``to``, with an optional ``note`` the waiter sees."""
        req: dict = {"op": "decline_turn", "key": key, "token": token, "to": to}
        if note is not None:
            req["note"] = note
        self._request(req)

    def requests(self, prefix: Optional[str] = None) -> "list[OpenRequest]":
        """Open requests for turns on keys under ``prefix`` (all keys when omitted), oldest first. An administrator
        call: needs the ``+break`` capability."""
        r = self._request({"op": "requests"} if prefix is None else {"op": "requests", "prefix": prefix})
        out = []
        for q in r.get("requests", []):
            t = q["request"]
            need = t.get("need_ms")
            left = q.get("reserved_ms_left")
            out.append(OpenRequest(
                q["key"], q["token"], q["waiter"],
                TurnRequest(t["actor"], t.get("reason"), None if need is None else need / 1000, t["at"], t["expires_at"]),
                q.get("owner"), None if left is None else left / 1000))
        return out

    def reservation(self, key: str) -> Optional[Reservation]:
        """The offline reservation on ``key`` (with the time left), or ``None`` when it is free or held by a plain lease.
        Use it to tell a waiter "reserved for offline editing, N minutes left"."""
        rec = self.status(key)
        o = (rec or {}).get("owner") or {}
        r = o.get("reservation")
        if not isinstance(r, dict):
            return None
        now = self._request({"op": "ping"}).get("now")
        left = max(o["expires_at"] - now, 0) / 1000 if now is not None and o.get("expires_at") is not None else None
        return Reservation(key, o["token"], o.get("expires_at", 0), r.get("first_at"), left)

    @staticmethod
    def _reservation(key: str, reply: dict) -> Reservation:
        return Reservation(key, reply["token"], reply["expires_at"])

    def delegate(self, key: str, token: int, to: int) -> None:
        """Hand the key you hold (``token``) to the waiter ``to`` until it releases. Prefer ``lease.delegate(to)``."""
        self._request({"op": "delegate", "key": key, "token": token, "to": to})

    def queue(self, key: str) -> list:
        """The waiters in promotion order (who gets the key next): ``{token, actor, class, urgency, effective, why}``,
        ``why`` being ``urgent``, ``aged``, ``cut_in`` or ``fifo``. ``status(key)["queue"]`` is the same people in
        arrival order."""
        return self._request({"op": "status", "key": key}).get("queue", [])

    def reprioritize(self, key: str, token: int, urgency: str, by: "Actor | str | None" = None) -> None:
        """Change the urgency of a waiter (any caller may; ``token`` comes from :meth:`queue`). Only queued claims can
        be changed: anything else raises :class:`DibsProtocolError` with code ``not_queued``."""
        who = Actor(by) if isinstance(by, str) else (by or self.actor)
        self._request({"op": "reprioritize", "key": key, "token": token, "urgency": urgency, "actor": who.to_json()})

    def status_many(self, keys: Iterable[str]) -> dict:
        return self._request({"op": "status_many", "keys": list(keys)}).get("records", {})

    def poll(self, keys: Iterable[str], last: Optional[dict] = None) -> "Poll":
        """What changed since the last look, for a page that polls: ``r = client.poll(keys, last); last = r.state``.

        ``changed`` has the records whose owner, queue, viewers or version differ from ``last`` (``None``: it went
        idle); the first call, with no ``last``, returns every record that is not idle."""
        keys = list(keys)
        last = last or {}
        records = self.status_many(keys)
        changed, state = {}, {}
        for k in keys:
            rec = records.get(k)
            fp = fingerprint(rec) if rec else ""
            if fp:
                state[k] = fp
            if fp != last.get(k, ""):
                changed[k] = rec
        return Poll(changed, state)

    def ping(self) -> dict:
        """Ask the server it is talking to: ``now`` (its clock, ms); on a cluster node also ``role`` and ``leader``."""
        r = self._request({"op": "ping"})
        return {k: v for k, v in r.items() if k not in ("id", "result")}

    def outcome(self, idempotency_key: str) -> Optional[dict]:
        return self._request({"op": "outcome", "idempotency_key": idempotency_key}).get("outcome")

    def close(self) -> None:
        for ob in list(self._observers):
            ob.close()
        for lease in list(self._leases.values()):
            lease._stop.set()
        if self._conn:
            self._conn.close()


# ---- module level: the "one line" API ---------------------------------------------

_default: Optional[Client] = None


def connect(endpoint: "str | Iterable[str] | None" = None, actor: "Actor | str | None" = None, **kw) -> Client:
    """Connect the default client. ``endpoint`` falls back to ``$DIBS_ENDPOINT``, then ``127.0.0.1:7878``."""
    global _default
    _default = Client(endpoint or os.environ.get("DIBS_ENDPOINT", "127.0.0.1:7878"), actor, **kw)
    return _default


def default_client() -> Client:
    if _default is None:
        connect()
    assert _default is not None
    return _default


def hold(key: str, **kw) -> Lease:
    return default_client().hold(key, **kw)


def hold_all(keys: Iterable[str], **kw) -> "list[Lease]":
    return default_client().hold_all(keys, **kw)


def guard_all(keys: Iterable[str], **kw):
    return default_client().guard_all(keys, **kw)


def _undo(taken: "list[Lease]", borrowed: "list[Lease]") -> None:
    """Release what a hold_all call took; let go (without releasing) of what the same actor already held."""
    _give_back(taken)
    for lease in borrowed:
        lease.detach()


def _give_back(leases: "list[Lease]") -> None:
    for lease in reversed(leases):
        try:
            lease.release()
        except DibsError:
            pass  # it lapses with its window


def status(key: str) -> Optional[dict]:
    return default_client().status(key)


def observe(key: str, on_event: Callable[[dict], None], **kw) -> Observation:
    return default_client().observe(key, on_event, **kw)


def queue(key: str) -> list:
    return default_client().queue(key)


def reprioritize(key: str, token: int, urgency: str, by: "Actor | str | None" = None) -> None:
    return default_client().reprioritize(key, token, urgency, by)


def set_policy(prefix: str, **kw) -> None:
    return default_client().set_policy(prefix, **kw)


def reserve(key: str, token: int, duration: float) -> Reservation:
    return default_client().reserve(key, token, duration)


def extend(key: str, token: int, duration: float) -> Reservation:
    return default_client().extend(key, token, duration)


def renew(key: str, token: int) -> int:
    return default_client().renew(key, token)


def release(key: str, token: int, version: Any = None, fields: Iterable[str] = ()) -> None:
    return default_client().release(key, token, version, fields)


def break_(key: str, then: Optional[int] = None) -> None:
    return default_client().break_(key, then)


def request_turn(key: str, token: int, reason: Optional[str] = None, need: Optional[float] = None, by: "Actor | str | None" = None) -> None:
    return default_client().request_turn(key, token, reason, need, by)


def decline_turn(key: str, token: int, to: int, note: Optional[str] = None) -> None:
    return default_client().decline_turn(key, token, to, note)


def requests(prefix: Optional[str] = None) -> "list[OpenRequest]":
    return default_client().requests(prefix)


def reservation(key: str) -> Optional[Reservation]:
    return default_client().reservation(key)


@asynccontextmanager
async def ahold(key: str, **kw):
    """``async with dibs.ahold(key) as lease:`` for asyncio code (the wait runs in a worker thread)."""
    import asyncio
    stop = kw.setdefault("cancel", threading.Event())   # cancelling the task also stops the wait in line
    try:
        lease = await asyncio.to_thread(hold, key, **kw)
    except asyncio.CancelledError:
        stop.set()
        raise
    try:
        yield lease
    finally:
        await asyncio.to_thread(lease.release)


def held(template: str, **kw) -> Callable:
    """Decorator: hold ``template`` (formatted with the call's arguments) while the function runs.

    ``@dibs.held("order/{order_id}")`` works on plain and ``async def`` functions. The function may take a
    ``lease`` keyword argument to receive the :class:`Lease`."""

    def wrap(fn: Callable) -> Callable:
        sig = inspect.signature(fn)
        wants_lease = "lease" in sig.parameters

        def key_for(args, kwargs) -> str:
            bound = sig.bind_partial(*args, **{k: v for k, v in kwargs.items() if k != "lease"})
            bound.apply_defaults()
            return template.format(**bound.arguments)

        if inspect.iscoroutinefunction(fn):
            @functools.wraps(fn)
            async def awrapper(*args, **kwargs):
                async with ahold(key_for(args, kwargs), **kw) as lease:
                    if wants_lease:
                        kwargs["lease"] = lease
                    return await fn(*args, **kwargs)
            return awrapper

        @functools.wraps(fn)
        def wrapper(*args, **kwargs):
            with hold(key_for(args, kwargs), **kw) as lease:
                if wants_lease:
                    kwargs["lease"] = lease
                return fn(*args, **kwargs)
        return wrapper

    return wrap


def retry_conflicts(fn: Callable[[], Any], attempts: int = 5, base: float = 0.05, cap: float = 2.0,
                    retry_on: Callable[[BaseException], bool] = lambda e: isinstance(e, DibsConflict)) -> Any:
    """Call ``fn`` again when your version check fails, sleeping a random time between 0 and ``min(cap, base * 2**try)``
    seconds (full jitter, so callers that collided do not collide again). ``fn`` must read afresh each time.
    Other errors, and the last conflict, are raised. A lost ack (:class:`DibsUnavailable`) is deliberately not
    retried: ask ``client.outcome(lease.idempotency_key)`` first, because the write may have applied."""
    for i in itertools.count():
        try:
            return fn()
        except Exception as e:
            if i + 1 >= attempts or not retry_on(e):
                raise
            time.sleep(random.uniform(0, min(cap, base * 2 ** i)))
