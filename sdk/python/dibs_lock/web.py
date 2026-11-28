"""Web middleware: hold a record while a request that changes it runs. No dependencies.

One rule per governed route, one line to install::

    from dibs_lock.web import DibsASGI, DibsWSGI

    rules = [("PUT", "/notes/{id}", "note/{id}"), ("DELETE", "/notes/{id}", "note/{id}")]
    app = DibsASGI(app, rules)          # FastAPI, Starlette and any other ASGI app
    app = DibsWSGI(app, rules)          # Flask, Django and any other WSGI app

A rule is ``(method, path pattern, key template)``; ``{name}`` in the pattern matches one path segment and is
filled into the key. The hold lasts until the response has been sent. Another actor holds the record: ``423``
with the owner and ``Retry-After`` (pass ``queue=True`` to wait in line instead). Dibs cannot be reached: ``503``
(fail closed). The actor is ``X-Dibs-Actor`` (``REMOTE_USER`` in WSGI, ``scope["user"]`` in ASGI when the stack
sets one), with the kind from ``X-Dibs-Actor-Kind`` (``human``, ``assisted``, ``autonomous``, ``code``; anything
else is a ``400`` that names them). Your own version check stays mandatory (ADR 0003).
"""
from __future__ import annotations

import json
import re
import threading
from typing import Any, Callable, Iterable, Optional, Tuple
from urllib.parse import quote, unquote

from . import (Actor, Client, DibsBusy, DibsCancelled, DibsError, DibsProtocolError, DibsUnavailable, DibsWaitTimeout,
               KINDS, default_client)

__all__ = ["DibsASGI", "DibsWSGI", "Rules"]

_REASONS = {200: "OK", 400: "Bad Request", 403: "Forbidden", 404: "Not Found", 405: "Method Not Allowed",
            409: "Conflict", 423: "Locked", 500: "Internal Server Error", 503: "Service Unavailable"}

Rule = Tuple[str, str, str]


class Rules:
    """Turns ``(method, path)`` into the key to hold, or ``None`` for a route that is not governed."""

    def __init__(self, rules: Iterable[Rule]):
        self._rules = []
        for method, pattern, template in rules:
            rx = "".join(f"(?P<{p[1:-1]}>[^/]+)" if p.startswith("{") else re.escape(p)
                         for p in re.split(r"(\{\w+\})", pattern))
            self._rules.append((method.upper(), re.compile(rx + "$"), template))

    def key(self, method: str, path: str) -> Optional[str]:
        for m, rx, template in self._rules:
            hit = rx.match(path) if m == method.upper() else None
            if hit:
                return template.format(**{k: quote(unquote(v), safe="") for k, v in hit.groupdict().items()})
        return None


def _actor(name: Optional[str], kind: Optional[str]) -> Tuple[Optional[Actor], Optional[Tuple[int, dict]]]:
    kind = kind or "human"
    if kind not in KINDS:
        return None, (400, {"error": "bad_actor_kind", "code": "bad_actor_kind",
                            "hint": f"'{kind}' is not an actor kind; send X-Dibs-Actor-Kind as one of: {', '.join(KINDS)}."})
    return Actor(name or "anonymous", kind), None


def _refusal(key: str, e: BaseException) -> Optional[Tuple[int, dict, dict]]:
    """(status, body, extra headers) for a hold that failed, or None for an error that is not ours."""
    if isinstance(e, DibsBusy):
        wait = max(1, -(-e.expires_in_ms // 1000))
        return (423, {"error": "locked", "code": "locked", "key": key,
                      "owner": e.owner and {"id": e.owner.id, "kind": e.owner.kind},
                      "expires_in_ms": e.expires_in_ms, "queue_depth": e.queue_depth,
                      "hint": "another actor owns this record; retry after expires_in_ms, or install the middleware "
                              "with queue=True to wait in line."}, {"Retry-After": str(wait)})
    if isinstance(e, DibsWaitTimeout):
        return (423, {"error": "wait_timeout", "code": "wait_timeout", "key": key,
                      "hint": "the record stayed busy for the whole wait; retry shortly."}, {"Retry-After": "1"})
    if isinstance(e, (DibsUnavailable, DibsProtocolError)):
        return (503, {"error": "dibs_unavailable", "code": "dibs_unavailable", "key": key,
                      "hint": "the Dibs server cannot be reached, so this write is refused (fail closed); retry shortly."},
                {"Retry-After": "1"})
    return None


class _Base:
    def __init__(self, app: Any, rules: Iterable[Rule], client: Optional[Client] = None, *, queue: bool = False,
                 window: Optional[float] = None, wait_timeout: Optional[float] = None, expose: str = "off",
                 path: str = "/dibs", lease_ttl: float = 30.0):
        self.app, self.rules, self._client = app, Rules(rules), client
        self.opts = {"queue": queue, "window": window, "wait_timeout": wait_timeout}
        if expose not in ("off", "read", "all"):
            raise ValueError("expose must be 'off', 'read' or 'all'")
        self.expose, self.prefix, self._lease_ttl, self._api = expose, "/" + path.strip("/"), lease_ttl, None

    def _api_for(self, path: str):
        """(DibsApi, sub path) when the exposed API serves ``path``, else None."""
        if self.expose == "off" or not (path == self.prefix or path.startswith(self.prefix + "/")):
            return None
        sub = path[len(self.prefix):]
        from .api import DibsApi
        if not DibsApi.is_route(sub):
            return None
        if self._api is None:
            self._api = DibsApi(self.client, self.expose, self._lease_ttl)
        return self._api, sub

    @property
    def client(self) -> Client:
        return self._client or default_client()


class DibsWSGI(_Base):
    """WSGI middleware; the lease is in ``environ["dibs.lease"]`` for the wrapped app."""

    def __call__(self, environ: dict, start_response: Callable) -> Any:
        served = self._api_for(environ.get("PATH_INFO", "/"))
        if served:
            return self._serve_api(served, environ, start_response)
        key = self.rules.key(environ.get("REQUEST_METHOD", "GET"), environ.get("PATH_INFO", "/"))
        if key is None:
            return self.app(environ, start_response)
        actor, bad = _actor(environ.get("REMOTE_USER") or environ.get("HTTP_X_DIBS_ACTOR"),
                            environ.get("HTTP_X_DIBS_ACTOR_KIND"))
        if bad:
            return self._reply(start_response, bad[0], bad[1], {})
        try:
            lease = self.client.hold(key, actor=actor, **self.opts)
        except DibsError as e:
            r = _refusal(key, e)
            if r is None:
                raise
            return self._reply(start_response, *r)
        environ["dibs.lease"] = lease
        try:
            body = self.app(environ, start_response)
        except BaseException:
            lease.release()
            raise
        return _Closing(body, lease)

    def _serve_api(self, served: Any, environ: dict, start_response: Callable) -> Any:
        from urllib.parse import parse_qs
        api, sub = served
        actor, bad = _actor(environ.get("REMOTE_USER") or environ.get("HTTP_X_DIBS_ACTOR"),
                            environ.get("HTTP_X_DIBS_ACTOR_KIND"))
        if bad:
            return self._reply(start_response, bad[0], bad[1], {})
        body = None
        if environ.get("REQUEST_METHOD") in ("POST", "PUT"):
            n = int(environ.get("CONTENT_LENGTH") or 0)
            body = environ["wsgi.input"].read(n) if n else b""
        r = api.handle(environ.get("REQUEST_METHOD", "GET"), sub, parse_qs(environ.get("QUERY_STRING", "")), body, actor)
        if r.stream is not None:
            start_response("200 OK", list(r.headers.items()))
            return r.stream  # a generator: close() on it ends the observation when the browser leaves
        data = r.bytes()
        start_response(f"{r.status} {_REASONS.get(r.status, 'Error')}",
                       [("Content-Type", "application/json"), ("Content-Length", str(len(data))), *r.headers.items()])
        return [data]

    @staticmethod
    def _reply(start_response: Callable, status: int, body: dict, headers: dict) -> list:
        data = json.dumps(body).encode()
        start_response(f"{status} {_REASONS.get(status, 'Error')}",
                       [("Content-Type", "application/json"), ("Content-Length", str(len(data))), *headers.items()])
        return [data]


class _Closing:
    """The hold ends when the server has sent the body and closes it."""

    def __init__(self, body: Any, lease: Any):
        self._body, self._lease = body, lease

    def __iter__(self):
        return iter(self._body)

    def close(self) -> None:
        try:
            close = getattr(self._body, "close", None)
            if close:
                close()
        finally:
            self._lease.release()


class DibsASGI(_Base):
    """ASGI middleware; the lease is in ``scope["dibs.lease"]`` for the wrapped app."""

    async def __call__(self, scope: dict, receive: Callable, send: Callable) -> None:
        if scope.get("type") != "http":
            return await self.app(scope, receive, send)
        served = self._api_for(scope.get("path", "/"))
        key = None if served else self.rules.key(scope.get("method", "GET"), scope.get("path", "/"))
        if key is None and not served:
            return await self.app(scope, receive, send)
        headers = {k.decode("latin-1").lower(): v.decode("latin-1") for k, v in scope.get("headers", [])}
        user = scope.get("user")
        actor, bad = _actor(getattr(user, "username", None) or getattr(user, "name", None) or headers.get("x-dibs-actor"),
                            headers.get("x-dibs-actor-kind"))
        if bad:
            return await self._reply(send, bad[0], bad[1], {})
        if served:
            return await self._serve_api(served, scope, receive, send, actor)
        import asyncio
        cancel = threading.Event()
        try:
            lease = await asyncio.to_thread(self.client.hold, key, actor=actor, cancel=cancel, **self.opts)
        except asyncio.CancelledError:
            cancel.set()                      # the caller hung up while waiting in line: leave the queue
            raise
        except DibsCancelled:
            return
        except DibsError as e:
            r = _refusal(key, e)
            if r is None:
                raise
            return await self._reply(send, *r)
        scope["dibs.lease"] = lease
        try:
            await self.app(scope, receive, send)
        finally:
            await asyncio.to_thread(lease.release)

    async def _serve_api(self, served: Any, scope: dict, receive: Callable, send: Callable, actor: Actor) -> None:
        import asyncio
        from urllib.parse import parse_qs
        api, sub = served
        body = b""
        if scope.get("method") in ("POST", "PUT"):
            more = True
            while more:
                m = await receive()
                body += m.get("body", b"")
                more = m.get("more_body", False)
        q = parse_qs(scope.get("query_string", b"").decode("latin-1"))
        r = await asyncio.to_thread(api.handle, scope.get("method", "GET"), sub, q, body, actor)
        if r.stream is None:
            return await self._reply(send, r.status, r.body or {}, r.headers)
        await send({"type": "http.response.start", "status": 200,
                    "headers": [(k.lower().encode(), v.encode()) for k, v in r.headers.items()]})
        gone = asyncio.Event()

        async def watch() -> None:  # the browser left
            while (await receive()).get("type") != "http.disconnect":
                pass
            gone.set()
        watcher = asyncio.create_task(watch())
        try:
            while not gone.is_set():
                step = asyncio.ensure_future(asyncio.to_thread(next, r.stream, None))
                wait = asyncio.ensure_future(gone.wait())
                done, _ = await asyncio.wait({step, wait}, return_when=asyncio.FIRST_COMPLETED)
                wait.cancel()
                if step not in done:
                    break
                chunk = step.result()
                if chunk is None:
                    break
                await send({"type": "http.response.body", "body": chunk, "more_body": True})
        finally:
            watcher.cancel()
            await asyncio.to_thread(r.stream.close)
        await send({"type": "http.response.body", "body": b""})

    @staticmethod
    async def _reply(send: Callable, status: int, body: dict, headers: dict) -> None:
        data = json.dumps(body).encode()
        await send({"type": "http.response.start", "status": status,
                    "headers": [(b"content-type", b"application/json"), (b"content-length", str(len(data)).encode()),
                                *[(k.lower().encode(), v.encode()) for k, v in headers.items()]]})
        await send({"type": "http.response.body", "body": data})
