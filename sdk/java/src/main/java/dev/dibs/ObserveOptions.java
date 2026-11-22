package dev.dibs;

import java.time.Duration;
import java.util.List;

/** Options for {@link Dibs#observe}. */
public final class ObserveOptions {
    List<String> fields = List.of();
    Duration window;
    Actor actor;
    Runnable onGap;

    public static ObserveOptions defaults() { return new ObserveOptions(); }

    /** Only {@code changed} events that touch one of these fields are delivered (none: all). */
    public ObserveOptions fields(String... v) { fields = List.of(v); return this; }
    /** How long a silent viewer claim lasts; renewed for you. */
    public ObserveOptions window(Duration v) { window = v; return this; }
    public ObserveOptions actor(Actor v) { actor = v; return this; }
    /** Changes were missed and cannot be replayed: re-read the record. */
    public ObserveOptions onGap(Runnable v) { onGap = v; return this; }
}
