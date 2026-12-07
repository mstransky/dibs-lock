package dev.dibs;

import java.time.Duration;

/** A waiter's request for a turn (ADR 0013): who asks, why, how long they need. {@link #at()} and {@link #expiresAt()} are server epoch milliseconds. */
public final class TurnRequest {
    private final String actor;
    private final String reason;
    private final Duration need;
    private final long at;
    private final long expiresAt;

    TurnRequest(String actor, String reason, Duration need, long at, long expiresAt) {
        this.actor = actor;
        this.reason = reason;
        this.need = need;
        this.at = at;
        this.expiresAt = expiresAt;
    }

    /** Who asked (the actor id the request was made for). */
    public String actor() { return actor; }
    /** Why they ask, or {@code null}. */
    public String reason() { return reason; }
    /** How long they expect to need the key, or {@code null}. */
    public Duration need() { return need; }
    public long at() { return at; }
    public long expiresAt() { return expiresAt; }

    @Override public String toString() { return "TurnRequest{" + actor + (reason == null ? "" : ", \"" + reason + "\"") + "}"; }
}
