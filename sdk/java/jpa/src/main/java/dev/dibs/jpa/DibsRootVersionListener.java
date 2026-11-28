package dev.dibs.jpa;

import java.lang.reflect.Field;
import org.hibernate.LockMode;
import org.hibernate.engine.spi.EntityEntry;
import org.hibernate.engine.spi.Status;
import org.hibernate.event.spi.EventSource;
import org.hibernate.event.spi.FlushEntityEvent;
import org.hibernate.event.spi.FlushEntityEventListener;
import org.hibernate.persister.entity.EntityPersister;

/**
 * Makes "only a child row changed" still fail a stale write. When a child with a {@link DibsRoot} field is added, changed
 * or removed during a flush, the root is locked {@code OPTIMISTIC_FORCE_INCREMENT}: its {@code @Version} goes up by one
 * (once per transaction) and a writer that loaded an older root fails with an optimistic-lock exception. This is the
 * version check ADR 0003 asks for; Dibs itself never rejects a write. A root that is itself edited already raises its own
 * version, and is left alone.
 */
final class DibsRootVersionListener implements FlushEntityEventListener {
    private static final long serialVersionUID = 1L;

    @Override
    public void onFlushEntity(FlushEntityEvent event) {
        Object entity = event.getEntity();
        Class<?> type = DibsKeys.unproxy(entity.getClass());
        if (type.isAnnotationPresent(DibsScope.class) || type.isAnnotationPresent(DibsExempt.class)) return;
        Field rootField = DibsKeys.fieldWith(type, DibsRoot.class);
        if (rootField == null || !changed(event, rootField)) return;
        raiseRoot(event.getSession(), entity, type);
    }

    /** Locks the root of {@code entity} so its version goes up once in this transaction. */
    static void raiseRoot(EventSource session, Object entity, Class<?> type) {
        Object root = DibsKeys.rootOf(entity);
        if (root == null) return;
        if (!session.contains(root)) {
            throw new IllegalStateException(type.getSimpleName() + " has a root that is not loaded in this session; "
                    + "load the root so its version can be checked.");
        }
        if (rootIsDirty(session, root)) return;                            // Hibernate raises it for its own edit
        // lock() queues one increment per call, so skip a root this transaction has already asked for.
        if (session.getCurrentLockMode(root).greaterThan(LockMode.READ)) return;
        session.lock(root, LockMode.OPTIMISTIC_FORCE_INCREMENT);
    }

    private static boolean rootIsDirty(EventSource session, Object root) {
        EntityEntry e = session.getPersistenceContext().getEntry(root);
        if (e == null || e.getLoadedState() == null) return false;
        EntityPersister p = e.getPersister();
        int[] dirty = p.findDirty(p.getPropertyValues(root), e.getLoadedState(), root, session);
        return dirty != null && dirty.length > 0;
    }

    private static boolean changed(FlushEntityEvent event, Field rootField) {
        EntityEntry entry = event.getEntityEntry();
        if (entry.getStatus() == Status.DELETED) return true;
        if (entry.getLoadedState() == null) return true;                  // new row
        if (!entry.isExistsInDatabase()) return true;                     // persisted in this session, insert still queued
        if (event.getDirtyProperties() == null || event.getDirtyProperties().length == 0) return false;
        EntityPersister persister = entry.getPersister();
        String[] names = persister.getPropertyNames();
        Class<?> type = DibsKeys.unproxy(event.getEntity().getClass());
        for (int i : event.getDirtyProperties()) {
            Field f = DibsKeys.fieldNamed(type, names[i]);
            if (f == null || !f.isAnnotationPresent(DibsExempt.class)) return true;
        }
        return false;
    }
}
