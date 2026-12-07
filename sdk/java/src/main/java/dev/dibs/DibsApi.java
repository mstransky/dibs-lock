package dev.dibs;

import java.security.SecureRandom;
import java.time.Duration;
import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.Executors;
import java.util.concurrent.ScheduledExecutorService;
import java.util.concurrent.TimeUnit;
import java.util.function.Consumer;

/**
 * The whole Dibs client as a small HTTP API, for a page, an agent or a script that talks to your backend instead of to
 * Dibs. Framework neutral: a web adapter (see {@code dibs-spring}) turns a request into {@link #handle} and writes the
 * {@link Reply}. The exposed routes are described in {@code docs/sdk-spec.md} ("Exposed API").
 *
 * <p>{@link Mode#READ} serves {@code ping}, {@code status}, {@code status-many}, {@code queue}, {@code outcome},
 * {@code poll} and the live {@code observe} stream. {@link Mode#ALL} adds {@code hold} and its lease routes,
 * {@code reprioritize}, {@code request-turn}, {@code leases/{id}/decline} and {@code policy}. Your own authentication sits in front of these routes; Dibs does not check who
 * may call them. A lease taken over HTTP is kept alive by this object, and released when the caller stops sending
 * heartbeats for {@code leaseTtl}.
 */
public final class DibsApi implements AutoCloseable {
    public enum Mode { READ, ALL }

    /** Receives the events of a live stream; {@link #emit} returns false once the reader is gone. */
    public interface Sink {
        boolean emit(String event, Object data);
        boolean isOpen();
    }

    /** What to send back: a status, headers and a JSON body, or (when {@code stream} is set) a server-sent event stream. */
    public static final class Reply {
        public final int status;
        public final Map<String, Object> body;
        public final Map<String, String> headers = new LinkedHashMap<>();
        /** Runs until the reader disconnects (the sink closes) and returns; the adapter then ends the response. */
        public final Consumer<Sink> stream;

        Reply(int status, Map<String, Object> body, Consumer<Sink> stream) {
            this.status = status;
            this.body = body;
            this.stream = stream;
        }
    }

    private static final class Held {
        final Lease lease;
        final String owner;
        volatile long touched = System.nanoTime();
        Held(Lease lease, String owner) { this.lease = lease; this.owner = owner; }
    }

    private final Dibs dibs;
    private final Mode mode;
    private final long leaseTtlNs;
    private final Map<String, Held> leases = new ConcurrentHashMap<>();
    private final ScheduledExecutorService reaper = Executors.newSingleThreadScheduledExecutor(r -> {
        Thread t = new Thread(r, "dibs-api-reaper");
        t.setDaemon(true);
        return t;
    });
    private final SecureRandom random = new SecureRandom();

    public DibsApi(Dibs dibs, Mode mode) { this(dibs, mode, Duration.ofSeconds(30)); }

    public DibsApi(Dibs dibs, Mode mode, Duration leaseTtl) {
        this.dibs = dibs;
        this.mode = mode;
        this.leaseTtlNs = leaseTtl.toNanos();
        long every = Math.max(100, leaseTtl.toMillis() / 4);
        reaper.scheduleWithFixedDelay(this::reap, every, every, TimeUnit.MILLISECONDS);
    }

    @Override
    public void close() {
        reaper.shutdownNow();
        for (Held h : leases.values()) quietly(h.lease);
        leases.clear();
    }

    private void reap() {
        long now = System.nanoTime();
        leases.entrySet().removeIf(e -> {
            Held h = e.getValue();
            boolean dead = now - h.touched > leaseTtlNs || h.lease.isLost();
            if (dead) quietly(h.lease);
            return dead;
        });
    }

    private static void quietly(Lease l) {
        try { l.close(); } catch (RuntimeException ignored) { /* it expires by itself */ }
    }

    /** True when {@code subPath} (the part after your prefix, starting with a slash) is a route of this API. */
    public static boolean isRoute(String subPath) {
        String first = subPath.startsWith("/") ? subPath.substring(1) : subPath;
        int slash = first.indexOf('/');
        switch (slash < 0 ? first : first.substring(0, slash)) {
            case "ping": case "status": case "status-many": case "queue": case "outcome": case "poll": case "observe":
            case "hold": case "leases": case "reservation": case "reservations": case "reprioritize": case "request-turn": case "policy":
                return true;
            default:
                return false;
        }
    }

    /**
     * @param method  HTTP method
     * @param subPath the path after your prefix, e.g. {@code /status}
     * @param query   query parameters (a name may repeat)
     * @param body    the request body text, or null
     * @param actor   who is asking (taken from your authentication or the {@code X-Dibs-Actor} headers)
     */
    public Reply handle(String method, String subPath, Map<String, List<String>> query, String body, Actor actor) {
        try {
            return route(method.toUpperCase(), subPath, query, body, actor);
        } catch (DibsException.Busy b) {
            Map<String, Object> m = error(423, "locked", "another actor owns this record; retry after expires_in_ms, or send queue:true to wait in line.").body;
            m.put("key", b.key);
            m.put("owner", b.owner == null ? null : Dibs.map("id", b.owner.id, "kind", b.owner.kind));
            m.put("expires_in_ms", b.expiresInMs);
            m.put("queue_depth", b.queueDepth);
            Reply r = new Reply(423, m, null);
            r.headers.put("Retry-After", Long.toString(Math.max(1, (b.expiresInMs + 999) / 1000)));
            return r;
        } catch (DibsException.WaitTimeout e) {
            Reply r = error(423, "wait_timeout", "the record stayed busy for the whole wait; retry shortly.");
            r.headers.put("Retry-After", "1");
            return r;
        } catch (DibsException.Unavailable e) {
            Reply r = error(503, "dibs_unavailable", "the Dibs server cannot be reached (fail closed); retry shortly.");
            r.headers.put("Retry-After", "1");
            return r;
        } catch (DibsException.Protocol e) {
            return error(409, e.code(), e.hint() == null ? e.getMessage() : e.hint());
        } catch (IllegalArgumentException e) {
            return error(400, "bad_request", e.getMessage());
        }
    }

    private Reply route(String method, String path, Map<String, List<String>> q, String body, Actor actor) {
        String[] p = path.replaceAll("^/+|/+$", "").split("/");
        switch (p[0]) {
            case "ping": return get(method, () -> ok(dibs.ping()));
            case "status": return get(method, () -> ok(Dibs.map("record", dibs.status(one(q, "key")))));
            case "status-many": return get(method, () -> ok(Dibs.map("records", dibs.statusMany(all(q, "key")))));
            case "queue": return get(method, () -> ok(Dibs.map("queue", dibs.queue(one(q, "key")))));
            case "outcome": return get(method, () -> ok(Dibs.map("outcome", dibs.outcome(one(q, "idempotency_key")))));
            case "observe": return get(method, () -> observe(one(q, "key"), q, actor));
            case "reservation": return get(method, () -> {
                Reservation x = dibs.reservation(one(q, "key"));
                return ok(Dibs.map("reservation", x == null ? null : Dibs.map("key", x.key(), "token", x.token(), "expires_at", x.expiresAt(),
                        "first_at", x.firstAt(), "remaining_ms", x.remaining() == null ? null : x.remaining().toMillis())));
            });
            case "poll": {
                if (!method.equals("POST")) return wrongMethod("POST");
                Map<String, Object> b = json(body);
                Dibs.Poll r = dibs.poll(strings(b.get("keys")), stringMap(b.get("last")));
                return ok(Dibs.map("changed", r.changed, "state", r.state));
            }
            default:
        }
        if (mode != Mode.ALL) return error(403, "not_exposed", "this route changes records; start the API in mode ALL to serve it.");
        switch (p[0]) {
            case "hold": {
                if (!method.equals("POST")) return wrongMethod("POST");
                return hold(json(body), actor);
            }
            case "leases": return lease(method, p, json(body), actor);
            case "reservations": return reservations(method, p, json(body), actor);
            case "reprioritize": {
                if (!method.equals("POST")) return wrongMethod("POST");
                Map<String, Object> b = json(body);
                dibs.reprioritize(str(b, "key"), num(b, "token"), str(b, "urgency"), actor);
                return ok(Dibs.map("ok", true));
            }
            case "request-turn": {
                if (!method.equals("POST")) return wrongMethod("POST");
                Map<String, Object> b = json(body);
                Long needMs = optNum(b, "need_ms");
                dibs.requestTurn(str(b, "key"), num(b, "token"), b.get("reason") == null ? null : str(b, "reason"),
                        needMs == null ? null : Duration.ofMillis(needMs), actor);
                return ok(Dibs.map("ok", true));
            }
            case "policy": {
                if (method.equals("PUT")) {
                    Map<String, Object> b = json(body);
                    dibs.setPolicy(str(b, "prefix"), optNum(b, "cutin_cap_ms"), optNum(b, "age_to_high_ms"), optNum(b, "reserve_max_total_ms"));
                    return ok(Dibs.map("ok", true));
                }
                if (method.equals("DELETE")) {
                    dibs.removePolicy(one(q, "prefix"));
                    return ok(Dibs.map("ok", true));
                }
                return wrongMethod("PUT, DELETE");
            }
            default:
                return error(404, "not_found", "no such route: " + path);
        }
    }

    private Reply hold(Map<String, Object> b, Actor actor) {
        HoldOptions o = HoldOptions.defaults().actor(actor).queue(Boolean.TRUE.equals(b.get("queue")));
        Long window = optNum(b, "window_ms");
        if (window != null) o.window(Duration.ofMillis(window));
        Long wait = optNum(b, "wait_timeout_ms");
        if (wait != null) o.waitTimeout(Duration.ofMillis(wait));
        if (b.get("urgency") != null) o.urgency(str(b, "urgency"));
        if (Boolean.TRUE.equals(b.get("short_work"))) o.shortWork(true);
        if (b.get("intent") != null) o.intent(strings(b.get("intent")));
        String key = str(b, "key");
        Lease l = dibs.hold(key, o);
        byte[] id = new byte[16];
        random.nextBytes(id);
        StringBuilder hex = new StringBuilder();
        for (byte x : id) hex.append(String.format("%02x", x));
        leases.put(hex.toString(), new Held(l, actor.id));
        return ok(Dibs.map("lease", hex.toString(), "key", key, "token", l.token(), "idempotency_key", l.idempotencyKey()));
    }

    private Reply lease(String method, String[] p, Map<String, Object> b, Actor actor) {
        if (p.length < 2) return error(404, "not_found", "name a lease: /leases/{id}");
        Held h = leases.get(p[1]);
        if (h == null) return error(404, "unknown_lease", "that lease was released, lost or timed out; hold again.");
        if (!h.owner.equals(actor.id)) return error(403, "not_your_lease", "only the actor that took this lease may use it.");
        h.touched = System.nanoTime();
        if (p.length == 2 && method.equals("DELETE")) {
            leases.remove(p[1]);
            h.lease.close();
            return ok(Dibs.map("released", true));
        }
        if (p.length == 3 && method.equals("POST")) {
            switch (p[2]) {
                case "heartbeat":
                    return ok(Dibs.map("ok", !h.lease.isLost(), "lost", h.lease.isLost(), "reason", h.lease.lostReason()));
                case "report": {
                    Object v = b.get("version");
                    if (v == null) throw new IllegalArgumentException("version is required");
                    h.lease.report(v, strings(b.get("fields")).toArray(new String[0]));
                    return ok(Dibs.map("ok", true));
                }
                case "reserve": {
                    Reservation res = h.lease.reserve(Duration.ofMillis(num(b, "duration_ms")));
                    leases.remove(p[1]); // the reservation outlives this adapter lease
                    return ok(Dibs.map("key", res.key(), "token", res.token(), "expires_at", res.expiresAt()));
                }
                case "delegate":
                    h.lease.delegate(num(b, "to"));
                    return ok(Dibs.map("ok", true));
                case "decline":
                    dibs.declineTurn(h.lease.key(), h.lease.token(), num(b, "to"), b.get("note") == null ? null : str(b, "note"));
                    return ok(Dibs.map("ok", true));
                default:
            }
        }
        return error(404, "not_found", "no such lease route");
    }

    /** A stored reservation has no lease here: the token plus the actor it was issued to is the proof, from any device. */
    @SuppressWarnings("unchecked")
    private Reply reservations(String method, String[] p, Map<String, Object> b, Actor actor) {
        if (!method.equals("POST") || p.length != 2 || !(p[1].equals("extend") || p[1].equals("release")))
            return error(404, "not_found", "no such reservation route");
        String key = str(b, "key");
        long token = num(b, "token");
        Map<String, Object> rec = dibs.status(key);
        Object o = rec == null ? null : rec.get("owner");
        if (!(o instanceof Map) || ((Number) ((Map<String, Object>) o).get("token")).longValue() != token)
            return error(404, "unknown_token", "that token does not hold this key any more; it ended or was released.");
        if (!actor.id.equals(ownerOf(rec))) return error(403, "not_your_lease", "only the actor the reservation was issued to may use it.");
        if (p[1].equals("extend")) {
            Reservation res = dibs.extend(key, token, Duration.ofMillis(num(b, "duration_ms")));
            return ok(Dibs.map("key", key, "token", token, "expires_at", res.expiresAt()));
        }
        if (b.get("version") == null) dibs.release(key, token);
        else dibs.release(key, token, b.get("version"), strings(b.get("fields")).toArray(new String[0]));
        return ok(Dibs.map("released", true));
    }

    private Reply observe(String key, Map<String, List<String>> q, Actor actor) {
        List<String> fields = new ArrayList<>();
        for (String f : all(q, "fields")) for (String x : f.split(",")) if (!x.isBlank()) fields.add(x.trim());
        return new Reply(200, null, sink -> {
            String[] last = {null};
            java.util.concurrent.CountDownLatch hello = new java.util.concurrent.CountDownLatch(1); // events wait until hello is out
            boolean[] first = {true};
            // a free key that is taken sends observers no event, so the owner is read from status after each event and every 2 s
            Runnable owner = () -> {
                try {
                    String id = ownerOf(dibs.status(key));
                    synchronized (last) {
                        if (first[0] || !java.util.Objects.equals(id, last[0])) {
                            first[0] = false;
                            last[0] = id;
                            sink.emit("owner", Dibs.map("owner", id));
                        }
                    }
                } catch (DibsException ignored) { /* the next tick tries again */ }
            };
            ObserveOptions o = ObserveOptions.defaults().actor(actor).window(Duration.ofSeconds(15))
                    .fields(fields.toArray(new String[0]))
                    .onGap(() -> {
                        Map<String, Object> rec = null;
                        try { rec = dibs.status(key); } catch (DibsException ignored) { /* the page reads it again */ }
                        sink.emit("reload", rec);
                        owner.run();
                    });
            Observation ob = dibs.observe(key, o, e -> {
                try { hello.await(5, TimeUnit.SECONDS); } catch (InterruptedException ie) { Thread.currentThread().interrupt(); return; }
                Object ev = e.get("event");
                if ("queue_changed".equals(ev)) sink.emit("queue", Dibs.map("depth", e.get("depth"), "queue", e.get("queue"), "bypassed_by", e.get("bypassed_by")));
                else if ("changed".equals(ev)) {
                    Map<String, Object> m = new LinkedHashMap<>();
                    m.put("by", e.get("token"));
                    Object ch = e.get("change");
                    if (ch instanceof Map) for (Map.Entry<?, ?> x : ((Map<?, ?>) ch).entrySet()) m.put(String.valueOf(x.getKey()), x.getValue());
                    sink.emit("changed", m);
                } else if ("viewer_joined".equals(ev) || "viewer_left".equals(ev)) {
                    sink.emit("presence", e);
                    return;
                }
                owner.run();
            });
            try {
                Map<String, Object> rec = dibs.status(key);
                synchronized (last) {
                    first[0] = false;
                    last[0] = ownerOf(rec);
                }
                sink.emit("hello", Dibs.map("record", rec, "queue", dibs.queue(key)));
                hello.countDown();
                int tick = 0;
                while (sink.isOpen()) {
                    try { Thread.sleep(1000); } catch (InterruptedException ie) { Thread.currentThread().interrupt(); break; }
                    if (++tick % 2 == 0) owner.run();
                }
            } finally {
                hello.countDown();
                ob.close();
            }
        });
    }

    @SuppressWarnings("unchecked")
    private static String ownerOf(Map<String, Object> rec) {
        if (rec == null || !(rec.get("owner") instanceof Map)) return null;
        Object a = ((Map<String, Object>) rec.get("owner")).get("actor");
        return a instanceof Map ? (String) ((Map<String, Object>) a).get("id") : null;
    }

    // ---- small helpers ---------------------------------------------------------------

    private interface Op { Reply run(); }

    private static Reply get(String method, Op op) {
        return method.equals("GET") ? op.run() : wrongMethod("GET");
    }

    private static Reply ok(Map<String, Object> body) { return new Reply(200, new LinkedHashMap<>(body), null); }

    private static Reply wrongMethod(String allow) {
        Reply r = error(405, "method_not_allowed", "use " + allow + " for this route");
        r.headers.put("Allow", allow);
        return r;
    }

    private static Reply error(int status, String code, String hint) {
        return new Reply(status, new LinkedHashMap<>(Dibs.map("error", code, "code", code, "hint", hint)), null);
    }

    private static String one(Map<String, List<String>> q, String name) {
        List<String> v = q.get(name);
        if (v == null || v.isEmpty() || v.get(0).isEmpty()) throw new IllegalArgumentException("query parameter '" + name + "' is required");
        return v.get(0);
    }

    private static List<String> all(Map<String, List<String>> q, String name) {
        List<String> v = q.get(name);
        return v == null ? List.of() : v;
    }

    private static Map<String, Object> json(String body) {
        if (body == null || body.isBlank()) return new LinkedHashMap<>();
        try {
            return Json.parseObject(body);
        } catch (RuntimeException e) {
            throw new IllegalArgumentException("the body must be a JSON object");
        }
    }

    private static String str(Map<String, Object> b, String name) {
        Object v = b.get(name);
        if (!(v instanceof String) || ((String) v).isEmpty()) throw new IllegalArgumentException("'" + name + "' is required");
        return (String) v;
    }

    private static long num(Map<String, Object> b, String name) {
        Long v = optNum(b, name);
        if (v == null) throw new IllegalArgumentException("'" + name + "' is required");
        return v;
    }

    private static Long optNum(Map<String, Object> b, String name) {
        Object v = b.get(name);
        if (v == null) return null;
        if (!(v instanceof Number)) throw new IllegalArgumentException("'" + name + "' must be a number");
        return ((Number) v).longValue();
    }

    private static List<String> strings(Object v) {
        List<String> out = new ArrayList<>();
        if (v == null) return out;
        if (!(v instanceof List)) throw new IllegalArgumentException("expected a list of strings");
        for (Object x : (List<?>) v) out.add(String.valueOf(x));
        return out;
    }

    private static Map<String, String> stringMap(Object v) {
        Map<String, String> out = new LinkedHashMap<>();
        if (v instanceof Map) for (Map.Entry<?, ?> e : ((Map<?, ?>) v).entrySet()) out.put(String.valueOf(e.getKey()), String.valueOf(e.getValue()));
        return out;
    }
}
