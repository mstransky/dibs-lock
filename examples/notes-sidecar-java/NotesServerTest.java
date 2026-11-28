import dev.dibs.Dibs;
import dev.dibs.DibsTestServer;

import java.net.Socket;
import java.net.URI;
import java.net.http.HttpClient;
import java.net.http.HttpRequest;
import java.net.http.HttpResponse;
import java.nio.charset.StandardCharsets;
import java.time.Duration;
import java.util.Map;
import java.util.concurrent.ConcurrentHashMap;

/** Runs the example against a real dibsd (target/debug/dibsd or $DIBSD); exits 1 on a failure. */
public final class NotesServerTest {
    static int failed;
    static final HttpClient HTTP = HttpClient.newHttpClient();
    static int port;

    static final class Reply {
        final int status;
        final String body;
        final String retryAfter;
        Reply(int status, String body, String retryAfter) { this.status = status; this.body = body; this.retryAfter = retryAfter; }
    }

    static Reply call(String method, String path, String who, String kind, String body, String ifMatch) throws Exception {
        HttpRequest.Builder b = HttpRequest.newBuilder(URI.create("http://127.0.0.1:" + port + path)).timeout(Duration.ofSeconds(20))
                .header("x-user", who).header("x-user-kind", kind).header("content-type", "application/json");
        if (ifMatch != null) b.header("if-match", ifMatch);
        b.method(method, body == null ? HttpRequest.BodyPublishers.noBody() : HttpRequest.BodyPublishers.ofString(body));
        HttpResponse<String> r = HTTP.send(b.build(), HttpResponse.BodyHandlers.ofString());
        return new Reply(r.statusCode(), r.body(), r.headers().firstValue("Retry-After").orElse(null));
    }

    static Reply call(String method, String path, String who) throws Exception { return call(method, path, who, "human", null, null); }

    /** Wait until n callers stand in line for the note; returns the queue as the API shows it. */
    static String waiting(String id, int n) throws Exception {
        String q = "";
        for (int i = 0; i < 100; i++) {
            q = call("GET", "/api/notes/" + id + "/queue", "alice").body;
            if (q.split("\"actor\"", -1).length - 1 >= n) return q;
            Thread.sleep(50);
        }
        throw new AssertionError("expected " + n + " waiting, saw " + q);
    }

    /** An agent's write in its own thread; urgentHeader is "x-urgency" to ask for high urgency. */
    static Thread putInBackground(String id, String who, Map<String, Integer> results, String urgentHeader) {
        Thread t = new Thread(() -> {
            try {
                HttpRequest.Builder b = HttpRequest.newBuilder(URI.create("http://127.0.0.1:" + port + "/api/notes/" + id)).timeout(Duration.ofSeconds(20))
                        .header("x-user", who).header("x-user-kind", "autonomous").header("if-match", "\"0\"");
                if (urgentHeader != null) b.header(urgentHeader, "high");
                b.PUT(HttpRequest.BodyPublishers.ofString("{\"text\":\"" + who + "\"}"));
                results.put(who, HTTP.send(b.build(), HttpResponse.BodyHandlers.ofString()).statusCode());
            } catch (Exception e) {
                results.put(who, -1);
            }
        });
        t.start();
        return t;
    }

    static void readUntil(Socket s, StringBuilder seen, String text) throws Exception {
        byte[] buf = new byte[4096];
        while (!seen.toString().contains(text)) {
            int n = s.getInputStream().read(buf);
            check(n > 0, "stream ended before " + text + "; saw " + seen);
            seen.append(new String(buf, 0, n, StandardCharsets.UTF_8));
        }
    }

    static void check(boolean ok, String what) { if (!ok) throw new AssertionError(what); }

    interface Body { void run() throws Exception; }

    static void test(String name, Body b) {
        try { b.run(); System.out.println("ok    " + name); }
        catch (Throwable t) { failed++; System.out.println("FAIL  " + name + ": " + t); }
    }

    public static void main(String[] args) throws Exception {
        try (DibsTestServer dibsd = DibsTestServer.start()) {
            NotesServer app = new NotesServer(Dibs.connect(dibsd.endpoint()), 0);
            app.start();
            port = app.port();
            try {
                test("an empty note reads at version zero without Dibs", () -> {
                    Reply r = call("GET", "/api/notes/n0", "alice");
                    check(r.status == 200 && r.body.equals("{\"id\":\"n0\",\"text\":\"\",\"version\":0}"), r.body);
                });

                test("a person edits through a session and a second person is told who has it", () -> {
                    check(call("POST", "/api/notes/n1/claim", "alice").status == 200, "claim");
                    Reply busy = call("POST", "/api/notes/n1/claim", "bob");
                    check(busy.status == 423 && busy.body.contains("\"alice\"") && busy.retryAfter != null, busy.status + " " + busy.body);
                    check(call("GET", "/api/notes/n1/claim", "bob").body.contains("\"by\":\"alice\""), "claim shows alice");
                    Reply w = call("PUT", "/api/notes/n1", "alice", "human", "{\"text\":\"hi \\\"there\\\"\"}", "\"0\"");
                    check(w.status == 200 && w.body.contains("\"version\":1") && w.body.contains("hi \\\"there\\\""), w.body);
                    call("POST", "/api/notes/n1/release", "alice");
                    check(call("GET", "/api/notes/n1/claim", "bob").body.equals("{\"claim\":null}"), "free after release");
                });

                test("your own version check still runs", () -> {
                    call("POST", "/api/notes/n2/claim", "alice");
                    check(call("PUT", "/api/notes/n2", "alice", "human", "{\"text\":\"a\"}", "\"0\"").status == 200, "first write");
                    Reply stale = call("PUT", "/api/notes/n2", "alice", "human", "{\"text\":\"b\"}", "\"0\"");
                    check(stale.status == 409 && stale.body.contains("\"version\":1"), stale.body);
                    check(call("PUT", "/api/notes/n2", "alice", "human", "{\"text\":\"c\"}", null).status == 428, "no If-Match");
                    call("POST", "/api/notes/n2/release", "alice");
                });

                test("an agent waits in line behind a person, then writes", () -> {
                    call("POST", "/api/notes/n3/claim", "alice");
                    new Thread(() -> { try { Thread.sleep(600); call("POST", "/api/notes/n3/release", "alice"); } catch (Exception ignored) { } }).start();
                    long t0 = System.nanoTime();
                    Reply r = call("PUT", "/api/notes/n3", "agent-7", "autonomous", "{\"text\":\"from agent\"}", "\"0\"");
                    check(r.status == 200 && r.body.contains("from agent"), r.status + " " + r.body);
                    check((System.nanoTime() - t0) / 1_000_000 > 400, "it did not wait");
                });

                test("a bad actor kind is a 400 that names the kinds", () -> {
                    Reply r = call("POST", "/api/notes/n4/claim", "x", "robot", null, null);
                    check(r.status == 400 && r.body.contains("autonomous"), r.status + " " + r.body);
                });

                test("an urgent job that arrives last goes first, and the queue says why", () -> {
                    call("POST", "/api/notes/u1/claim", "alice");
                    Map<String, Integer> results = new ConcurrentHashMap<>();
                    Thread a = putInBackground("u1", "summarizer", results, null);
                    waiting("u1", 1);
                    Thread b = putInBackground("u1", "nightly", results, "x-urgency");
                    String q = waiting("u1", 2);
                    check(q.indexOf("nightly") >= 0 && q.indexOf("nightly") < q.indexOf("summarizer"), q);
                    check(q.contains("\"why\":\"urgent\"") && q.contains("\"why\":\"fifo\""), q);
                    call("POST", "/api/notes/u1/release", "alice");
                    a.join();
                    b.join();
                    check(results.get("nightly") == 200 && results.get("summarizer") == 409, results.toString());   // the other's version was stale
                });

                test("a person promotes a waiting agent", () -> {
                    call("POST", "/api/notes/p1/claim", "alice");
                    Map<String, Integer> results = new ConcurrentHashMap<>();
                    Thread a = putInBackground("p1", "summarizer", results, null);
                    waiting("p1", 1);
                    Thread b = putInBackground("p1", "linter", results, null);
                    waiting("p1", 2);
                    Reply r = call("POST", "/api/notes/p1/promote", "alice", "human", "{\"actor\":\"linter\"}", null);
                    check(r.status == 200 && r.body.indexOf("linter") < r.body.indexOf("summarizer"), r.status + " " + r.body);
                    check(call("POST", "/api/notes/p1/promote", "alice", "human", "{\"actor\":\"nobody\"}", null).status == 404, "nobody");
                    call("POST", "/api/notes/p1/release", "alice");
                    a.join();
                    b.join();
                    check(results.get("linter") == 200 && results.get("summarizer") == 409, results.toString());
                });

                test("the live view streams who has the note", () -> {
                    try (Socket s = new Socket("127.0.0.1", port)) {
                        s.setSoTimeout(10_000);
                        s.getOutputStream().write(("GET /api/notes/l1/events HTTP/1.1\r\nHost: x\r\nx-user: carol\r\n\r\n").getBytes(StandardCharsets.UTF_8));
                        StringBuilder seen = new StringBuilder();
                        readUntil(s, seen, "event: hello");
                        check(seen.toString().contains("text/event-stream"), seen.toString());
                        call("POST", "/api/notes/l1/claim", "bob");
                        readUntil(s, seen, "event: owner");
                        readUntil(s, seen, "\"bob\"");
                        call("POST", "/api/notes/l1/release", "bob");
                    }
                });

                test("Dibs down refuses writes but reads still work", () -> {
                    dibsd.stop();
                    Reply r = call("POST", "/api/notes/n5/claim", "alice");
                    check(r.status == 503 && r.body.contains("dibs_unavailable"), r.status + " " + r.body);
                    check(call("GET", "/api/notes/n5", "alice").status == 200, "read");
                });
            } finally {
                app.stop();
            }
        }
        System.out.println(failed == 0 ? "all passed" : failed + " failed");
        System.exit(failed == 0 ? 0 : 1);
    }
}
