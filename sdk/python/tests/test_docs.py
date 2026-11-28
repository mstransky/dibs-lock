"""The code shown in docs/sdks.md, run for real. scripts/check-snippets.py keeps the page and this file equal."""
import os, pathlib, sys, unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[1]))
import dibs_lock as dibs
from dibs_lock.testing import DibsTestServer

ROOT = pathlib.Path(__file__).resolve().parents[3]
EXE = os.environ.get("DIBSD") or str(ROOT / "target" / "debug" / ("dibsd.exe" if os.name == "nt" else "dibsd"))


class DocsSnippets(unittest.TestCase):
    def test_guard_a_write(self):
        with DibsTestServer(exe=EXE) as server:
            dibs.connect(server.endpoint, dibs.Actor("alice", "human"))
            order_id = 42
            order = {"total": 10}
            expected_version = 1

            def save(_order, version):
                return version + 1

            # docs:guard-py
            with dibs.hold(f"order/{order_id}") as lease:
                version = save(order, expected_version)
                lease.report(version)
            # docs:end

            self.assertIsNone(dibs.status("order/42"))


if __name__ == "__main__":
    unittest.main()
