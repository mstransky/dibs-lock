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
import socket
import threading
import time
import uuid
from contextlib import asynccontextmanager
from typing import Any, Callable, Iterable, Optional

__all__ = [
    "Client", "Lease", "Actor", "connect", "hold", "ahold", "held", "status", "default_client",
    "DibsError", "DibsUnavailable", "DibsBusy", "DibsWaitTimeout", "DibsProtocolError", "DibsLeaseLost",
]

KINDS = ("human", "assisted", "autonomous", "code")


class DibsError(Exception):
    pass


class DibsUnavailable(DibsError):
    """Dibs cannot be reached. Fail closed: refuse the write (HTTP 503)."""


class DibsWaitTimeout(DibsError):
    pass


class DibsCancelled(DibsError):
    """The ``cancel`` event was set while waiting in line. The claim has left the queue."""


class DibsLeaseLost(DibsError):
    pass


class DibsProtocolError(DibsError):
    def __init__(self, code: str, message: str = "", hint: str = ""):
        super().__init__(f"{code}: {message} {hint}".strip())
        self.code, self.message, self.hint = code, message, hint


class DibsBusy(DibsError):
    """The key is held and ``queue=False`` was asked for."""

    def __init__(self, key: str, owner: Optional["Actor"], expires_in_ms: int, queue_depth: int):
        super().__init__(f"'{key}' is held by {owner.id if owner else 'someone'}")
        self.key, self.owner, self.expires_in_ms, self.queue_depth = key, owner, expires_in_ms, queue_depth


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


class _Conn:
    """One TCP connection, NDJSON, requests multiplexed by id, one reader thread."""

    def __init__(self, endpoint: str, timeout: float):
        host, _, port = endpoint.rpartition(":")
        try:
            self.sock = socket.create_connection((host or "127.0.0.1", int(port)), timeout=timeout)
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
        self.on_event: Optional[Callable[[dict], None]] = None
        threading.Thread(target=self._read, daemon=True, name="dibs-reader").start()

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
        rid = next(self._ids)
        req["id"] = rid
        with self._cv:
            if self.dead:
                raise DibsUnavailable("dibs connection closed")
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
                    raise DibsUnavailable("dibs connection closed")
                left = end - time.monotonic()
                if left <= 0:
                    self._pending.pop(rid, None)
                    raise DibsUnavailable("dibs did not answer in time")
                self._cv.wait(left)
            reply = self._pending.pop(rid)
        if reply.get("result") == "error":
            raise DibsProtocolError(reply.get("code", "unknown"), reply.get("message", ""), reply.get("hint", ""))
        return reply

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


class Client:
    """One multiplexed connection with lazy reconnect. Thread-safe."""

    def __init__(self, endpoints: "str | Iterable[str]" = "127.0.0.1:7878", actor: "Actor | str | None" = None,
                 window: float = 30.0, connect_timeout: float = 2.0):
        self.endpoints = [endpoints] if isinstance(endpoints, str) else list(endpoints)
        if actor is None:
            actor = Actor(os.environ.get("DIBS_ACTOR", f"{os.path.basename(os.sys.argv[0] or 'python')}-{os.getpid()}"),
                          os.environ.get("DIBS_ACTOR_KIND", "code"))
        self.actor = Actor(actor) if isinstance(actor, str) else actor
        self.window, self.connect_timeout = window, connect_timeout
        self._conn: Optional[_Conn] = None
        self._lock = threading.Lock()
        self._leases: dict[int, Lease] = {}
        self._ep = 0
        self._request({"op": "ping"})  # fail early if nobody is there

    def _connect(self) -> _Conn:
        with self._lock:
            if self._conn and not self._conn.dead:
                return self._conn
            last: Optional[Exception] = None
            for _ in range(len(self.endpoints)):
                ep = self.endpoints[self._ep % len(self.endpoints)]
                self._ep += 1
                try:
                    c = _Conn(ep, self.connect_timeout)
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

    def _request(self, req: dict, reconnect: bool = True, timeout: float = 10.0) -> dict:
        c = self._connect() if reconnect else self._conn
        if c is None:
            raise DibsUnavailable("no connection to dibs")
        return c.request(req, timeout)

    # ---- the two calls most apps need -------------------------------------------

    def hold(self, key: str, *, queue: bool = True, window: Optional[float] = None, wait_timeout: Optional[float] = None,
             actor: "Actor | str | None" = None, short: bool = False, intent: Iterable[str] = (),
             on_queued: Optional[Callable[[int], None]] = None, cancel: Optional[threading.Event] = None) -> Lease:
        """Wait for ``key`` to be free, then hold it. Use as ``with dibs.hold(key) as lease:``.

        ``queue=False`` raises :class:`DibsBusy` at once instead of waiting in line. Set the ``cancel`` event
        (for example when the caller hangs up) to stop waiting: the claim leaves the queue and
        :class:`DibsCancelled` is raised."""
        if cancel is not None and cancel.is_set():
            raise DibsCancelled(f"cancelled before waiting for '{key}'")
        a = Actor(actor) if isinstance(actor, str) else (actor or self.actor)
        win = window or self.window
        req: dict = {"op": "acquire", "key": key, "actor": a.to_json(), "window_ms": int(win * 1000),
                     "class": "short" if short else "long"}
        if not queue:
            req["wait"] = False
        if intent:
            req["intent"] = list(intent)
        r = self._request(req)
        res = r.get("result")
        if res == "busy":
            raise DibsBusy(key, _actor(r.get("owner")), int(r.get("expires_in_ms", 0)), int(r.get("queue_depth", 0)))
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

    def status_many(self, keys: Iterable[str]) -> dict:
        return self._request({"op": "status_many", "keys": list(keys)}).get("records", {})

    def outcome(self, idempotency_key: str) -> Optional[dict]:
        return self._request({"op": "outcome", "idempotency_key": idempotency_key}).get("outcome")

    def close(self) -> None:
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


def status(key: str) -> Optional[dict]:
    return default_client().status(key)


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
