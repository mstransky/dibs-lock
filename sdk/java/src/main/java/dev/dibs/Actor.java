package dev.dibs;

import java.util.List;

/** Who is acting. Kinds: human, assisted (an AI drafting for a present person), autonomous (an AI on its own), code (jobs, integrations). */
public final class Actor {
    public static final List<String> KINDS = List.of("human", "assisted", "autonomous", "code");
    public final String id;
    public final String kind;
    /** The person an AI or job acts for, when there is one (optional). */
    public final String principal;

    public Actor(String id, String kind) { this(id, kind, null); }

    public Actor(String id, String kind, String principal) {
        if (!KINDS.contains(kind))
            throw new IllegalArgumentException("kind must be one of " + String.join(", ", KINDS)
                    + " (an AI working alone is autonomous, a job is code)");
        this.id = id;
        this.kind = kind;
        this.principal = principal;
    }

    /** The wire form: {@code {id, kind}} plus {@code principal} when set. */
    java.util.Map<String, Object> json() {
        java.util.Map<String, Object> m = new java.util.LinkedHashMap<>();
        m.put("id", id);
        m.put("kind", kind);
        if (principal != null && !principal.isEmpty()) m.put("principal", principal);
        return m;
    }

    public static Actor human(String id) { return new Actor(id, "human"); }
    public static Actor code(String id) { return new Actor(id, "code"); }
    public static Actor autonomous(String id) { return new Actor(id, "autonomous"); }

    @Override public String toString() { return id + " (" + kind + ")"; }
}
