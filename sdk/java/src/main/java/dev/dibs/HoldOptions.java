package dev.dibs;

import java.time.Duration;
import java.util.List;
import java.util.function.BooleanSupplier;
import java.util.function.IntConsumer;

/** Per-call settings for {@link Dibs#hold}. The defaults are right for a UI save. */
public final class HoldOptions {
    boolean queue = true;
    Duration window;
    Duration waitTimeout;
    Actor actor;
    boolean shortWork;
    String urgency = "normal";
    List<String> intent = List.of();
    IntConsumer onQueued;
    BooleanSupplier cancelIf;

    public static HoldOptions defaults() { return new HoldOptions(); }

    /** A copy that never queues (what {@link Dibs#holdAll} uses; the caller's object is left alone). */
    HoldOptions noQueue() {
        HoldOptions c = new HoldOptions();
        c.queue = false;
        c.window = window;
        c.waitTimeout = waitTimeout;
        c.actor = actor;
        c.shortWork = shortWork;
        c.urgency = urgency;
        c.intent = intent;
        c.onQueued = onQueued;
        c.cancelIf = cancelIf;
        return c;
    }
    /** false: throw {@link DibsException.Busy} at once instead of waiting in line. */
    public HoldOptions queue(boolean v) { queue = v; return this; }
    /** How long a silent hold lasts; it is renewed every third of that while you work. Default 30 s. */
    public HoldOptions window(Duration v) { window = v; return this; }
    public HoldOptions waitTimeout(Duration v) { waitTimeout = v; return this; }
    public HoldOptions actor(Actor v) { actor = v; return this; }
    /** Short work may go ahead of long waiters. */
    public HoldOptions shortWork(boolean v) { shortWork = v; return this; }
    /** {@code "high"} goes ahead of {@code "normal"} waiters (a waiter also becomes high after waiting long enough). */
    public HoldOptions urgency(String v) { urgency = v; return this; }
    public HoldOptions intent(List<String> v) { intent = v; return this; }
    public HoldOptions onQueued(IntConsumer v) { onQueued = v; return this; }
    /** Polled while waiting in line (about every 200 ms). When it returns true the claim leaves the queue and
     *  {@link DibsException.Cancelled} is thrown, e.g. {@code .cancelIf(() -> !request.isActive())}. */
    public HoldOptions cancelIf(BooleanSupplier v) { cancelIf = v; return this; }
}
