"""Runs the example against a real dibsd: python -m unittest test_server  (needs target/debug/dibsd or $DIBSD)."""
import http.client
import json
import os
import socket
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

    def waiting(self, id, n):
        """Wait until n callers stand in line for the note; return the line."""
        q = []
        for _ in range(100):
            q = self.call("GET", f"/api/notes/{id}/queue")[1]["queue"]
            if len(q) >= n:
                return q
            time.sleep(0.05)
        self.fail(f"expected {n} waiting, saw {q}")

    def put_in_background(self, id, who, results, **headers):
        def run():
            results[who] = self.call("PUT", f"/api/notes/{id}", who=who, kind="autonomous", body={"text": who},
                                     headers={"if-match": '"0"', **headers})[0]
        t = threading.Thread(target=run)
        t.start()
        return t

    def test_an_urgent_job_that_arrives_last_goes_first_and_the_queue_says_why(self):
        self.call("POST", "/api/notes/u1/claim")
        results = {}
        a = self.put_in_background("u1", "summarizer", results)
        self.waiting("u1", 1)
        b = self.put_in_background("u1", "nightly", results, **{"x-urgency": "high"})
        q = self.waiting("u1", 2)
        self.assertEqual([(w["actor"], w["why"]) for w in q], [("nightly", "urgent"), ("summarizer", "fifo")])
        self.call("POST", "/api/notes/u1/release")
        a.join(), b.join()
        self.assertEqual(results, {"nightly": 200, "summarizer": 409})     # the first in line wrote; the other's version was stale

    def test_a_person_promotes_a_waiting_agent(self):
        self.call("POST", "/api/notes/p1/claim")
        results = {}
        a = self.put_in_background("p1", "summarizer", results)
        self.waiting("p1", 1)
        b = self.put_in_background("p1", "linter", results)
        self.waiting("p1", 2)
        status, body, _ = self.call("POST", "/api/notes/p1/promote", body={"actor": "linter"})
        self.assertEqual((status, body["queue"][0]["actor"]), (200, "linter"))
        self.assertEqual(self.call("POST", "/api/notes/p1/promote", body={"actor": "nobody"})[0], 404)
        self.call("POST", "/api/notes/p1/release")
        a.join(), b.join()
        self.assertEqual(results, {"linter": 200, "summarizer": 409})

    def test_a_caller_that_hangs_up_leaves_the_line(self):
        self.call("POST", "/api/notes/h1/claim")
        s = socket.create_connection(("127.0.0.1", self.port))
        body = b'{"text": "x"}'
        s.sendall(b"PUT /api/notes/h1 HTTP/1.1\r\nHost: x\r\nx-user: agent-9\r\nx-user-kind: autonomous\r\n"
                  b"if-match: 0\r\ncontent-type: application/json\r\ncontent-length: " + str(len(body)).encode() + b"\r\n\r\n" + body)
        self.waiting("h1", 1)
        s.close()
        for _ in range(100):
            if not self.call("GET", "/api/notes/h1/queue")[1]["queue"]:
                break
            time.sleep(0.05)
        self.assertEqual(self.call("GET", "/api/notes/h1/queue")[1]["queue"], [])
        self.call("POST", "/api/notes/h1/release")

    def test_the_live_view_streams_who_has_the_note(self):
        s = socket.create_connection(("127.0.0.1", self.port), timeout=10)
        s.sendall(b"GET /api/notes/l1/events HTTP/1.1\r\nHost: x\r\nx-user: carol\r\nAccept: text/event-stream\r\n\r\n")
        seen = b""

        def until(text):
            nonlocal seen
            while text not in seen:
                chunk = s.recv(4096)
                self.assertTrue(chunk, f"stream ended before {text!r}; saw {seen!r}")
                seen += chunk

        try:
            until(b"event: hello")
            self.assertIn(b"text/event-stream", seen)
            self.call("POST", "/api/notes/l1/claim", who="bob")
            until(b"event: owner")
            until(b'"bob"')
        finally:
            s.close()
            self.call("POST", "/api/notes/l1/release", who="bob")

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
