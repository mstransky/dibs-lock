package dev.dibs;

import java.util.List;

/** Who is acting. Kinds: human, assisted (an AI drafting for a present person), autonomous (an AI on its own), code (jobs, integrations). */
public final class Actor {
    public static final List<String> KINDS = List.of("human", "assisted", "autonomous", "code");
    public final String id;
    public final String kind;

    public Actor(String id, String kind) {
        if (!KINDS.contains(kind))
            throw new IllegalArgumentException("kind must be one of " + String.join(", ", KINDS)
                    + " (an AI working alone is autonomous, a job is code)");
        this.id = id;
        this.kind = kind;
    }

    public static Actor human(String id) { return new Actor(id, "human"); }
    public static Actor code(String id) { return new Actor(id, "code"); }
    public static Actor autonomous(String id) { return new Actor(id, "autonomous"); }

    @Override public String toString() { return id + " (" + kind + ")"; }
}
