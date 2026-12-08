package dev.dibs;

/** Base of all Dibs failures (unchecked). */
public class DibsException extends RuntimeException {
    public DibsException(String m) { super(m); }
    public DibsException(String m, Throwable cause) { super(m, cause); }

    /** Dibs cannot be reached. Fail closed: refuse the write (HTTP 503) and keep reads working. */
    public static final class Unavailable extends DibsException {
        public Unavailable(String m) { super(m); }
        public Unavailable(String m, Throwable c) { super(m, c); }
    }

    /** Throw this from your write when your own version check fails; {@link Dibs#retryConflicts} retries on it. */
    public static final class Conflict extends DibsException {
        public Conflict(String m) { super(m); }
    }

    public static final class WaitTimeout extends DibsException {
        public WaitTimeout(String m) { super(m); }
    }

    /** {@link HoldOptions#cancelIf} said stop while waiting in line. The claim has left the queue. */
    public static final class Cancelled extends DibsException {
        public Cancelled(String m) { super(m); }
    }

    /** The server refused a request; {@link #code()} is the protocol error code. */
    public static final class Protocol extends DibsException {
        private final String code, hint;
        private final long retryAfterMs;
        public Protocol(String code, String message, String hint) { this(code, message, hint, 0); }
        public Protocol(String code, String message, String hint, long retryAfterMs) {
            super((code + ": " + (message == null ? "" : message) + " " + (hint == null ? "" : hint)).trim());
            this.code = code;
            this.hint = hint;
            this.retryAfterMs = retryAfterMs;
        }
        public String code() { return code; }
        /** For {@code rate_limited}: when to send the request again. The SDK already waits and resends for you. */
        public long retryAfterMs() { return retryAfterMs; }
        public String hint() { return hint; }
    }

    /** The key is held and {@code queue(false)} was asked for. */
    public static final class Busy extends DibsException {
        public final String key;
        public final Actor owner;
        public final long expiresInMs;
        public final int queueDepth;
        public Busy(String key, Actor owner, long expiresInMs, int queueDepth) {
            super("'" + key + "' is held by " + (owner == null ? "someone" : owner.id));
            this.key = key;
            this.owner = owner;
            this.expiresInMs = expiresInMs;
            this.queueDepth = queueDepth;
        }
    }

    /** {@link Dibs#holdAll} found keys held by others. Nothing is held: the keys it took were given back. */
    public static final class BusyAll extends DibsException {
        /** Every blocked key with its owner, in key order. The expiry is an estimate from this machine's clock. */
        public final java.util.List<Busy> blocked;
        public BusyAll(java.util.List<Busy> blocked) {
            super(blocked.size() + " key(s) are held by others: " + describe(blocked));
            this.blocked = java.util.List.copyOf(blocked);
        }
        private static String describe(java.util.List<Busy> b) {
            StringBuilder s = new StringBuilder();
            for (Busy x : b) s.append(s.length() == 0 ? "" : ", ").append(x.key).append(" by ").append(x.owner == null ? "someone" : x.owner.id);
            return s.toString();
        }
    }
}
