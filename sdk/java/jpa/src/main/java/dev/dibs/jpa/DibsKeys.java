package dev.dibs.jpa;

import java.lang.reflect.Field;
import java.net.URLEncoder;
import java.nio.charset.StandardCharsets;
import javax.persistence.EmbeddedId;
import javax.persistence.Id;

/** Turns an entity into the Dibs key that guards its aggregate: {@code order/42}, or the key of a child's root. Field access only. */
public final class DibsKeys {
    private DibsKeys() {}

    /** The key of a {@link DibsScope} entity, or of the root of a child that has a {@link DibsRoot} field. */
    public static String keyOf(Object entity) {
        Object root = rootOf(entity);
        if (root == null) {
            throw new IllegalArgumentException(unproxy(entity.getClass()).getName() + " has no @DibsScope and no @DibsRoot field");
        }
        Class<?> type = unproxy(root.getClass());
        DibsScope scope = type.getAnnotation(DibsScope.class);
        if (scope == null) {
            throw new IllegalArgumentException(type.getName() + " has no @DibsScope, so it has no Dibs key");
        }
        String name = scope.value().isEmpty() ? type.getSimpleName().toLowerCase() : scope.value();
        Object id = idOf(root, type);
        if (id == null) throw new IllegalStateException(type.getSimpleName() + " has no id yet; save it before holding it");
        return name + "/" + URLEncoder.encode(String.valueOf(id), StandardCharsets.UTF_8).replace("+", "%20");
    }

    /** The aggregate root of an entity: itself when it is a {@link DibsScope} entity, else what its {@link DibsRoot} field points at; null when it has neither. */
    public static Object rootOf(Object entity) {
        Class<?> type = unproxy(entity.getClass());
        if (type.isAnnotationPresent(DibsScope.class)) return entity;
        Field f = fieldWith(type, DibsRoot.class);
        return f == null ? null : read(f, entity);
    }

    static Field fieldWith(Class<?> type, Class<? extends java.lang.annotation.Annotation> annotation) {
        for (Class<?> c = type; c != null && c != Object.class; c = c.getSuperclass()) {
            for (Field f : c.getDeclaredFields()) if (f.isAnnotationPresent(annotation)) return f;
        }
        return null;
    }

    static Field fieldNamed(Class<?> type, String name) {
        for (Class<?> c = type; c != null && c != Object.class; c = c.getSuperclass()) {
            for (Field f : c.getDeclaredFields()) if (f.getName().equals(name)) return f;
        }
        return null;
    }

    private static Object idOf(Object root, Class<?> type) {
        Field f = fieldWith(type, Id.class);
        if (f == null) f = fieldWith(type, EmbeddedId.class);
        if (f == null) throw new IllegalArgumentException(type.getName() + " has no @Id field");
        return read(f, root);
    }

    private static Object read(Field f, Object target) {
        try {
            f.setAccessible(true);
            return f.get(target);
        } catch (ReflectiveOperationException e) {
            throw new IllegalStateException("cannot read " + f + ": " + e, e);
        }
    }

    /** A Hibernate proxy is a generated subclass; the annotations are on the entity class. */
    static Class<?> unproxy(Class<?> c) {
        return org.hibernate.proxy.HibernateProxy.class.isAssignableFrom(c) ? c.getSuperclass() : c;
    }
}
