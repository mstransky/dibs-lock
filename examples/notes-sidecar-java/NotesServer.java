import com.sun.net.httpserver.HttpExchange;
import com.sun.net.httpserver.HttpServer;
import dev.dibs.Actor;
import dev.dibs.Dibs;
import dev.dibs.DibsApi;
import dev.dibs.Json;
import dev.dibs.DibsException;
import dev.dibs.HoldOptions;
import dev.dibs.Lease;

import java.io.IOException;
import java.net.InetSocketAddress;
import java.nio.charset.StandardCharsets;
import java.time.Duration;
import java.util.List;
import java.util.Map;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.Executors;
import java.util.concurrent.ScheduledExecutorService;
import java.util.concurrent.TimeUnit;
import java.util.regex.Matcher;
import java.util.regex.Pattern;

/**
 * Notes API with Dibs as a sidecar (Java 11, JDK HTTP server, no dependencies).
 *
 * The same API as examples/notes-sidecar-react-ts/server/src/index.ts, so the React screen in
 * ../notes-sidecar-react-ts/web works against it unchanged. People edit through a session (one Dibs hold per person and
 * note, kept alive by the tab's pings); agents and jobs hold the note for one write and wait in line.
 *
 * On top of that, what you add when humans, agents and jobs all edit at once (the "advanced" part of the TypeScript
 * example): a live view per open page (/events, server-sent events), urgency (X-Urgency: high), short work cutting in
 * (X-Work: short), promotion by a person (/promote) and the order with reasons (/queue).
 */
public final class NotesServer {
    static final class Note {
        final String text;
        final long version;
        Note(String text, long version) { this.text = text; this.version = version; }
    }

    static final class Session {
        final Lease lease;
        volatile long lastSeen = System.currentTimeMillis();
        Session(Lease lease) { this.lease = lease; }
    }

    static final Pattern ROUTE = Pattern.compile("^/api/notes/([^/]+)(?:/(claim|release|queue|promote|events))?$");
    static final Pattern TEXT = Pattern.compile("\"text\"\\s*:\\s*\"((?:[^\"\\\\]|\\\\.)*)\"");
    static final long SESSION_IDLE_MS = 30_000;

    private final Dibs dibs;
    private final DibsApi api;
    private final Map<String, Note> notes = new ConcurrentHashMap<>();       // stand-in for your database
    private final Map<String, Session> sessions = new ConcurrentHashMap<>(); // "actor|note" -> the person's edit session
    private final HttpServer http;
    private final ScheduledExecutorService reaper = Executors.newSingleThreadScheduledExecutor(r -> {
        Thread t = new Thread(r, "session-reaper");
        t.setDaemon(true);
        return t;
    });

    public NotesServer(Dibs dibs, int port) throws IOException {
        this.dibs = dibs;
        this.api = new DibsApi(dibs, DibsApi.Mode.READ);
        http = HttpServer.create(new InetSocketAddress("127.0.0.1", port), 0);
        http.setExecutor(Executors.newFixedThreadPool(32));   // an agent's write may wait in line, so not one thread
        http.createContext("/api/notes/", this::handle);
        reaper.scheduleWithFixedDelay(this::reap, 5, 5, TimeUnit.SECONDS);
    }

    public int port() { return http.getAddress().getPort(); }
    public void start() { http.start(); }
    public void stop() { http.stop(0); reaper.shutdownNow(); api.close(); }

    private Note note(String id) { return notes.getOrDefault(id, new Note("", 0)); }

    private void reap() {
        long now = System.currentTimeMillis();
        sessions.forEach((k, s) -> {
            if (s.lease.isLost() || now - s.lastSeen > SESSION_IDLE_MS) {
                sessions.remove(k);
                s.lease.close();
            }
        });
    }

    private void handle(HttpExchange x) throws IOException {
        try {
            Matcher m = ROUTE.matcher(x.getRequestURI().getPath());
            if (!m.matches()) { reply(x, 404, "{\"error\":\"not_found\"}"); return; }
            String id = m.group(1), sub = m.group(2), method = x.getRequestMethod();
            Actor actor;
            // Stand-in for your real authentication. Take the actor from the session, never from a header you do not trust.
            try {
                // (the live stream cannot send headers, so it passes ?user= and ?kind=)
                actor = new Actor(header(x, "x-user", param(x, "user", "anonymous")), header(x, "x-user-kind", param(x, "kind", "human")));
            } catch (IllegalArgumentException e) {
                reply(x, 400, "{\"error\":\"bad_actor_kind\",\"hint\":" + quote(e.getMessage()) + "}");
                return;
            }
            try {
                if (method.equals("GET") && sub == null) read(x, id);
                else if (method.equals("GET") && sub.equals("claim")) claimOf(x, id);
                else if (method.equals("POST") && "claim".equals(sub)) claim(x, id, actor);
                else if (method.equals("POST") && "release".equals(sub)) release(x, id, actor);
                else if (method.equals("PUT") && sub == null) write(x, id, actor);
                else if (method.equals("GET") && "queue".equals(sub)) reply(x, 200, "{\"queue\":" + Json.write(dibs.queue("note/" + id)) + "}");
                else if (method.equals("POST") && "promote".equals(sub)) promote(x, id, actor);
                else if (method.equals("GET") && "events".equals(sub)) events(x, id, actor);
                else reply(x, 405, "{\"error\":\"method_not_allowed\"}");
            } catch (DibsException.Busy e) {
                String owner = e.owner == null ? "null" : "{\"id\":" + quote(e.owner.id) + ",\"kind\":" + quote(e.owner.kind) + "}";
                x.getResponseHeaders().add("Retry-After", String.valueOf(Math.max(1, (e.expiresInMs + 999) / 1000)));
                reply(x, 423, "{\"error\":\"locked\",\"owner\":" + owner + "}");
            } catch (DibsException.WaitTimeout e) {
                reply(x, 423, "{\"error\":\"locked\"}");                      // still held after the whole wait
            } catch (DibsException.Unavailable | DibsException.Protocol e) {
                reply(x, 503, "{\"error\":\"dibs_unavailable\"}");           // fail closed
            }
        } finally {
            x.close();
        }
    }

    private void read(HttpExchange x, String id) throws IOException {
        Note n = note(id);
        reply(x, 200, "{\"id\":" + quote(id) + ",\"text\":" + quote(n.text) + ",\"version\":" + n.version + "}");
    }

    /** Who is editing right now. Separate from the note, so reading a note never needs Dibs. */
    @SuppressWarnings("unchecked")
    private void claimOf(HttpExchange x, String id) throws IOException {
        Map<String, Object> rec = dibs.status("note/" + id);
        Map<String, Object> owner = rec == null ? null : (Map<String, Object>) rec.get("owner");
        if (owner == null) { reply(x, 200, "{\"claim\":null}"); return; }
        Map<String, Object> a = (Map<String, Object>) owner.get("actor");
        reply(x, 200, "{\"claim\":{\"by\":" + quote((String) a.get("id")) + ",\"kind\":" + quote((String) a.get("kind")) + "}}");
    }

    /** Start (or keep alive) an edit session. */
    private void claim(HttpExchange x, String id, Actor actor) throws IOException {
        String k = actor.id + "|" + id;
        Session s = sessions.get(k);
        if (s != null && !s.lease.isLost()) {
            s.lastSeen = System.currentTimeMillis();
        } else {
            // queue(false), so the person is told at once who has it. The hold lasts 15 s without the backend and is renewed for you.
            Lease lease = dibs.hold("note/" + id, HoldOptions.defaults().queue(false).window(Duration.ofSeconds(15)).actor(actor));
            sessions.put(k, new Session(lease));
        }
        reply(x, 200, "{\"claim\":{\"by\":" + quote(actor.id) + ",\"kind\":" + quote(actor.kind) + "}}");
    }

    private void release(HttpExchange x, String id, Actor actor) throws IOException {
        Session s = sessions.remove(actor.id + "|" + id);
        if (s != null) s.lease.close();
        reply(x, 200, "{\"ok\":true}");
    }

    /** A person moves a waiting agent or job up; Dibs audits it and every open page sees the new order at once. */
    private void promote(HttpExchange x, String id, Actor actor) throws IOException {
        String key = "note/" + id;
        String who = Json.parseObject(new String(x.getRequestBody().readAllBytes(), StandardCharsets.UTF_8)).getOrDefault("actor", "").toString();
        Map<String, Object> waiter = dibs.queue(key).stream().filter(w -> who.equals(w.get("actor"))).findFirst().orElse(null);
        if (waiter == null) { reply(x, 404, "{\"error\":\"not waiting\"}"); return; }
        dibs.reprioritize(key, ((Number) waiter.get("token")).longValue(), "high", actor);
        reply(x, 200, "{\"ok\":true,\"queue\":" + Json.write(dibs.queue(key)) + "}");
    }

    /**
     * The live view: one stream per open page, fed by a Dibs observer (read presence). The SDK's DibsApi already speaks
     * the stream; your own code only decides who may open it and writes its events as server-sent events.
     */
    private void events(HttpExchange x, String id, Actor actor) throws IOException {
        DibsApi.Reply r = api.handle("GET", "/observe", Map.of("key", List.of("note/" + id)), null, actor);
        if (r.stream == null) { reply(x, r.status, Json.write(r.body)); return; }
        x.getResponseHeaders().set("Content-Type", "text/event-stream");
        x.getResponseHeaders().set("Cache-Control", "no-cache");
        x.sendResponseHeaders(200, 0);                      // 0: chunked, until the page goes away
        java.io.OutputStream out = x.getResponseBody();
        r.stream.accept(new DibsApi.Sink() {
            private volatile boolean open = true;

            public boolean emit(String event, Object data) {
                try {
                    out.write(("event: " + event + "\ndata: " + Json.write(data) + "\n\n").getBytes(StandardCharsets.UTF_8));
                    out.flush();
                    return true;
                } catch (IOException e) {
                    open = false;                           // the page went away
                    return false;
                }
            }

            public boolean isOpen() { return open; }
        });
    }

    /** Write. Your version check stays: Dibs orders writers, it does not make a write correct. */
    private void write(HttpExchange x, String id, Actor actor) throws IOException {
        long sent;
        try {
            sent = Long.parseLong(header(x, "if-match", "").replace("\"", ""));
        } catch (NumberFormatException e) {
            reply(x, 428, "{\"error\":\"send If-Match with the version you read\"}");
            return;
        }
        String text = textOf(new String(x.getRequestBody().readAllBytes(), StandardCharsets.UTF_8));
        Session s = sessions.get(actor.id + "|" + id);
        if (s != null) {                                    // the person is in an edit session: they already hold the note
            if (s.lease.isLost()) { reply(x, 409, "{\"error\":\"your edit session ended; reload\"}"); return; }
            s.lastSeen = System.currentTimeMillis();
            save(x, id, sent, text, null);
            return;
        }
        // an agent or a job: hold it for this one write, wait up to 10 s in line. `X-Urgency: high` goes ahead of normal
        // waiters; `X-Work: short` (a one-field patch) may cut in under a cap.
        try (Lease lease = dibs.hold("note/" + id, HoldOptions.defaults().window(Duration.ofSeconds(10))
                .waitTimeout(Duration.ofSeconds(10)).actor(actor).intent(List.of("text"))
                .urgency("high".equals(header(x, "x-urgency", "")) ? "high" : "normal")
                .shortWork("short".equals(header(x, "x-work", ""))))) {
            if (lease.isLost()) { reply(x, 409, "{\"error\":\"hold ended; retry\"}"); return; }
            save(x, id, sent, text, lease);
        }
    }

    private synchronized void save(HttpExchange x, String id, long sent, String text, Lease lease) throws IOException {
        Note cur = note(id);
        if (cur.version != sent) { reply(x, 409, "{\"error\":\"stale\",\"version\":" + cur.version + "}"); return; }
        Note next = new Note(text, cur.version + 1);
        notes.put(id, next);
        if (lease != null) lease.report(next.version, "text");
        reply(x, 200, "{\"text\":" + quote(next.text) + ",\"version\":" + next.version + "}");
    }

    // ---- the little JSON this API needs ----

    private static String param(HttpExchange x, String name, String fallback) {
        String q = x.getRequestURI().getQuery();
        if (q == null) return fallback;
        for (String kv : q.split("&")) {
            String[] p = kv.split("=", 2);
            if (p.length == 2 && p[0].equals(name)) return java.net.URLDecoder.decode(p[1], StandardCharsets.UTF_8);
        }
        return fallback;
    }

    private static String header(HttpExchange x, String name, String fallback) {
        String v = x.getRequestHeaders().getFirst(name);
        return v == null ? fallback : v;
    }

    private static void reply(HttpExchange x, int status, String json) throws IOException {
        byte[] b = json.getBytes(StandardCharsets.UTF_8);
        x.getResponseHeaders().set("Content-Type", "application/json");
        x.sendResponseHeaders(status, b.length);
        x.getResponseBody().write(b);
    }

    static String quote(String s) {
        StringBuilder b = new StringBuilder("\"");
        for (char c : s.toCharArray()) {
            if (c == '"') b.append("\\\"");
            else if (c == '\\') b.append("\\\\");
            else if (c == '\n') b.append("\\n");
            else if (c == '\r') b.append("\\r");
            else if (c == '\t') b.append("\\t");
            else if (c < 0x20) b.append(String.format("\\u%04x", (int) c));
            else b.append(c);
        }
        return b.append('"').toString();
    }

    /** The "text" string of a body like {"text":"..."}; empty when there is none. */
    static String textOf(String body) {
        Matcher m = TEXT.matcher(body);
        if (!m.find()) return "";
        StringBuilder b = new StringBuilder();
        String s = m.group(1);
        for (int i = 0; i < s.length(); i++) {
            char c = s.charAt(i);
            if (c != '\\') { b.append(c); continue; }
            char n = s.charAt(++i);
            if (n == 'n') b.append('\n');
            else if (n == 'r') b.append('\r');
            else if (n == 't') b.append('\t');
            else if (n == 'u') { b.append((char) Integer.parseInt(s.substring(i + 1, i + 5), 16)); i += 4; }
            else b.append(n);
        }
        return b.toString();
    }

    public static void main(String[] args) throws Exception {
        Dibs dibs = Dibs.connect();             // $DIBS_ENDPOINT, else 127.0.0.1:7878; fails at startup if Dibs is not there
        NotesServer s = new NotesServer(dibs, 3000);
        s.start();
        System.out.println("notes api on 127.0.0.1:" + s.port());
    }
}
