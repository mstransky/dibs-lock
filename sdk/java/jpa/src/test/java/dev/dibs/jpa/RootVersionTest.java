package dev.dibs.jpa;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertThrows;

import java.util.ArrayList;
import java.util.List;
import javax.persistence.Entity;
import javax.persistence.FetchType;
import javax.persistence.GeneratedValue;
import javax.persistence.Id;
import javax.persistence.ManyToOne;
import javax.persistence.OneToMany;
import javax.persistence.Version;
import org.hibernate.Session;
import org.hibernate.StaleObjectStateException;
import org.hibernate.SessionFactory;
import org.hibernate.cfg.Configuration;
import org.junit.jupiter.api.AfterAll;
import org.junit.jupiter.api.BeforeAll;
import org.junit.jupiter.api.Test;

class RootVersionTest {
    @Entity(name = "Purchase")
    @DibsScope("order")
    static class Purchase {
        @Id @GeneratedValue Long id;
        @Version long version;
        String note;
        @OneToMany(mappedBy = "purchase", fetch = FetchType.EAGER, cascade = javax.persistence.CascadeType.ALL, orphanRemoval = true)
        List<Line> lines = new ArrayList<>();
    }

    @Entity(name = "Line")
    static class Line {
        @Id @GeneratedValue Long id;
        @ManyToOne @DibsRoot Purchase purchase;
        int qty;
        @DibsExempt String lastViewedBy;
    }

    @Entity(name = "Folder")
    @DibsScope("folder")
    static class Folder {
        @Id @GeneratedValue(strategy = javax.persistence.GenerationType.IDENTITY) Long id;
        @Version long version;
    }

    @Entity(name = "Doc")
    static class Doc {
        @Id @GeneratedValue(strategy = javax.persistence.GenerationType.IDENTITY) Long id;
        @ManyToOne @DibsRoot Folder folder;
    }

    static SessionFactory sf;

    @BeforeAll
    static void open() {
        sf = new Configuration()
                .setProperty("hibernate.connection.url", "jdbc:h2:mem:dibs;DB_CLOSE_DELAY=-1")
                .setProperty("hibernate.connection.driver_class", "org.h2.Driver")
                .setProperty("hibernate.dialect", "org.hibernate.dialect.H2Dialect")
                .setProperty("hibernate.hbm2ddl.auto", "create-drop")
                .addAnnotatedClass(Purchase.class).addAnnotatedClass(Line.class)
                .addAnnotatedClass(Folder.class).addAnnotatedClass(Doc.class)
                .buildSessionFactory();
    }

    @AfterAll
    static void close() { sf.close(); }

    private static long newOrder() {
        try (Session s = sf.openSession()) {
            s.beginTransaction();
            Purchase p = new Purchase();
            Line l = new Line();
            l.purchase = p;
            l.qty = 1;
            p.lines.add(l);
            s.persist(p);
            s.getTransaction().commit();
            return p.id;
        }
    }

    private static long version(long id) {
        try (Session s = sf.openSession()) { return s.get(Purchase.class, id).version; }
    }

    @Test
    void the_key_of_a_root_and_of_its_child_is_the_roots() {
        Purchase p = new Purchase();
        p.id = 42L;
        Line l = new Line();
        l.purchase = p;
        assertEquals("order/42", DibsKeys.keyOf(p));
        assertEquals("order/42", DibsKeys.keyOf(l));
    }

    @Test
    void editing_only_a_child_row_raises_the_root_version() {
        long id = newOrder();
        long before = version(id);
        try (Session s = sf.openSession()) {
            s.beginTransaction();
            s.get(Purchase.class, id).lines.get(0).qty = 5;
            s.getTransaction().commit();
        }
        assertEquals(before + 1, version(id));
    }

    @Test
    void two_child_edits_in_one_transaction_raise_it_once() {
        long id = newOrder();
        long before = version(id);
        try (Session s = sf.openSession()) {
            s.beginTransaction();
            Purchase p = s.get(Purchase.class, id);
            p.lines.get(0).qty = 7;
            Line extra = new Line();
            extra.purchase = p;
            extra.qty = 2;
            p.lines.add(extra);
            s.getTransaction().commit();
        }
        assertEquals(before + 1, version(id));
    }

    @Test
    void adding_only_a_new_child_raises_the_root_version() {
        long id = newOrder();
        long before = version(id);
        try (Session s = sf.openSession()) {
            s.beginTransaction();
            Line extra = new Line();
            extra.purchase = s.get(Purchase.class, id);
            extra.qty = 2;
            s.persist(extra);
            s.getTransaction().commit();
        }
        assertEquals(before + 1, version(id));
    }

    @Test
    void adding_a_child_with_identity_ids_raises_the_root_version() {
        long id;
        try (Session s = sf.openSession()) {
            s.beginTransaction();
            Folder f = new Folder();
            s.persist(f);
            s.getTransaction().commit();
            id = f.id;
        }
        try (Session s = sf.openSession()) {
            s.beginTransaction();
            Doc d = new Doc();
            d.folder = s.get(Folder.class, id);
            s.persist(d);
            s.getTransaction().commit();
        }
        try (Session s = sf.openSession()) { assertEquals(1, s.get(Folder.class, id).version); }
    }

    @Test
    void removing_a_child_raises_the_root_version() {
        long id = newOrder();
        long before = version(id);
        try (Session s = sf.openSession()) {
            s.beginTransaction();
            s.get(Purchase.class, id).lines.clear();
            s.getTransaction().commit();
        }
        assertEquals(before + 1, version(id));
    }

    @Test
    void a_stale_writer_that_changed_only_a_child_is_refused() {
        long id = newOrder();
        try (Session stale = sf.openSession()) {
            stale.beginTransaction();
            Purchase seen = stale.get(Purchase.class, id);       // loaded before the other writer saved
            try (Session other = sf.openSession()) {
                other.beginTransaction();
                other.get(Purchase.class, id).lines.get(0).qty = 9;
                other.getTransaction().commit();
            }
            seen.lines.get(0).qty = 3;
            assertThrows(StaleObjectStateException.class, () -> stale.getTransaction().commit());
        }
        try (Session s = sf.openSession()) {
            assertEquals(9, s.get(Purchase.class, id).lines.get(0).qty, "the other writer's value survives");
        }
    }

    @Test
    void an_exempt_field_alone_does_not_count_as_an_edit() {
        long id = newOrder();
        long before = version(id);
        try (Session s = sf.openSession()) {
            s.beginTransaction();
            s.get(Purchase.class, id).lines.get(0).lastViewedBy = "bob";
            s.getTransaction().commit();
        }
        assertEquals(before, version(id));
    }

    @Test
    void editing_the_root_itself_still_raises_it_once() {
        long id = newOrder();
        long before = version(id);
        try (Session s = sf.openSession()) {
            s.beginTransaction();
            Purchase p = s.get(Purchase.class, id);
            p.note = "rush";
            p.lines.get(0).qty = 4;
            s.getTransaction().commit();
        }
        assertEquals(before + 1, version(id));
    }
}
