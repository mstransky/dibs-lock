package dev.dibs;

import java.util.List;
import java.util.Map;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.function.Consumer;

/**
 * A viewer claim: renewed, deduplicated by {@code seq}, resumed after a reconnect. Created by {@link Dibs#observe}.
 * The handler runs on the connection's reader thread, one event at a time; keep it short.
 */
public final class Observation implements AutoCloseable {
    private final Dibs dibs;
    private final String key;
    private final Consumer<Map<String, Object>> onEvent;
    private final Runnable onGap;
    private final List<String> fields;
    private final long windowMs;
    private final Actor actor;
    private final AtomicBoolean stopped = new AtomicBoolean();
    private final Thread thread;
    private volatile Dibs.Conn conn;
    private volatile long token;
    private volatile long renewedAt;
    private long last = -1;

    Observation(Dibs dibs, String key, ObserveOptions o, Actor actor, long windowMs, Consumer<Map<String, Object>> onEvent) {
        this.dibs = dibs;
        this.key = key;
        this.onEvent = onEvent;
        this.onGap = o.onGap;
        this.fields = o.fields;
        this.actor = actor;
        this.windowMs = windowMs;
        this.thread = new Thread(this::run, "dibs-observe-" + key);
        this.thread.setDaemon(true);
    }

    void start() {
        attach(true);
        thread.start();
    }

    private void claim(Dibs.Conn c) {
        Map<String, Object> v = c.request(Dibs.map("op", "observe", "key", key, "actor", Dibs.map("id", actor.id, "kind", actor.kind),
                "window_ms", windowMs, "fields", fields));
        token = ((Number) v.get("token")).longValue();
        renewedAt = System.nanoTime();
    }

    private void attach(boolean first) {
        Dibs.Conn c = dibs.dial();
        c.onEvent = this::deliver;
        try {
            // First time: a since far past the head makes the server answer gap{seq: head}, which is our baseline.
            Long since;
            synchronized (this) { since = first ? Long.valueOf(1L << 53) : (last >= 0 ? Long.valueOf(last) : null); }
            Map<String, Object> req = Dibs.map("op", "watch", "key", key);
            if (since != null) req.put("since", since);
            Map<String, Object> w = c.request(req);
            if ("gap".equals(w.get("result"))) {
                synchronized (this) { last = Math.max(last, ((Number) w.get("seq")).longValue()); }
                if (!first && onGap != null) safely(onGap);
            }
            claim(c);
        } catch (RuntimeException e) {
            c.close();
            throw e;
        }
        conn = c;
    }

    @SuppressWarnings("unchecked")
    private void deliver(Map<String, Object> m) {
        if (stopped.get() || !key.equals(m.get("key"))) return;
        synchronized (this) {
            if (m.get("seq") instanceof Number) {
                long seq = ((Number) m.get("seq")).longValue();
                if (seq <= last) return;
                last = seq;
            }
        }
        // watch turns the server-side field filter off, so filter here
        if ("changed".equals(m.get("event")) && !fields.isEmpty() && m.get("change") instanceof Map) {
            Object fs = ((Map<String, Object>) m.get("change")).get("fields");
            if (fs instanceof List && !((List<?>) fs).isEmpty() && ((List<?>) fs).stream().noneMatch(fields::contains)) return;
        }
        safely(() -> onEvent.accept(m));
    }

    private static void safely(Runnable r) {
        try { r.run(); } catch (RuntimeException ignored) { /* a bad handler must not stop the stream */ }
    }

    private void run() {
        long tick = Math.min(windowMs / 3, 1000);
        while (!stopped.get()) {
            try { Thread.sleep(tick); } catch (InterruptedException e) { return; }
            if (stopped.get()) return;
            try {
                Dibs.Conn c = conn;
                if (c == null || c.dead) attach(false);
                else if ((System.nanoTime() - renewedAt) / 1_000_000 >= windowMs / 3) {
                    try {
                        c.request(Dibs.map("op", "renew", "key", key, "token", token));
                        renewedAt = System.nanoTime();
                    } catch (DibsException.Protocol expired) { // the claim expired while we were away: take a new one
                        claim(c);
                    }
                }
            } catch (DibsException ignored) {
                // Dibs is away: try again next tick; the server expires the claim by itself
            }
        }
    }

    /** For tests: drop the connection as a network failure would. */
    void dropConnectionForTest() { Dibs.Conn c = conn; if (c != null) c.close(); }

    /** Stop observing: sends {@code leave} and closes the connection. */
    @Override public void close() {
        if (!stopped.compareAndSet(false, true)) return;
        thread.interrupt();
        dibs.dropObserver(this);
        Dibs.Conn c = conn;
        if (c != null && !c.dead && token != 0) {
            try { c.request(Dibs.map("op", "leave", "key", key, "token", token)); } catch (DibsException ignored) { /* best effort */ }
        }
        if (c != null) c.close();
    }
}
