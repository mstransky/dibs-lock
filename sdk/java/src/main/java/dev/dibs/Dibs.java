package dev.dibs;

import java.io.BufferedReader;
import java.io.IOException;
import java.io.InputStreamReader;
import java.io.OutputStream;
import java.net.InetSocketAddress;
import java.net.Socket;
import java.nio.charset.StandardCharsets;
import java.time.Duration;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.function.BooleanSupplier;
import java.util.function.Consumer;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.Executors;
import java.util.concurrent.ScheduledExecutorService;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.TimeoutException;
import java.util.function.Supplier;

/**
 * Dibs client: take a record while you edit it, see who has it. Java 11+, no dependencies.
 *
 * <pre>{@code
 * Dibs dibs = Dibs.connect("127.0.0.1:7878");                 // one line to connect
 *
 * dibs.guard("order/" + id, () -> save(order, expectedVersion)); // one line to guard a write
 *
 * try (Lease lease = dibs.hold("order/" + id)) {               // or around a block
 *     lease.report(save(order, expectedVersion));
 * }
 * }</pre>
 *
 * Dibs orders the writers; your database still decides whether a write is correct, so keep the
 * version check. If Dibs cannot be reached, {@code hold} throws {@link DibsException.Unavailable}:
 * refuse the write and keep reads working (fail closed).
 */
public final class Dibs implements AutoCloseable {
    private final String[] endpoints;
    private final Actor actor;
    private final Duration window;
    private final Duration connectTimeout;
    private final Security security;
    private final ScheduledExecutorService scheduler = Executors.newScheduledThreadPool(1, r -> {
        Thread t = new Thread(r, "dibs-heartbeat");
        t.setDaemon(true);
        return t;
    });
    private final ConcurrentHashMap<Long, Lease> leases = new ConcurrentHashMap<>();
    private final java.util.Set<Observation> observers = ConcurrentHashMap.newKeySet();
    private volatile Conn conn;
    private int next;

    private Dibs(String[] endpoints, Actor actor, Duration window, Duration connectTimeout, Security security) {
        this.security = security;
        this.endpoints = endpoints;
        this.actor = actor;
        this.window = window;
        this.connectTimeout = connectTimeout;
    }

    /** Connect to {@code host:port}. The actor comes from {@code $DIBS_ACTOR} / {@code $DIBS_ACTOR_KIND} (default kind: code). */
    public static Dibs connect(String endpoint) { return connect(endpoint, defaultActor()); }

    public static Dibs connect(String endpoint, Actor actor) {
        return connect(new String[] {endpoint}, actor, Duration.ofSeconds(30), Duration.ofSeconds(2));
    }

    /** Connect using {@code $DIBS_ENDPOINT}, else 127.0.0.1:7878. */
    public static Dibs connect() {
        String ep = System.getenv("DIBS_ENDPOINT");
        return connect(ep == null || ep.isEmpty() ? "127.0.0.1:7878" : ep);
    }

    /** Secret and TLS come from {@link Security#fromEnv()}. */
    public static Dibs connect(String[] endpoints, Actor actor, Duration window, Duration connectTimeout) {
        return connect(endpoints, actor, window, connectTimeout, Security.fromEnv());
    }

    public static Dibs connect(String[] endpoints, Actor actor, Duration window, Duration connectTimeout, Security security) {
        Dibs d = new Dibs(endpoints, actor, window, connectTimeout, security);
        d.connection(); // a missing server fails at startup, not at the first write
        return d;
    }

    private static Actor defaultActor() {
        String id = System.getenv("DIBS_ACTOR");
        String kind = System.getenv("DIBS_ACTOR_KIND");
        return new Actor(id == null || id.isEmpty() ? "java-" + ProcessHandle.current().pid() : id,
                kind == null || kind.isEmpty() ? "code" : kind);
    }

    public Actor actor() { return actor; }

    // ---- the calls most apps need -------------------------------------------------

    /** Waits for {@code key}, holds it while {@code body} runs, releases even if it throws. */
    public <T> T guard(String key, Supplier<T> body) { return guard(key, HoldOptions.defaults(), body); }

    public <T> T guard(String key, HoldOptions options, Supplier<T> body) {
        try (Lease lease = hold(key, options)) {
            return body.get();
        }
    }

    public void guard(String key, Runnable body) {
        guard(key, () -> {
            body.run();
            return null;
        });
    }

    public Lease hold(String key) { return hold(key, HoldOptions.defaults()); }

    /** Waits for {@code key} to be free, then holds it. Close the lease (try-with-resources) to release. */
    public Lease hold(String key, HoldOptions o) {
        if (o.cancelIf != null && o.cancelIf.getAsBoolean()) throw new DibsException.Cancelled("cancelled before waiting for '" + key + "'");
        Actor a = o.actor != null ? o.actor : actor;
        long windowMs = (o.window != null ? o.window : window).toMillis();
        Map<String, Object> req = map("op", "acquire", "key", key, "window_ms", windowMs,
                "class", o.shortWork ? "short" : "long", "urgency", o.urgency,
                "actor", a.json());
        if (!o.queue) req.put("wait", false);
        if (!o.intent.isEmpty()) req.put("intent", o.intent);
        Map<String, Object> r = send(req);
        String res = (String) r.get("result");
        if ("busy".equals(res)) throw new DibsException.Busy(key, actorOf(r.get("owner")), num(r.get("expires_in_ms")), (int) num(r.get("queue_depth")));
        if (!o.queue && "queued".equals(res)) // the same actor already waits in line (rule 1): that claim is not ours to wait on or leave
            throw new DibsException.Busy(key, null, 0, (int) num(r.get("position")));
        long token = num(r.get("token"));
        Lease lease = new Lease(this, key, token, windowMs);
        leases.put(token, lease);
        try {
            if ("queued".equals(res)) {
                if (o.onQueued != null) o.onQueued.accept((int) num(r.get("position")));
                String how = waitTurn(lease, windowMs, o.waitTimeout, o.cancelIf);
                if (!"granted".equals(how)) {
                    try { send(map("op", "leave", "key", key, "token", token)); } catch (DibsException ignored) { /* best effort */ }
                    if ("cancelled".equals(how)) throw new DibsException.Cancelled("cancelled while waiting for '" + key + "'");
                    throw new DibsException.WaitTimeout("gave up waiting for '" + key + "' after " + o.waitTimeout);
                }
            }
            send(map("op", "renew", "key", key, "token", token)); // the ack after a grant, then keep it alive
            lease.start();
            if ("queued".equals(res) && o.cancelIf != null && o.cancelIf.getAsBoolean()) { // granted as the caller left: give it back
                lease.close();
                throw new DibsException.Cancelled("cancelled while waiting for '" + key + "'");
            }
            return lease;
        } catch (RuntimeException e) {
            leases.remove(token);
            throw e;
        }
    }

    /** The most keys one {@link #holdAll} call takes. */
    public static final int HOLD_ALL_MAX_KEYS = 32;

    /**
     * Holds every key, or none. Tries the keys in sorted order without waiting; on the first busy key it gives back the
     * ones it took and throws {@link DibsException.BusyAll}, which names every blocked key and its owner. The call
     * only ever gives back what it took itself: a key this connection already holds, and a key the same actor already
     * holds through another connection or process, are returned as they are and never released by the undo or by
     * {@link #guardAll}. Not atomic: others may see part of the set for a moment, and if this process dies mid-way the
     * taken keys lapse with their window. Dibs does not queue a set (a wait for several keys can deadlock), so the
     * {@code queue} option is ignored. Duplicates count once. The leases come back in sorted key order. Close each one
     * (or use {@link #guardAll}) to release.
     */
    public List<Lease> holdAll(List<String> keys, HoldOptions o) { return holdAllParts(keys, o).leases; }

    public List<Lease> holdAll(List<String> keys) { return holdAll(keys, HoldOptions.defaults()); }

    /** Holds every key (see {@link #holdAll}), runs {@code body}, and releases the ones it took, even if it throws. */
    public <T> T guardAll(List<String> keys, Supplier<T> body) {
        HeldSet set = holdAllParts(keys, HoldOptions.defaults());
        try {
            return body.get();
        } finally {
            set.undo();
        }
    }

    /** What one holdAll call holds: all the leases, and which of them it took itself (the rest were already held). */
    private static final class HeldSet {
        final List<Lease> leases;
        final List<Lease> taken;
        final List<Lease> borrowed;
        HeldSet(List<Lease> leases, List<Lease> taken, List<Lease> borrowed) {
            this.leases = leases;
            this.taken = taken;
            this.borrowed = borrowed;
        }
        /** Give back what the call took; let go (without releasing) of what the same actor already held. */
        void undo() {
            giveBack(taken);
            for (Lease l : borrowed) l.detach();
        }
    }

    private HeldSet holdAllParts(List<String> keys, HoldOptions options) {
        HoldOptions o = options.noQueue();
        java.util.TreeSet<String> sorted = new java.util.TreeSet<>(keys);
        if (sorted.isEmpty()) throw new IllegalArgumentException("holdAll needs at least one key");
        if (sorted.size() > HOLD_ALL_MAX_KEYS) throw new IllegalArgumentException("holdAll takes at most " + HOLD_ALL_MAX_KEYS + " keys");
        Map<String, Lease> have = new java.util.HashMap<>();
        for (Lease l : leases.values()) if (l.isGranted() && !l.isLost()) have.put(l.key(), l);
        List<String> todo = new java.util.ArrayList<>(sorted);
        todo.removeAll(have.keySet());
        java.util.Set<String> already = ownedBy((o.actor != null ? o.actor : actor).id, todo);
        Map<String, Lease> got = new java.util.TreeMap<>();
        List<Lease> taken = new java.util.ArrayList<>();
        List<Lease> borrowed = new java.util.ArrayList<>();
        List<DibsException.Busy> blocked = new java.util.ArrayList<>();
        if (!todo.isEmpty() && System.nanoTime() - manyOffUntil >= 0) {
            List<Lease> fast = takeMany(todo, o, already);
            if (fast != null) { // the server took the whole set in one step
                for (Lease l : fast) { (already.contains(l.key()) ? borrowed : taken).add(l); got.put(l.key(), l); }
                got.putAll(have);
                return new HeldSet(new java.util.ArrayList<>(got.values()), taken, borrowed);
            }
        }
        try {
            for (String key : sorted) {
                Lease mine = have.get(key);
                if (mine != null) { got.put(key, mine); continue; }
                try {
                    Lease l = hold(key, o);
                    (already.contains(key) ? borrowed : taken).add(l);
                    got.put(key, l);
                } catch (DibsException.Busy b) {
                    blocked.add(b);
                    break;
                }
            }
        } catch (RuntimeException e) {
            new HeldSet(null, taken, borrowed).undo();
            throw e;
        }
        if (blocked.isEmpty()) return new HeldSet(new java.util.ArrayList<>(got.values()), taken, borrowed);
        new HeldSet(null, taken, borrowed).undo();
        blocked.addAll(otherBlockers(sorted, blocked.get(0).key, have.keySet()));
        throw new DibsException.BusyAll(blocked);
    }

    private volatile long manyOffUntil = System.nanoTime() - 1; // before this time holdAll does not try the server's acquire_many

    /**
     * Tries the server's {@code acquire_many} (all or nothing, one step). Returns the leases, throws
     * {@link DibsException.BusyAll} when keys are in the way, and returns {@code null} when the server cannot do it (an
     * older version, {@code --disable-acquire-many}, or a cluster that is not ready yet): the caller then takes the keys one by one.
     */
    @SuppressWarnings("unchecked")
    private List<Lease> takeMany(List<String> keys, HoldOptions o, java.util.Set<String> already) {
        Actor a = o.actor != null ? o.actor : actor;
        long windowMs = (o.window != null ? o.window : window).toMillis();
        Map<String, Object> req = map("op", "acquire_many", "keys", keys, "window_ms", windowMs,
                "class", o.shortWork ? "short" : "long", "urgency", o.urgency, "actor", a.json());
        if (!o.intent.isEmpty()) req.put("intent", o.intent);
        Map<String, Object> r;
        try {
            r = send(req);
        } catch (DibsException.Protocol e) {
            if (!"bad_request".equals(e.code())) throw e;
            manyOffUntil = System.nanoTime() + java.util.concurrent.TimeUnit.SECONDS.toNanos(30); // try again later: "not available yet" passes once every node is upgraded
            return null;
        }
        if ("busy_many".equals(r.get("result"))) {
            List<DibsException.Busy> blocked = new java.util.ArrayList<>();
            for (Object b : (List<Object>) r.get("blockers")) {
                Map<String, Object> m = (Map<String, Object>) b;
                blocked.add(new DibsException.Busy((String) m.get("key"), actorOf(m.get("owner")), num(m.get("expires_in_ms")), (int) num(m.get("queue_depth"))));
            }
            blocked.sort(java.util.Comparator.comparing(x -> x.key));
            throw new DibsException.BusyAll(blocked);
        }
        List<Lease> made = new java.util.ArrayList<>();
        try {
            for (Object ow : (List<Object>) r.get("owners")) {
                Map<String, Object> m = (Map<String, Object>) ow;
                long token = num(m.get("token"));
                Lease lease = new Lease(this, (String) m.get("key"), token, windowMs);
                leases.put(token, lease);
                made.add(lease); // every grant is known to the undo before the first ack
            }
            for (Lease lease : made) {
                send(map("op", "renew", "key", lease.key(), "token", lease.token())); // the ack after a grant, then keep it alive
                lease.start();
            }
        } catch (RuntimeException e) {
            for (Lease l : made) leases.remove(l.token());
            List<Lease> mine = new java.util.ArrayList<>(), others = new java.util.ArrayList<>();
            for (Lease l : made) (already.contains(l.key()) ? others : mine).add(l);
            new HeldSet(null, mine, others).undo();
            throw e;
        }
        return made;
    }

    /** Which of {@code keys} the actor {@code id} holds right now (one read), so the undo never releases a hold it did not create. */
    @SuppressWarnings("unchecked")
    private java.util.Set<String> ownedBy(String id, List<String> keys) {
        java.util.Set<String> out = new java.util.HashSet<>();
        if (keys.isEmpty()) return out;
        Map<String, Object> recs = statusMany(keys);
        for (String k : keys) {
            Map<String, Object> rec = (Map<String, Object>) recs.get(k);
            Map<String, Object> owner = rec == null ? null : (Map<String, Object>) rec.get("owner");
            Object a = owner == null ? null : owner.get("actor");
            if (a instanceof Map && id.equals(String.valueOf(((Map<String, Object>) a).get("id")))) out.add(k);
        }
        return out;
    }

    private static void giveBack(List<Lease> leases) {
        for (int i = leases.size() - 1; i >= 0; i--) {
            try { leases.get(i).close(); } catch (RuntimeException ignored) { /* it lapses with its window */ }
        }
    }

    /** The keys after {@code firstBlocked} that somebody else holds: so one error names everyone in the way. */
    @SuppressWarnings("unchecked")
    private List<DibsException.Busy> otherBlockers(java.util.SortedSet<String> sorted, String firstBlocked, java.util.Set<String> mine) {
        List<DibsException.Busy> out = new java.util.ArrayList<>();
        List<String> rest = new java.util.ArrayList<>(sorted.tailSet(firstBlocked));
        rest.remove(firstBlocked);
        rest.removeAll(mine);
        if (rest.isEmpty()) return out;
        try {
            Map<String, Object> recs = statusMany(rest);
            long now = System.currentTimeMillis();
            for (String k : rest) {
                Map<String, Object> rec = (Map<String, Object>) recs.get(k);
                Map<String, Object> owner = rec == null ? null : (Map<String, Object>) rec.get("owner");
                if (owner == null) continue;
                Object q = rec.get("queue");
                out.add(new DibsException.Busy(k, actorOf(owner.get("actor")), Math.max(num(owner.get("expires_at")) - now, 0),
                        q instanceof List ? ((List<?>) q).size() : 0));
            }
        } catch (DibsException ignored) { /* the first blocker is enough */ }
        return out;
    }

    private String waitTurn(Lease lease, long windowMs, Duration timeout, BooleanSupplier cancelIf) {
        long end = timeout == null ? Long.MAX_VALUE : System.nanoTime() + timeout.toNanos();
        long every = windowMs / 3;
        long renewedAt = System.nanoTime();
        while (true) {
            if (cancelIf != null && cancelIf.getAsBoolean()) return "cancelled";
            // wake often enough to notice a cancel (200 ms), but renew the queued claim only every window/3
            long untilRenew = Math.max(every - (System.nanoTime() - renewedAt) / 1_000_000, 0);
            long step = Math.min(cancelIf != null ? 200 : Long.MAX_VALUE, untilRenew);
            if (timeout != null) step = Math.min(step, Math.max((end - System.nanoTime()) / 1_000_000, 0));
            if (connection().waitGranted(lease.token(), step)) return "granted";
            if (cancelIf != null && cancelIf.getAsBoolean()) return "cancelled";
            if (timeout != null && System.nanoTime() >= end) return "timeout";
            if ((System.nanoTime() - renewedAt) / 1_000_000 >= every) {
                Map<String, Object> r = send(map("op", "renew", "key", lease.key(), "token", lease.token())); // keeps a queued claim alive
                renewedAt = System.nanoTime();
                if ("owner".equals(r.get("result"))) return "granted";
            }
        }
    }

    /** The server's answer to a ping: {@code now} (its clock, ms); on a cluster node also {@code role} and {@code leader}. */
    public Map<String, Object> ping() {
        Map<String, Object> r = new java.util.LinkedHashMap<>(send(map("op", "ping")));
        r.remove("id");
        r.remove("result");
        return r;
    }

    /** The key's record ({@code owner}, {@code queue}, {@code viewers}), or {@code null} when nobody holds it. */
    @SuppressWarnings("unchecked")
    public Map<String, Object> status(String key) {
        return (Map<String, Object>) send(map("op", "status", "key", key)).get("record");
    }

    /** Records for several keys at once, keyed by key (keys nobody holds are left out). */
    @SuppressWarnings("unchecked")
    public Map<String, Object> statusMany(List<String> keys) {
        Object r = send(map("op", "status_many", "keys", keys)).get("records");
        return r instanceof Map ? (Map<String, Object>) r : new java.util.HashMap<>();
    }

    /** The result of {@link #poll}: the records that changed (a null value: it went idle) and the state to pass back. */
    public static final class Poll {
        public final Map<String, Object> changed;
        public final Map<String, String> state;
        Poll(Map<String, Object> changed, Map<String, String> state) { this.changed = changed; this.state = state; }
    }

    /**
     * What changed since the last look, for a page that polls: {@code Poll r = dibs.poll(keys, last); last = r.state;}.
     * {@code changed} has the records whose owner, queue, viewers or version differ from {@code last} (null value: it
     * went idle); the first call, with {@code last} null or empty, returns every record that is not idle.
     */
    @SuppressWarnings("unchecked")
    public Poll poll(List<String> keys, Map<String, String> last) {
        Map<String, Object> records = statusMany(keys);
        Map<String, Object> changed = new java.util.LinkedHashMap<>();
        Map<String, String> state = new java.util.LinkedHashMap<>();
        for (String k : keys) {
            Map<String, Object> rec = (Map<String, Object>) records.get(k);
            String fp = rec == null ? "" : fingerprint(rec);
            if (!fp.isEmpty()) state.put(k, fp);
            String before = last == null ? "" : last.getOrDefault(k, "");
            if (!fp.equals(before)) changed.put(k, rec);
        }
        return new Poll(changed, state);
    }

    /** Who owns, waits, views and the version, without the lease clocks that change on every renewal. Same text in every SDK. */
    @SuppressWarnings("unchecked")
    public static String fingerprint(Map<String, Object> rec) {
        Object v = rec.get("version");
        return "o" + token(rec.get("owner")) + "|s" + token(rec.get("suspended")) + "|q" + tokens(rec.get("queue"))
                + "|v" + (v == null ? "-" : v) + "|w" + tokens(rec.get("viewers"));
    }

    @SuppressWarnings("unchecked")
    private static String token(Object claim) {
        Object t = claim instanceof Map ? ((Map<String, Object>) claim).get("token") : null;
        return t == null ? "-" : String.valueOf(t);
    }

    private static String tokens(Object list) {
        StringBuilder b = new StringBuilder();
        if (list instanceof List) for (Object c : (List<?>) list) { if (b.length() > 0) b.append(','); b.append(token(c)); }
        return b.toString();
    }

    /**
     * Override the cut-in cap and the aging time for every key under {@code prefix} (the longest matching prefix wins;
     * {@code null} fields use the server value; an aging time of 0 switches aging off). An operator action: in your
     * app, check who may call it.
     */
    public void setPolicy(String prefix, Long cutinCapMs, Long ageToHighMs) {
        Map<String, Object> policy = new java.util.LinkedHashMap<>();
        if (cutinCapMs != null) policy.put("cutin_cap_ms", cutinCapMs);
        if (ageToHighMs != null) policy.put("age_to_high_ms", ageToHighMs);
        send(map("op", "set_policy", "prefix", prefix, "policy", policy));
    }

    /** Like {@link #setPolicy(String, Long, Long)}, with the longest total time of one offline reservation under {@code prefix}. */
    public void setPolicy(String prefix, Long cutinCapMs, Long ageToHighMs, Long reserveMaxTotalMs) {
        Map<String, Object> policy = new java.util.LinkedHashMap<>();
        if (cutinCapMs != null) policy.put("cutin_cap_ms", cutinCapMs);
        if (ageToHighMs != null) policy.put("age_to_high_ms", ageToHighMs);
        if (reserveMaxTotalMs != null) policy.put("reserve_max_total_ms", reserveMaxTotalMs);
        send(map("op", "set_policy", "prefix", prefix, "policy", policy));
    }

    /** Remove the override for {@code prefix}. */
    public void removePolicy(String prefix) { send(map("op", "set_policy", "prefix", prefix)); }

    private static long millis(Duration d) {
        if (d == null || d.isZero() || d.isNegative()) throw new IllegalArgumentException("duration must be positive");
        return Math.max(1, d.toMillis());
    }

    private static Reservation reservationOf(String key, Map<String, Object> r) {
        return new Reservation(key, ((Number) r.get("token")).longValue(), ((Number) r.get("expires_at")).longValue(), null, null);
    }

    /** Make the lease {@code token} on {@code key} an offline reservation of {@code duration} (see {@link Lease#reserve}). */
    public Reservation reserve(String key, long token, Duration duration) {
        return reservationOf(key, send(map("op", "reserve", "key", key, "token", token, "duration_ms", millis(duration))));
    }

    /**
     * Move the end of a reservation to {@code duration} from now. It never moves earlier and is cut at the total limit
     * ({@link DibsException.Protocol} code {@code limit_exceeded} when that is used up). Call it when you come back. Only the
     * actor the token was issued to may use it, from any device.
     */
    public Reservation extend(String key, long token, Duration duration) {
        return reservationOf(key, send(map("op", "extend", "key", key, "token", token, "duration_ms", millis(duration))));
    }

    /**
     * One heartbeat from a stored {@code key} and {@code token} (a lease from {@link Lease#detach}, or any claim you
     * hold): moves the end to now plus the window you asked for at acquire and returns the new end (server epoch ms).
     * It does not ask for a window, the server keeps it. {@link DibsException.Protocol} {@code unknown_token} or
     * {@code not_owner} means the hold is gone; a claim that is only queued or viewing is not a hold and gets
     * {@code not_owner} too. Call it about every third of the window.
     */
    public long renew(String key, long token) {
        Map<String, Object> r = send(map("op", "renew", "key", key, "token", token));
        if (!"owner".equals(r.get("result"))) throw new DibsException.Protocol("not_owner", "renew answered " + r.get("result"), null);
        return num(r.get("expires_at"));
    }

    /** Give the key back from a stored {@code key} and {@code token} (a reservation you come back to). */
    public void release(String key, long token) { send(map("op", "release", "key", key, "token", token)); }

    /** Like {@link #release(String, long)}, telling watchers the version you saved. */
    public void release(String key, long token, Object version, String... fields) {
        Map<String, Object> change = map("version", String.valueOf(version), "fields", List.of(fields));
        send(map("op", "release", "key", key, "token", token, "change", change));
    }

    /** Same as {@link #breakHold(String, Long)} without naming who goes next. */
    public void breakReservation(String key) { breakHold(key, null); }

    /**
     * End the hold on {@code key}, a lease or a reservation, whoever holds it. {@code then} (a queued token) goes next;
     * {@code null} keeps the usual order. An administrator action: needs the {@code +break} capability; code
     * {@code unknown_token} when nobody holds the key, {@code not_queued} when {@code then} is not waiting. The audit log
     * names who broke it.
     */
    public void breakHold(String key, Long then) {
        Map<String, Object> req = map("op", "break", "key", key);
        if (then != null) req.put("then", then);
        send(req);
    }

    /**
     * A waiter asks the owner for a turn (ADR 0013). {@code token} is the waiter's own (from {@link #queue}). Nothing is
     * taken from anyone: the owner accepts with {@code lease.delegate} or declines with {@link #declineTurn}, and a silent
     * owner lets it lapse. {@code reason} and {@code need} may be {@code null}. One open request per claim; a new one
     * replaces it after the server's gap (code {@code limit_exceeded} if too soon or the reason is too long).
     */
    public void requestTurn(String key, long token, String reason, Duration need) { requestTurn(key, token, reason, need, actor); }

    /** Like {@link #requestTurn(String, long, String, Duration)}, for {@code by}: a human may ask for an agent. */
    public void requestTurn(String key, long token, String reason, Duration need, Actor by) {
        Map<String, Object> req = map("op", "request_turn", "key", key, "token", token, "actor", by.json());
        if (reason != null) req.put("reason", reason);
        if (need != null) req.put("need_ms", millis(need));
        send(req);
    }

    /** The owner ({@code token}) declines the request of the waiter {@code to}, with an optional {@code note} the waiter sees. */
    public void declineTurn(String key, long token, long to, String note) {
        Map<String, Object> req = map("op", "decline_turn", "key", key, "token", token, "to", to);
        if (note != null) req.put("note", note);
        send(req);
    }

    /** Open requests for turns on keys under {@code prefix} ({@code null}: all keys), oldest first. An administrator call: needs {@code +break}. */
    @SuppressWarnings("unchecked")
    public List<OpenRequest> requests(String prefix) {
        Map<String, Object> req = map("op", "requests");
        if (prefix != null) req.put("prefix", prefix);
        Object list = send(req).get("requests");
        List<OpenRequest> out = new java.util.ArrayList<>();
        if (!(list instanceof List)) return out;
        for (Object o : (List<Object>) list) {
            Map<String, Object> q = (Map<String, Object>) o;
            Map<String, Object> t = (Map<String, Object>) q.get("request");
            Object need = t.get("need_ms");
            Object left = q.get("reserved_ms_left");
            TurnRequest tr = new TurnRequest((String) t.get("actor"), (String) t.get("reason"),
                need instanceof Number ? Duration.ofMillis(((Number) need).longValue()) : null,
                ((Number) t.get("at")).longValue(), ((Number) t.get("expires_at")).longValue());
            out.add(new OpenRequest((String) q.get("key"), ((Number) q.get("token")).longValue(), (String) q.get("waiter"), tr,
                (String) q.get("owner"), left instanceof Number ? Duration.ofMillis(((Number) left).longValue()) : null));
        }
        return out;
    }

    /** The offline reservation on {@code key} with the time left, or {@code null} when it is free or held by a plain lease. */
    @SuppressWarnings("unchecked")
    public Reservation reservation(String key) {
        Map<String, Object> rec = status(key);
        Object o = rec == null ? null : rec.get("owner");
        if (!(o instanceof Map)) return null;
        Map<String, Object> owner = (Map<String, Object>) o;
        Object r = owner.get("reservation");
        if (!(r instanceof Map)) return null;
        long end = ((Number) owner.get("expires_at")).longValue();
        Object now = ping().get("now");
        Duration left = now instanceof Number ? Duration.ofMillis(Math.max(end - ((Number) now).longValue(), 0)) : null;
        Object first = ((Map<String, Object>) r).get("first_at");
        return new Reservation(key, ((Number) owner.get("token")).longValue(), end, first instanceof Number ? ((Number) first).longValue() : null, left);
    }

    /** Hand the key you hold ({@code token}) to the waiter {@code to} until it releases. Prefer {@link Lease#delegate}. */
    public void delegate(String key, long token, long to) {
        send(map("op", "delegate", "key", key, "token", token, "to", to));
    }

    /** {@link #retryConflicts(Supplier, int, long, long)} with 5 tries, backing off from 50 ms up to 2 s. */
    public static <T> T retryConflicts(Supplier<T> fn) { return retryConflicts(fn, 5, 50, 2000); }

    /**
     * Run {@code fn} again when your version check fails ({@link DibsException.Conflict}), sleeping a random time between
     * 0 and min(capMs, baseMs * 2^try) (full jitter, so callers that collided do not collide again). {@code fn} must
     * read afresh each time. Other exceptions, and the last conflict, are thrown. A lost ack
     * ({@link DibsException.Unavailable}) is deliberately not retried: ask {@link #outcome} first, the write may have applied.
     */
    public static <T> T retryConflicts(Supplier<T> fn, int attempts, long baseMs, long capMs) {
        for (int i = 0; ; i++) {
            try {
                return fn.get();
            } catch (DibsException.Conflict e) {
                if (i + 1 >= attempts) throw e;
                try {
                    Thread.sleep((long) (Math.random() * Math.min(capMs, baseMs * (1L << Math.min(i, 20)))));
                } catch (InterruptedException ie) {
                    Thread.currentThread().interrupt();
                    throw e;
                }
            }
        }
    }

    /**
     * The waiters in promotion order (who gets the key next): maps with {@code token, actor, class, urgency,
     * effective, why}, {@code why} being {@code urgent}, {@code aged}, {@code cut_in} or {@code fifo}.
     * {@code status(key).get("queue")} is the same people in arrival order.
     */
    @SuppressWarnings("unchecked")
    public List<Map<String, Object>> queue(String key) {
        Object q = send(map("op", "status", "key", key)).get("queue");
        return q instanceof List ? (List<Map<String, Object>>) q : List.of();
    }

    /** Change a waiter's urgency (any caller may; {@code token} comes from {@link #queue}). Only queued claims can be changed. */
    public void reprioritize(String key, long token, String urgency) { reprioritize(key, token, urgency, actor); }

    public void reprioritize(String key, long token, String urgency, Actor by) {
        send(map("op", "reprioritize", "key", key, "token", token, "urgency", urgency, "actor", by.json()));
    }

    @SuppressWarnings("unchecked")
    public Map<String, Object> outcome(String idempotencyKey) {
        return (Map<String, Object>) send(map("op", "outcome", "idempotency_key", idempotencyKey)).get("outcome");
    }

    // ---- plumbing -----------------------------------------------------------------

    /**
     * Say you are looking at {@code key} (read presence) and get its events: {@code changed}, {@code granted},
     * {@code ended}, {@code queue_changed}, {@code viewer_joined}, {@code viewer_left}, as parsed JSON maps.
     * Viewers never queue or block anyone. The claim is renewed for you and re-taken after a reconnect; missed
     * changes are replayed, and {@code onGap} fires when they cannot be. Close the result to leave.
     */
    public Observation observe(String key, Consumer<Map<String, Object>> onEvent) { return observe(key, ObserveOptions.defaults(), onEvent); }

    public Observation observe(String key, ObserveOptions o, Consumer<Map<String, Object>> onEvent) {
        Observation ob = new Observation(this, key, o, o.actor != null ? o.actor : actor,
                (o.window != null ? o.window : window).toMillis(), onEvent);
        ob.start();
        observers.add(ob);
        return ob;
    }

    void dropObserver(Observation o) { observers.remove(o); }

    /** A fresh connection of its own (observers keep theirs), trying each endpoint in turn. */
    synchronized Conn dial() {
        checkRefused();
        DibsException last = null;
        for (int i = 0; i < endpoints.length; i++) {
            try { return new Conn(endpoints[next++ % endpoints.length], connectTimeout, security, this::noteRefused); } catch (DibsException e) { last = e; }
        }
        throw last != null ? last : new DibsException.Unavailable("no dibs endpoint");
    }

    ScheduledExecutorService scheduler() { return scheduler; }
    void forget(long token) { leases.remove(token); }

    String endedReason(long token) {
        Conn c = conn;
        return c == null ? null : c.ended.remove(token);
    }

    /** For tests in this package: told the op of every request this client sends. */
    volatile java.util.function.Consumer<String> sentOps;

    Map<String, Object> send(Map<String, Object> req) {
        java.util.function.Consumer<String> spy = sentOps;
        if (spy != null) spy.accept((String) req.get("op"));
        Map<String, Object> r = connection().request(req);
        refusedN = 0; // a connection that works: forget the backoff
        return r;
    }

    private final Object refusedLock = new Object();
    private volatile int refusedN;  // connections the server turned away since one last worked
    private long refusedUntilNs;    // System.nanoTime() before which we do not dial

    /** The server is full: do not dial again at once. Wait 0.1 s, doubling to 5 s, with jitter. */
    void noteRefused() {
        synchronized (refusedLock) {
            refusedN++;
            double ms = Math.min(100.0 * Math.pow(2, Math.min(refusedN - 1, 10)), 5000.0)
                    * (0.5 + java.util.concurrent.ThreadLocalRandom.current().nextDouble() / 2);
            refusedUntilNs = System.nanoTime() + (long) (ms * 1_000_000);
        }
    }

    void checkRefused() {
        long left;
        synchronized (refusedLock) { left = refusedUntilNs - System.nanoTime(); }
        if (refusedN > 0 && left > 0)
            throw new DibsException.Unavailable(String.format(
                    "dibs is at its connection limit (too_many_connections); not dialing for %.1fs", left / 1e9));
    }

    private synchronized Conn connection() {
        Conn c = conn;
        if (c != null && !c.dead) return c;
        checkRefused();
        DibsException last = null;
        for (int i = 0; i < endpoints.length; i++) {
            String ep = endpoints[next++ % endpoints.length];
            try {
                c = new Conn(ep, connectTimeout, security, this::noteRefused);
            } catch (DibsException e) {
                last = e;
                continue;
            }
            for (Lease l : leases.values()) { // claims are server state: renew what we hold
                if (l.isLost()) continue;
                try {
                    c.request(map("op", "renew", "key", l.key(), "token", l.token()));
                } catch (DibsException.Protocol e) {
                    l.fail(e.code());
                } catch (DibsException.Unavailable ignored) {
                    // the heartbeat tries again
                }
            }
            conn = c;
            return c;
        }
        throw last != null ? last : new DibsException.Unavailable("no dibs endpoint");
    }

    @Override public void close() {
        for (Observation o : observers.toArray(new Observation[0])) o.close();
        for (Lease l : leases.values()) l.stop();
        scheduler.shutdownNow();
        Conn c = conn;
        if (c != null) c.close();
    }

    static Map<String, Object> map(Object... kv) {
        Map<String, Object> m = new LinkedHashMap<>();
        for (int i = 0; i < kv.length; i += 2) m.put((String) kv[i], kv[i + 1]);
        return m;
    }

    private static long num(Object o) { return o instanceof Number ? ((Number) o).longValue() : 0; }

    @SuppressWarnings("unchecked")
    private static Actor actorOf(Object o) {
        if (!(o instanceof Map)) return null;
        Map<String, Object> m = (Map<String, Object>) o;
        try {
            return new Actor(String.valueOf(m.get("id")), String.valueOf(m.getOrDefault("kind", "human")),
                    m.get("principal") == null ? null : String.valueOf(m.get("principal")));
        } catch (IllegalArgumentException e) {
            return new Actor(String.valueOf(m.get("id")), "human");
        }
    }

    /** One TCP connection, newline-delimited JSON, requests multiplexed by id, one reader thread. */
    static final class Conn {
        private final Socket sock;
        private final OutputStream out;
        private long ids;
        private final ConcurrentHashMap<Long, CompletableFuture<Map<String, Object>>> pending = new ConcurrentHashMap<>();
        private final ConcurrentHashMap<Long, CompletableFuture<Map<String, Object>>> grants = new ConcurrentHashMap<>();
        final ConcurrentHashMap<Long, String> ended = new ConcurrentHashMap<>();
        volatile boolean dead;
        /** The server was at --max-connections and said so before closing. */
        volatile boolean refused;
        private final Runnable onRefused;
        /** Every pushed event, for observers. */
        volatile Consumer<Map<String, Object>> onEvent;

        Conn(String endpoint, Duration timeout, Security security, Runnable onRefused) {
            this.onRefused = onRefused;
            int i = endpoint.lastIndexOf(':');
            String host = i > 0 ? endpoint.substring(0, i) : "127.0.0.1";
            Socket s = null;
            try {
                s = new Socket();
                s.setTcpNoDelay(true);
                int port = Integer.parseInt(endpoint.substring(i + 1));
                s.connect(new InetSocketAddress(host, port), (int) timeout.toMillis());
                if (security.context() != null) {
                    javax.net.ssl.SSLSocket ssl = (javax.net.ssl.SSLSocket) security.context().getSocketFactory().createSocket(s, host, port, true);
                    javax.net.ssl.SSLParameters p = ssl.getSSLParameters();
                    p.setEndpointIdentificationAlgorithm("HTTPS"); // check the host name against the certificate
                    ssl.setSSLParameters(p);
                    ssl.setSoTimeout((int) timeout.toMillis());
                    ssl.startHandshake();
                    ssl.setSoTimeout(0);
                    s = ssl;
                }
                sock = s;
                out = sock.getOutputStream();
            } catch (IOException | RuntimeException e) {
                if (s != null) { try { s.close(); } catch (IOException ignored) { /* closing */ } }
                throw new DibsException.Unavailable("cannot connect to dibs at " + endpoint + ": " + e.getMessage(), e);
            }
            Thread t = new Thread(this::read, "dibs-reader");
            t.setDaemon(true);
            t.start();
            if (security.token() != null) { // must be the first request on the connection
                try {
                    request(new java.util.HashMap<>(Map.of("op", "auth", "token", security.token())));
                } catch (RuntimeException e) {
                    close();
                    throw e;
                }
            }
        }

        private CompletableFuture<Map<String, Object>> grant(long token) {
            return grants.computeIfAbsent(token, k -> new CompletableFuture<>());
        }

        private void read() {
            try (BufferedReader r = new BufferedReader(new InputStreamReader(sock.getInputStream(), StandardCharsets.UTF_8))) {
                String line;
                while ((line = r.readLine()) != null) {
                    if (line.isBlank()) continue;
                    Map<String, Object> m;
                    try { m = Json.parseObject(line); } catch (RuntimeException e) { continue; }
                    Object ev = m.get("event");
                    if (ev != null) {
                        Consumer<Map<String, Object>> h = onEvent;
                        if (h != null) { try { h.accept(m); } catch (RuntimeException ignored) { /* observers guard themselves */ } }
                        Object tok = m.get("token");
                        if (tok instanceof Number) {
                            long t = ((Number) tok).longValue();
                            if ("granted".equals(ev)) grant(t).complete(m);
                            else if ("ended".equals(ev)) ended.put(t, String.valueOf(m.getOrDefault("reason", "ended")));
                        }
                    } else if ("too_many_connections".equals(m.get("code")) && m.get("id") == null) {
                        refused = true;
                        if (onRefused != null) onRefused.run();
                    } else if (m.get("id") instanceof Number) {
                        CompletableFuture<Map<String, Object>> f = pending.remove(((Number) m.get("id")).longValue());
                        if (f != null) f.complete(m);
                    }
                }
            } catch (IOException ignored) {
                // connection lost
            } finally {
                dead = true;
                DibsException.Unavailable e = new DibsException.Unavailable(closedWhy());
                pending.values().forEach(f -> f.completeExceptionally(e));
                grants.values().forEach(f -> f.completeExceptionally(e));
            }
        }

        private String closedWhy() {
            return refused ? "dibs is at its connection limit (too_many_connections)" : "dibs connection closed";
        }

        /**
         * Send {@code req} and wait for its reply. A {@code rate_limited} reply means the server did not run it, so wait
         * as long as it says and send it again, within 10 seconds.
         */
        Map<String, Object> request(Map<String, Object> req) {
            long end = System.nanoTime() + TimeUnit.SECONDS.toNanos(10);
            while (true) {
                try {
                    return requestOnce(req, Math.max(end - System.nanoTime(), TimeUnit.MILLISECONDS.toNanos(1)));
                } catch (DibsException.Protocol e) {
                    long wait = (long) (Math.min(Math.max(e.retryAfterMs(), 10), 2000)
                            * (1 + java.util.concurrent.ThreadLocalRandom.current().nextDouble() / 4));
                    if (!"rate_limited".equals(e.code()) || System.nanoTime() + TimeUnit.MILLISECONDS.toNanos(wait) >= end) throw e;
                    try {
                        Thread.sleep(wait);
                    } catch (InterruptedException ie) {
                        Thread.currentThread().interrupt();
                        throw new DibsException("interrupted", ie);
                    }
                }
            }
        }

        private Map<String, Object> requestOnce(Map<String, Object> req, long timeoutNanos) {
            if (dead) throw new DibsException.Unavailable(closedWhy());
            long id;
            CompletableFuture<Map<String, Object>> f = new CompletableFuture<>();
            synchronized (this) {
                id = ++ids;
                req.put("id", id);
                pending.put(id, f);
                // The reader sets `dead` before it fails what is pending, so a request added after that sees it here.
                if (dead) {
                    pending.remove(id);
                    throw new DibsException.Unavailable(closedWhy());
                }
                try {
                    out.write((Json.write(req) + "\n").getBytes(StandardCharsets.UTF_8));
                    out.flush();
                } catch (IOException e) {
                    pending.remove(id);
                    close();
                    // A full server says so and closes, and the reader closes this socket after that line: a write that
                    // loses the race is the refusal, not a lost connection.
                    throw new DibsException.Unavailable(refused ? closedWhy() : "dibs connection lost: " + e.getMessage(), e);
                }
            }
            Map<String, Object> reply;
            try {
                reply = f.get(timeoutNanos, TimeUnit.NANOSECONDS);
            } catch (TimeoutException e) {
                pending.remove(id);
                throw new DibsException.Unavailable("dibs did not answer in time");
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
                throw new DibsException("interrupted", e);
            } catch (java.util.concurrent.ExecutionException e) {
                throw e.getCause() instanceof DibsException ? (DibsException) e.getCause() : new DibsException.Unavailable(closedWhy(), e);
            }
            if ("error".equals(reply.get("result")))
                throw new DibsException.Protocol(String.valueOf(reply.getOrDefault("code", "unknown")),
                        (String) reply.get("message"), (String) reply.get("hint"),
                        reply.get("retry_after_ms") instanceof Number ? ((Number) reply.get("retry_after_ms")).longValue() : 0);
            return reply;
        }

        /** True when the grant for {@code token} arrives within {@code ms}. */
        boolean waitGranted(long token, long ms) {
            try {
                grant(token).get(Math.max(ms, 1), TimeUnit.MILLISECONDS);
                grants.remove(token);
                return true;
            } catch (TimeoutException e) {
                return false;
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
                throw new DibsException("interrupted", e);
            } catch (java.util.concurrent.ExecutionException e) {
                throw new DibsException.Unavailable("dibs connection closed while waiting in line", e);
            }
        }

        void close() {
            try { sock.close(); } catch (IOException ignored) { /* closing */ }
        }
    }
}
