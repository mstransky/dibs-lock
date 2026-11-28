package dev.dibs.jpa;

import java.lang.annotation.Documented;
import java.lang.annotation.ElementType;
import java.lang.annotation.Retention;
import java.lang.annotation.RetentionPolicy;
import java.lang.annotation.Target;

/**
 * On a child field that points at its aggregate root (usually {@code @ManyToOne}). Adding, changing or removing the
 * child raises the root version by one, once per transaction, so a stale writer fails the version check. The root must
 * be a {@link DibsScope} entity with a JPA {@code @Version}.
 */
@Documented
@Retention(RetentionPolicy.RUNTIME)
@Target({ElementType.FIELD, ElementType.METHOD})
public @interface DibsRoot {
}
