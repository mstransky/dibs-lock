package dev.dibs.spring;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNotNull;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import dev.dibs.Dibs;
import dev.dibs.DibsException;
import dev.dibs.DibsTestServer;
import java.util.concurrent.atomic.AtomicReference;
import org.junit.jupiter.api.AfterAll;
import org.junit.jupiter.api.BeforeAll;
import org.junit.jupiter.api.Test;
import org.springframework.aop.framework.autoproxy.DefaultAdvisorAutoProxyCreator;
import org.springframework.context.annotation.AnnotationConfigApplicationContext;

/** {@code @Held} on a Spring bean, against a real dibsd. */
class HeldTest {
    static DibsTestServer server;
    static Dibs service;
    static AnnotationConfigApplicationContext ctx;
    static Notes notes;
    static final AtomicReference<Object> seen = new AtomicReference<>();

    public static class Note { public long id = 9; public long getId() { return id; } }

    public static class Notes {
        @Held("note/{id}")
        public void rename(long id, String title) { seen.set(server.connect("watcher", "human").status("note/" + id)); }

        @Held("note/{note.id}")
        public String viaProperty(Note note) { return String.valueOf(dev.dibs.spring.HeldLease.current().key()); }

        @Held(value = "note/{0}", queue = false)
        public void quick(long id) {}
    }

    @BeforeAll
    static void start() {
        server = DibsTestServer.start();
        service = server.connect("notes-api", "code");
        ctx = new AnnotationConfigApplicationContext();
        ctx.registerBean(DefaultAdvisorAutoProxyCreator.class);
        ctx.registerBean(HeldAdvisor.class, () -> new HeldAdvisor(service));
        ctx.registerBean(Notes.class);
        ctx.refresh();
        notes = ctx.getBean(Notes.class);
    }

    @AfterAll
    static void stop() {
        ctx.close();
        service.close();
        server.close();
    }

    @Test
    void the_record_is_held_while_the_method_runs_and_free_after() {
        notes.rename(7, "x");
        assertNotNull(seen.get(), "held during the call");
        assertNull(server.connect("w2", "human").status("note/7"), "released after it");
    }

    @Test
    void a_property_of_a_parameter_fills_the_key() {
        assertEquals("note/9", notes.viaProperty(new Note()));
    }

    @Test
    void without_a_queue_a_held_record_throws_busy() {
        try (dev.dibs.Lease l = server.connect("bob", "human").hold("note/5")) {
            assertTrue(l.token() > 0);
            assertThrows(DibsException.Busy.class, () -> notes.quick(5));
        }
        notes.quick(5);
    }
}
