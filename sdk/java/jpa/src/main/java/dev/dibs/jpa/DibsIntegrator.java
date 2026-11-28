package dev.dibs.jpa;

import org.hibernate.boot.Metadata;
import org.hibernate.engine.spi.SessionFactoryImplementor;
import org.hibernate.event.service.spi.EventListenerRegistry;
import org.hibernate.event.spi.EventType;
import org.hibernate.integrator.spi.Integrator;
import org.hibernate.service.spi.SessionFactoryServiceRegistry;

/** Found by Hibernate through {@code META-INF/services}; having dibs-jpa on the classpath is the whole setup. */
public final class DibsIntegrator implements Integrator {
    @Override
    public void integrate(Metadata metadata, SessionFactoryImplementor sessionFactory,
                          SessionFactoryServiceRegistry registry) {
        registry.getService(EventListenerRegistry.class)
                .appendListeners(EventType.FLUSH_ENTITY, new DibsRootVersionListener());
        registry.getService(EventListenerRegistry.class)
                .appendListeners(EventType.PERSIST, new DibsRootPersistListener());
    }

    @Override
    public void disintegrate(SessionFactoryImplementor sessionFactory, SessionFactoryServiceRegistry registry) {
    }
}
