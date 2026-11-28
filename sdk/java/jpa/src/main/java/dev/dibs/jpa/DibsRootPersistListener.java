package dev.dibs.jpa;

import java.util.Map;
import org.hibernate.engine.spi.EntityEntry;
import org.hibernate.event.spi.EventSource;
import org.hibernate.event.spi.PersistEvent;
import org.hibernate.event.spi.PersistEventListener;

/**
 * A new child with an {@code IDENTITY} id is inserted the moment it is persisted, before any flush, so the flush
 * listener never sees it as new. This raises the root's version at that point instead; the flush listener skips a root
 * that is already locked, so a transaction still raises it once.
 */
final class DibsRootPersistListener implements PersistEventListener {
    private static final long serialVersionUID = 1L;

    @Override
    public void onPersist(PersistEvent event) {
        EventSource session = event.getSession();
        Object entity = event.getObject();
        Class<?> type = DibsKeys.unproxy(entity.getClass());
        if (type.isAnnotationPresent(DibsScope.class) || type.isAnnotationPresent(DibsExempt.class)) return;
        if (DibsKeys.fieldWith(type, DibsRoot.class) == null) return;
        Object root = DibsKeys.rootOf(entity);
        if (root == null || !session.contains(root)) return;              // the flush listener reports a missing root
        EntityEntry rootEntry = session.getPersistenceContext().getEntry(root);
        if (rootEntry == null || !rootEntry.isExistsInDatabase()) return;  // a root being created starts at its first version
        DibsRootVersionListener.raiseRoot(session, entity, type);
    }

    @Override
    public void onPersist(PersistEvent event, Map createdAlready) {
        onPersist(event);
    }
}
