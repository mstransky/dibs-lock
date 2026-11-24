import dev.dibs.Dibs;
import dev.dibs.DibsTestServer;

import java.net.URI;
import java.net.http.HttpClient;
import java.net.http.HttpRequest;
import java.net.http.HttpResponse;
import java.time.Duration;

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
