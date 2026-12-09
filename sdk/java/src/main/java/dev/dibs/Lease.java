package dev.dibs;

import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.UUID;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.ScheduledFuture;
import java.util.concurrent.TimeUnit;

/** A held key, renewed every window/3 until closed. Dibs never takes a hold away mid-write: check {@link #isLost()} before writing. */
public final class Lease implements AutoCloseable {
    private final Dibs dibs;
    private final String key;
    private final long token;
    private final long windowMs;
    private final String idempotencyKey = UUID.randomUUID().toString();
    private final CompletableFuture<Void> lost = new CompletableFuture<>();
    private volatile String lostReason;
    private volatile Map<String, Object> change;
    private volatile long okAt = System.nanoTime();
    private volatile boolean released;
    private ScheduledFuture<?> beat;

    Lease(Dibs dibs, String key, long token, long windowMs) {
        this.dibs = dibs;
        this.key = key;
        this.token = token;
        this.windowMs = windowMs;
    }

    public String key() { return key; }
    /** Usable as a fencing token. */
    public long token() { return token; }
    public String idempotencyKey() { return idempotencyKey; }
    public boolean isLost() { return lost.isDone(); }
    /** True once the key was granted and the heartbeat runs (a claim still waiting in line is not). */
    boolean isGranted() { return beat != null; }
    public String lostReason() { return lostReason; }
    /** Completes when the hold ended or the connection stayed down for a whole window. */
    public CompletableFuture<Void> lost() { return lost; }

    /**
     * Hand the key to a specific waiter ({@code token} from {@link Dibs#queue}) until it releases; then it returns to
     * you. Keep this lease open: it renews as usual while the delegate works. A delegate cannot delegate again.
     */
    public void delegate(long toToken) { dibs.delegate(key, token, toToken); }

    /**
     * Keep this key for {@code duration} of offline work and stop the heartbeat. Dibs holds it with no renewals (capped
     * by the server's {@code reserve_max_ms} and the total limit); others queue behind it. Store the returned key and
     * token; come back with {@link Dibs#extend} and finish with {@link Dibs#release}. After this the lease no longer
     * renews or releases: closing it keeps the reservation. The save still needs your own version check. Needs the
     * {@code +reserve} capability when the server uses an auth file.
     */
    public Reservation reserve(java.time.Duration duration) {
        Reservation r = dibs.reserve(key, token, duration);
        released = true; // the reservation outlives this object
        stop();
        dibs.forget(token);
        return r;
    }

    /**
     * Stop the heartbeat and hand the lease to you: Dibs keeps the key until the window ends, and from now on
     * {@link Dibs#renew} (by {@code key} and {@code token}, from any process) keeps it alive and {@link Dibs#release}
     * ends it. Closing this object afterwards does nothing. Unlike {@link #reserve} it needs no {@code --data} and no
     * capability, and the window stays the one you asked for. Store the {@code token} (it is the return value).
     */
    public long detach() {
        released = true; // the caller owns the hold now
        stop();
        dibs.forget(token);
        return token;
    }

    /** Say which version (and fields) you committed; sent with the release. */
    public void report(Object version, String... fields) {
        Map<String, Object> c = new LinkedHashMap<>();
        c.put("version", String.valueOf(version));
        c.put("fields", List.of(fields));
        change = c;
    }

    void fail(String reason) {
        lostReason = reason;
        lost.complete(null);
    }

    void start() {
        okAt = System.nanoTime();
        beat = dibs.scheduler().scheduleWithFixedDelay(this::tick, windowMs / 3, windowMs / 3, TimeUnit.MILLISECONDS);
    }

    private void tick() {
        if (isLost() || released) return;
        try {
            Map<String, Object> r = dibs.send(Dibs.map("op", "renew", "key", key, "token", token));
            String res = (String) r.get("result");
            if ("owner".equals(res) || "ok".equals(res)) okAt = System.nanoTime();
            else fail("renew answered " + res);
        } catch (DibsException.Protocol e) {
            fail(e.code());
        } catch (DibsException.Unavailable e) {
            if ((System.nanoTime() - okAt) / 1_000_000 > windowMs) fail("connection lost for a whole lease window");
        } catch (RuntimeException ignored) {
            // keep beating
        }
        String why = dibs.endedReason(token);
        if (why != null) fail(why);
    }

    void stop() { if (beat != null) beat.cancel(false); }

    /** Releases the key; safe to call twice. */
    @Override public void close() {
        if (released) return;
        released = true;
        stop();
        dibs.forget(token);
        Map<String, Object> req = Dibs.map("op", "release", "key", key, "token", token, "idempotency_key", idempotencyKey);
        if (change != null) req.put("change", change);
        try {
            dibs.send(req);
        } catch (DibsException.Protocol ignored) {
            // already ended or expired: the caller's version check decides
        }
    }
}
