"""A private ``dibsd`` for your own tests. No dependencies.

::

    from dibs_lock.testing import DibsTestServer

    with DibsTestServer() as server:                 # starts dibsd on a free port, stops it on exit
        client = server.client("alice")              # a dibs_lock.Client already pointed at it
        with client.hold("order/1"):
            ...

It is in-memory (``--dev``), so every server starts empty. The binary is found in this order: the ``exe=``
argument, ``$DIBSD``, ``target/debug/dibsd`` of the Dibs repository above this file, ``dibsd`` on the ``PATH``.
Pass extra ``dibsd`` flags as arguments (``DibsTestServer("--auth-file", path)``); ``stop()`` and ``start()`` again
simulate a server restart on the same port (state is lost, as in production without ``--data``).
"""
from __future__ import annotations

import os
import pathlib
import shutil
import socket
import subprocess
import time
from typing import Optional

from . import Actor, Client

__all__ = ["DibsTestServer", "find_dibsd"]


def find_dibsd(exe: Optional[str] = None) -> str:
    name = "dibsd.exe" if os.name == "nt" else "dibsd"
    for c in (exe, os.environ.get("DIBSD")):
        if c:
            return c
    for up in pathlib.Path(__file__).resolve().parents:
        c = up / "target" / "debug" / name
        if (up / "Cargo.toml").exists() and c.exists():
            return str(c)
    found = shutil.which("dibsd")
    if found:
        return found
    raise FileNotFoundError("dibsd not found: pass exe=, set $DIBSD, put it on the PATH, or run `cargo build -p dibsd`")


def _free_port() -> int:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


class DibsTestServer:
    def __init__(self, *extra_args: str, exe: Optional[str] = None, port: Optional[int] = None, start: bool = True):
        self.exe, self.extra, self.port = find_dibsd(exe), list(extra_args), port or _free_port()
        self._proc: Optional[subprocess.Popen] = None
        if start:
            self.start()

    @property
    def endpoint(self) -> str:
        return f"127.0.0.1:{self.port}"

    def start(self, timeout: float = 10.0) -> "DibsTestServer":
        if self._proc is not None and self._proc.poll() is None:
            return self
        self._proc = subprocess.Popen([self.exe, "--dev", "--listen", self.endpoint, "--tick-ms", "50", *self.extra],
                                      stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        end = time.monotonic() + timeout
        while time.monotonic() < end:
            if self._proc.poll() is not None:
                raise RuntimeError(f"dibsd exited with code {self._proc.returncode}; check the flags {self.extra}")
            try:
                socket.create_connection(("127.0.0.1", self.port), timeout=0.5).close()
                return self
            except OSError:
                time.sleep(0.03)
        self.stop()
        raise TimeoutError("dibsd did not start")

    def stop(self) -> None:
        p, self._proc = self._proc, None
        if p is not None:
            p.kill()
            p.wait()

    def client(self, actor: "Actor | str | None" = None, **kw) -> Client:
        return Client(self.endpoint, actor, **kw)

    def __enter__(self) -> "DibsTestServer":
        return self.start()

    def __exit__(self, *exc) -> None:
        self.stop()
