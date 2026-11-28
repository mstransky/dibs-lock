package demo;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertThrows;

import dev.dibs.DibsException;
import dev.dibs.DibsTestServer;
import dev.dibs.Lease;
import org.junit.jupiter.api.AfterAll;
import org.junit.jupiter.api.Test;
import org.springframework.beans.factory.annotation.Autowired;
import org.springframework.boot.test.context.SpringBootTest;
import org.springframework.test.context.DynamicPropertyRegistry;
import org.springframework.test.context.DynamicPropertySource;

@SpringBootTest
class NotesApiTest {
    static final DibsTestServer dibsd = DibsTestServer.start();

    @DynamicPropertySource
    static void dibs(DynamicPropertyRegistry r) { r.add("dibs.endpoint", dibsd::endpoint); }

    @AfterAll
    static void stop() { dibsd.close(); }

    @Autowired Notes notes;

    @Test
    void a_free_note_is_edited_and_the_version_check_still_applies() {
        Note n = notes.create("one");
        Note saved = notes.edit(n.getId(), n.getVersion(), "two");
        assertEquals("two", saved.getText());
        assertThrows(javax.persistence.OptimisticLockException.class, () -> notes.edit(n.getId(), n.getVersion(), "stale"));
    }

    @Test
    void a_note_held_by_someone_else_is_busy() {
        Note n = notes.create("held");
        try (Lease l = dibsd.connect("bob", "human").hold("note/" + n.getId())) {
            assertThrows(DibsException.Busy.class, () -> notes.edit(n.getId(), n.getVersion(), "no"));
        }
        notes.edit(n.getId(), n.getVersion(), "now");
    }

    @Test
    void a_comment_raises_the_note_version() {
        Note n = notes.create("root");
        notes.comment(n.getId(), "hi");
        assertEquals(n.getVersion() + 1, notes.get(n.getId()).getVersion());
    }
}
