package dev.dibs;

import java.time.Duration;

/**
 * A key held for offline work: no heartbeat, ends at {@link #expiresAt()} (server epoch milliseconds) unless extended. Keep
 * {@link #key()} and {@link #token()} (for example next to the draft): they are all you need to come back.
 */
public final class Reservation {
    private final String key;
    private final long token;
    private final long expiresAt;
    private final Long firstAt;
    private final Duration remaining;

    Reservation(String key, long token, long expiresAt, Long firstAt, Duration remaining) {
        this.key = key;
        this.token = token;
        this.expiresAt = expiresAt;
        this.firstAt = firstAt;
        this.remaining = remaining;
    }

    public String key() { return key; }
    public long token() { return token; }
    public long expiresAt() { return expiresAt; }
    /** When the first reservation was granted (the total limit counts from here), or {@code null} when not known. */
    public Long firstAt() { return firstAt; }
    /** The time left, when known (from {@link Dibs#reservation}), else {@code null}. */
    public Duration remaining() { return remaining; }

    @Override public String toString() { return "Reservation{" + key + " token=" + token + " expiresAt=" + expiresAt + "}"; }
}
