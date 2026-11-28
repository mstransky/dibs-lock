package dev.dibs.testcontainers;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNotNull;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertThrows;

import dev.dibs.Dibs;
import dev.dibs.DibsException;
import dev.dibs.HoldOptions;
import dev.dibs.Lease;
import org.junit.jupiter.api.Assumptions;
import org.junit.jupiter.api.BeforeAll;
import org.junit.jupiter.api.Test;
import org.testcontainers.DockerClientFactory;

/** Needs Docker and the image (docker build -t dibs .); skipped without Docker. */
class DibsContainerTest {
    @BeforeAll
    static void docker() {
        Assumptions.assumeTrue(DockerClientFactory.instance().isDockerAvailable(), "Docker is not available");
    }

    @Test
    void a_held_record_is_busy_for_another_actor_and_free_after_release() {
        try (DibsContainer dibsd = new DibsContainer()) {
            dibsd.start();
            Dibs alice = dibsd.connect("alice", "human");
            Dibs bob = dibsd.connect("bob", "human");
            try (Lease lease = alice.hold("note/1")) {
                assertNotNull(bob.status("note/1"));
                assertThrows(DibsException.Busy.class, () -> bob.hold("note/1", HoldOptions.defaults().queue(false)));
            }
            assertNull(bob.status("note/1"));
        }
    }

    @Test
    void the_manual_clock_moves_only_when_asked() {
        try (DibsContainer dibsd = new DibsContainer().withManualClock()) {
            dibsd.start();
            assertEquals(1000, dibsd.advanceClock(1000));
            assertEquals(3500, dibsd.advanceClock(2500));
            assertThrows(IllegalArgumentException.class, () -> dibsd.advanceClock(-1));
        }
    }
}
