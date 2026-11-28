package dev.dibs.spring;

import dev.dibs.Actor;
import dev.dibs.DibsException;

/** What a governed route answers when Dibs says no: the same status, headers and JSON in the servlet and the WebFlux filter. */
final class Refusal {
    final int status;
    final long retryAfterSeconds;
    final String json;

    private Refusal(int status, long retryAfterSeconds, String json) {
        this.status = status;
        this.retryAfterSeconds = retryAfterSeconds;
        this.json = json;
    }

    static Refusal badKind(String kind) {
        return new Refusal(400, 0, "{\"error\":\"bad_actor_kind\",\"code\":\"bad_actor_kind\",\"hint\":"
                + quote("'" + kind + "' is not an actor kind; send X-Dibs-Actor-Kind as one of: "
                        + String.join(", ", Actor.KINDS) + ".") + "}");
    }

    /** The refusal for a failed hold, or null when {@code e} is not one Dibs answers for. */
    static Refusal of(DibsException e, String key) {
        if (e instanceof DibsException.Busy) {
            DibsException.Busy b = (DibsException.Busy) e;
            long wait = Math.max(1, (b.expiresInMs + 999) / 1000);
            return new Refusal(423, wait, "{\"error\":\"locked\",\"code\":\"locked\",\"key\":" + quote(key)
                    + ",\"owner\":" + (b.owner == null ? "null"
                            : "{\"id\":" + quote(b.owner.id) + ",\"kind\":" + quote(b.owner.kind) + "}")
                    + ",\"expires_in_ms\":" + b.expiresInMs + ",\"queue_depth\":" + b.queueDepth
                    + ",\"hint\":" + quote("another actor owns this record; retry after expires_in_ms, "
                            + "or install the filter with queue(true) to wait in line.") + "}");
        }
        if (e instanceof DibsException.WaitTimeout) {
            return new Refusal(423, 1, "{\"error\":\"wait_timeout\",\"code\":\"wait_timeout\",\"key\":" + quote(key)
                    + ",\"hint\":" + quote("the record stayed busy for the whole wait; retry shortly.") + "}");
        }
        if (e instanceof DibsException.Unavailable || e instanceof DibsException.Protocol) {
            return new Refusal(503, 1, "{\"error\":\"dibs_unavailable\",\"code\":\"dibs_unavailable\",\"key\":" + quote(key)
                    + ",\"hint\":" + quote("the Dibs server cannot be reached, so this write is refused "
                            + "(fail closed); retry shortly.") + "}");
        }
        return null;
    }

    static String quote(String s) {
        StringBuilder b = new StringBuilder("\"");
        for (char c : s.toCharArray()) {
            if (c == '"' || c == '\\') b.append('\\').append(c);
            else if (c < 0x20) b.append(String.format("\\u%04x", (int) c));
            else b.append(c);
        }
        return b.append('"').toString();
    }
}
