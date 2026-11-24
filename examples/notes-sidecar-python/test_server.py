"""Runs the example against a real dibsd: python -m unittest test_server  (needs target/debug/dibsd or $DIBSD)."""
import http.client
import json
import os
import sys
import threading
import time
import unittest

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "sdk", "python"))
import server
from dibs_lock import Client
from dibs_lock.testing import DibsTestServer


class NotesApi(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.dibsd = DibsTestServer()
        cls.http = server.make_server(Client(cls.dibsd.endpoint), port=0)
        cls.port = cls.http.server_address[1]
        threading.Thread(target=cls.http.serve_forever, daemon=True).start()

    @classmethod
    def tearDownClass(cls):
        cls.http.shutdown()
        cls.http.server_close()
        cls.dibsd.stop()

    def call(self, method, path, who="alice", kind="human", body=None, headers=None):
        c = http.client.HTTPConnection("127.0.0.1", self.port, timeout=20)
        h = {"x-user": who, "x-user-kind": kind, "content-type": "application/json", **(headers or {})}
        c.request(method, path, json.dumps(body) if body is not None else None, h)
        r = c.getresponse()
        data = json.loads(r.read() or b"null")
        c.close()
        return r.status, data, r

    def test_an_empty_note_reads_at_version_zero_without_dibs(self):
        self.assertEqual(self.call("GET", "/api/notes/n0")[:2], (200, {"id": "n0", "text": "", "version": 0}))

    def test_a_person_edits_through_a_session_and_a_second_person_is_told_who_has_it(self):
        self.assertEqual(self.call("POST", "/api/notes/n1/claim")[0], 200)
        status, body, r = self.call("POST", "/api/notes/n1/claim", who="bob")
        self.assertEqual((status, body["owner"]["id"]), (423, "alice"))
        self.assertTrue(r.getheader("Retry-After"))
        self.assertEqual(self.call("GET", "/api/notes/n1/claim")[1]["claim"]["by"], "alice")
        self.assertEqual(self.call("PUT", "/api/notes/n1", body={"text": "hi"}, headers={"if-match": '"0"'})[1]["version"], 1)
        self.call("POST", "/api/notes/n1/release")
        self.assertIsNone(self.call("GET", "/api/notes/n1/claim")[1]["claim"])

    def test_your_own_version_check_still_runs(self):
        self.call("POST", "/api/notes/n2/claim")
        self.assertEqual(self.call("PUT", "/api/notes/n2", body={"text": "a"}, headers={"if-match": '"0"'})[0], 200)
        status, body, _ = self.call("PUT", "/api/notes/n2", body={"text": "b"}, headers={"if-match": '"0"'})
        self.assertEqual((status, body), (409, {"error": "stale", "version": 1}))
        self.assertEqual(self.call("PUT", "/api/notes/n2", body={"text": "c"})[0], 428)
        self.call("POST", "/api/notes/n2/release")

    def test_an_agent_waits_in_line_behind_a_person_then_writes(self):
        self.call("POST", "/api/notes/n3/claim")
        threading.Timer(0.6, lambda: self.call("POST", "/api/notes/n3/release")).start()
        start = time.monotonic()
        status, body, _ = self.call("PUT", "/api/notes/n3", who="agent-7", kind="autonomous", body={"text": "from agent"},
                                    headers={"if-match": '"0"'})
        self.assertEqual((status, body["text"]), (200, "from agent"))
        self.assertGreater(time.monotonic() - start, 0.4)

    def test_a_bad_actor_kind_is_a_400_that_names_the_kinds(self):
        status, body, _ = self.call("POST", "/api/notes/n4/claim", kind="robot")
        self.assertEqual(status, 400)
        self.assertIn("autonomous", body["hint"])

    def test_dibs_down_refuses_writes_but_reads_still_work(self):
        d = DibsTestServer()
        h = server.make_server(Client(d.endpoint, connect_timeout=1), port=0)
        threading.Thread(target=h.serve_forever, daemon=True).start()
        port, self.port = self.port, h.server_address[1]
        try:
            d.stop()
            self.assertEqual(self.call("POST", "/api/notes/n5/claim")[:2], (503, {"error": "dibs_unavailable"}))
            self.assertEqual(self.call("GET", "/api/notes/n5")[0], 200)
        finally:
            self.port = port
            h.shutdown()
            h.server_close()


if __name__ == "__main__":
    unittest.main()
