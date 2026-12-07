package dev.dibs;

import java.time.Duration;

/** An open request as an administrator sees it ({@link Dibs#requests}). {@link #reservedLeft()} is set when the owner holds an offline reservation, which cannot be delegated. */
public final class OpenRequest {
    private final String key;
    private final long token;
    private final String waiter;
    private final TurnRequest request;
    private final String owner;
    private final Duration reservedLeft;

    OpenRequest(String key, long token, String waiter, TurnRequest request, String owner, Duration reservedLeft) {
        this.key = key;
        this.token = token;
        this.waiter = waiter;
        this.request = request;
        this.owner = owner;
        this.reservedLeft = reservedLeft;
    }

    public String key() { return key; }
    /** The waiter's token (what {@link Dibs#breakHold(String, Long)} takes as {@code then}). */
    public long token() { return token; }
    public String waiter() { return waiter; }
    public TurnRequest request() { return request; }
    /** The actor id that holds the key now, or {@code null}. */
    public String owner() { return owner; }
    /** The time left on the owner's reservation, or {@code null} when the owner holds a plain lease. */
    public Duration reservedLeft() { return reservedLeft; }

    @Override public String toString() { return "OpenRequest{" + key + " " + waiter + " token=" + token + "}"; }
}
