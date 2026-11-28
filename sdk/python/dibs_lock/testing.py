"""A private ``dibsd`` for your own tests. No dependencies.

::

    from dibs_lock.testing import DibsTestServer

    with DibsTestServer() as server:                 # starts dibsd on a free port, stops it on exit
        client = server.client("alice")              # a dibs_lock.Client already pointed at it
        with client.hold("order/1"):
            ...

It is in-memory (``--dev``), so every server starts empty. The binary is found in this order: the ``exe=``
argument, ``$DIBSD``, the binary shipped in the package (``native/<os>-<arch>/``), ``target/debug/dibsd`` of the Dibs repository above this file, ``dibsd`` on the ``PATH``.
Pass extra ``dibsd`` flags as arguments (``DibsTestServer("--auth-file", path)``); ``stop()`` and ``start()`` again
simulate a server restart on the same port (state is lost, as in production without ``--data``).

Start it with ``"--manual-clock"`` and time stands still until you move it: ``server.advance_clock(31_000)`` ends a
30 s lease at once, with no sleeping. Without that flag ``advance_clock`` raises.
"""
from __future__ import annotations

import json
import os
import pathlib
import platform
import shutil
import socket
import subprocess
import sys
import time
from typing import Optional

from . import Actor, Client

__all__ = ["DibsTestServer", "find_dibsd"]


def _rid() -> str:
    arch = {"amd64": "x64", "x86_64": "x64", "arm64": "arm64", "aarch64": "arm64"}.get(platform.machine().lower(), platform.machine().lower())
    return ("win" if os.name == "nt" else "osx" if sys.platform == "darwin" else "linux") + "-" + arch


def find_dibsd(exe: Optional[str] = None) -> str:
    name = "dibsd.exe" if os.name == "nt" else "dibsd"
    for c in (exe, os.environ.get("DIBSD")):
        if c:
            return c
    bundled = pathlib.Path(__file__).resolve().parent / "native" / _rid() / name   # shipped inside the package
    if bundled.exists():
        if not os.access(bundled, os.X_OK):
            try:
                bundled.chmod(0o755)   # a wheel or a copy may have dropped the bit
            except OSError:
                pass
        return str(bundled)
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
        self._now = 0
        if start:
            self.start()

    @property
    def endpoint(self) -> str:
        return f"127.0.0.1:{self.port}"

    def start(self, timeout: float = 10.0) -> "DibsTestServer":
        if self._proc is not None and self._proc.poll() is None:
            return self
        self._now = 0  # a manual clock starts at 0 with every process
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

    def advance_clock(self, ms: int) -> int:
        """Move the server's manual clock forward by ``ms`` (leases expire, waiters are granted); returns the new time."""
        if "--manual-clock" not in self.extra:
            raise RuntimeError('advance_clock needs DibsTestServer("--manual-clock")')
        if ms < 0:
            raise ValueError("time never goes backwards")
        to = self._now + ms
        with socket.create_connection(("127.0.0.1", self.port), timeout=5) as s:
            s.sendall((json.dumps({"id": 1, "op": "advance", "to": to}) + "\n").encode())
            reply = json.loads(s.makefile("r").readline())
        if reply.get("result") != "ok":
            raise RuntimeError(f"advance failed: {reply}")
        self._now = to
        return to

    def client(self, actor: "Actor | str | None" = None, **kw) -> Client:
        return Client(self.endpoint, actor, **kw)

    def __enter__(self) -> "DibsTestServer":
        return self.start()

    def __exit__(self, *exc) -> None:
        self.stop()
