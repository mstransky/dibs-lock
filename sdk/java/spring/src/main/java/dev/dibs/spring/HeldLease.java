package dev.dibs.spring;

import dev.dibs.Lease;

/** The lease of the {@link Held} method running on this thread, for {@code lease.report(version, fields)}. */
public final class HeldLease {
    private static final ThreadLocal<Lease> CURRENT = new ThreadLocal<>();

    private HeldLease() {}

    /** The lease, or null outside a {@link Held} method. */
    public static Lease current() { return CURRENT.get(); }

    static Lease swap(Lease lease) {
        Lease before = CURRENT.get();
        if (lease == null) CURRENT.remove(); else CURRENT.set(lease);
        return before;
    }
}
