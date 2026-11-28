package dev.dibs.spring;

import java.lang.annotation.Documented;
import java.lang.annotation.ElementType;
import java.lang.annotation.Retention;
import java.lang.annotation.RetentionPolicy;
import java.lang.annotation.Target;

/**
 * Hold a record while this method runs:
 *
 * <pre>{@code
 * @Held("note/{id}")
 * public void rename(long id, String title) { ... }      // @Held("note/{note.id}") reads a property of a parameter
 * }</pre>
 *
 * {@code {name}} is filled from the parameter of that name (compile with {@code -parameters}, as Spring Boot's
 * plugins do) or from {@code {0}}, {@code {1}} by position; {@code {note.id}} reads a property of a parameter. The
 * hold ends when the method returns or throws. Another actor holds the record and {@link #queue()} is false: the call
 * throws {@code DibsException.Busy}; Dibs cannot be reached: it throws {@code DibsException.Unavailable} (fail
 * closed). Works on Spring beans called from outside the bean (a proxy), like {@code @Transactional}. The caller's
 * own version check stays mandatory (ADR 0003); inside the method {@link HeldLease#current()} is the lease.
 */
@Documented
@Target(ElementType.METHOD)
@Retention(RetentionPolicy.RUNTIME)
public @interface Held {
    /** The key template, for example {@code "note/{id}"}. */
    String value();

    /** true (default): wait in line behind the current owner. false: throw at once when the record is held. */
    boolean queue() default true;

    /** Seconds to wait in line before giving up; 0 waits as long as it takes. */
    int waitTimeoutSeconds() default 0;

    /** {@code "high"} goes ahead of {@code "normal"} waiters. */
    String urgency() default "normal";
}
