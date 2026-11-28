package dev.dibs.junit;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNotNull;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertThrows;

import dev.dibs.Dibs;
import dev.dibs.DibsException;
import dev.dibs.DibsTestServer;
import dev.dibs.HoldOptions;
import dev.dibs.Lease;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.extension.ExtendWith;
import org.junit.jupiter.api.extension.RegisterExtension;

class DibsExtensionTest {

    @ExtendWith(DibsExtension.class)
    static class Plain {
        @Test
        void a_second_actor_is_refused_while_the_first_holds(Dibs test, DibsTestServer server) {
            try (Lease l = test.hold("junit/1")) {
                Dibs bob = server.connect("bob", "human");
                assertThrows(DibsException.Busy.class, () -> bob.hold("junit/1", HoldOptions.defaults().queue(false)));
            }
        }
    }

    @Test
    void the_extension_hands_tests_a_client_and_the_server() {
        // Run through the same class the way a user would: the nested class above is the example.
        org.junit.platform.launcher.Launcher launcher =
                org.junit.platform.launcher.core.LauncherFactory.create();
        org.junit.platform.launcher.listeners.SummaryGeneratingListener l =
                new org.junit.platform.launcher.listeners.SummaryGeneratingListener();
        launcher.execute(org.junit.platform.launcher.core.LauncherDiscoveryRequestBuilder.request()
                .selectors(org.junit.platform.engine.discovery.DiscoverySelectors.selectClass(Plain.class)).build(), l);
        assertEquals(1, l.getSummary().getTestsSucceededCount(), l.getSummary().getFailures().stream().map(f -> String.valueOf(f.getException())).collect(java.util.stream.Collectors.joining("; ")));
    }

    @RegisterExtension
    static DibsExtension manual = new DibsExtension("--manual-clock");

    @Test
    void advancing_the_clock_ends_a_lease_without_waiting(Dibs test) {
        Lease l = test.hold("junit/clock");
        assertNotNull(manual.server().connect("watcher", "human").status("junit/clock"));
        manual.server().advanceClock(600_000);
        assertNull(manual.server().connect("watcher", "human").status("junit/clock"));
        try { l.close(); } catch (DibsException ignored) { /* already expired */ }
    }
}
