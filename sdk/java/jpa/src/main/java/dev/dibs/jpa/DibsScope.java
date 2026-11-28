package dev.dibs.jpa;

import java.lang.annotation.Documented;
import java.lang.annotation.ElementType;
import java.lang.annotation.Retention;
import java.lang.annotation.RetentionPolicy;
import java.lang.annotation.Target;

/** Marks an aggregate root and names its key scope: an entity with {@code @DibsScope("order")} and id 42 is held as {@code order/42}. */
@Documented
@Retention(RetentionPolicy.RUNTIME)
@Target(ElementType.TYPE)
public @interface DibsScope {
    /** The key prefix; empty means the lower-cased simple class name. */
    String value() default "";
}
