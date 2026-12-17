package dev.dibs;

import java.io.File;
import java.time.Duration;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.function.Supplier;

/**
 * Runs against a real dibsd, no test framework needed:
 * <pre>
 *   javac -d out src/main/java/dev/dibs/*.java src/test/java/dev/dibs/DibsTest.java
 *   java -cp out dev.dibs.DibsTest
 * </pre>
 * Needs target/debug/dibsd (cargo build -p dibsd) or $DIBSD.
 */
public final class DibsTest {
    static int failed;
    static String ep;

    static void check(boolean ok, String what) {
        if (!ok) throw new AssertionError(what);
    }

    static Dibs as(String id, String kind) { return Dibs.connect(new String[] {ep}, new Actor(id, kind), Duration.ofSeconds(30), Duration.ofSeconds(2)); }

    @SuppressWarnings("unchecked")
    static String ownerId(Dibs d, String key) {
        Map<String, Object> rec = d.status(key);
        return rec == null ? null : (String) ((Map<String, Object>) ((Map<String, Object>) rec.get("owner")).get("actor")).get("id");
    }

    static void waitFor(java.util.function.BooleanSupplier cond) {
        long end = System.nanoTime() + 5_000_000_000L;
        while (!cond.getAsBoolean()) {
            if (System.nanoTime() > end) throw new AssertionError("timed out waiting");
            try { Thread.sleep(20); } catch (InterruptedException e) { throw new RuntimeException(e); }
        }
    }

    static void test(String name, Runnable r) {
        try {
            r.run();
            System.out.println("ok    " + name);
        } catch (Throwable t) {
            failed++;
            System.out.println("FAIL  " + name + ": " + t);
            t.printStackTrace(System.out);
        }
    }

    static java.nio.file.Path tempDir() {
        try { return java.nio.file.Files.createTempDirectory("dibs-java-"); } catch (java.io.IOException e) { throw new RuntimeException(e); }
    }

    static String write(java.nio.file.Path dir, String name, String text) {
        try { return java.nio.file.Files.writeString(dir.resolve(name), text).toString(); } catch (java.io.IOException e) { throw new RuntimeException(e); }
    }

    static Process serve(String exe, String listen, String... more) {
        List<String> cmd = new ArrayList<>(List.of(exe, "--dev", "--listen", listen));
        cmd.addAll(List.of(more));
        try { return new ProcessBuilder(cmd).redirectErrorStream(true).redirectOutput(ProcessBuilder.Redirect.DISCARD).start(); }
        catch (java.io.IOException e) { throw new RuntimeException(e); }
    }

    /** Connect while the server is still starting; a refusal from the server itself is not retried. */
    static Dibs connectRetry(String endpoint, Security security) {
        DibsException last = null;
        for (int i = 0; i < 50; i++) {
            try { return Dibs.connect(new String[] {endpoint}, new Actor("alice", "code"), Duration.ofSeconds(30), Duration.ofMillis(500), security); }
            catch (DibsException.Unavailable e) { last = e; sleep(100); }
        }
        throw last;
    }

    static final List<String> shown = new java.util.concurrent.CopyOnWriteArrayList<>();
    static void show(String key, Object rec) { shown.add(key); }
    static void reloadFromDatabase() { }
    static final class Note { final long version = 7; }
    static Note load(long id) { return new Note(); }
    static boolean saveIfVersion(long version) { return true; }

    static void sleep(long ms) {
        try { Thread.sleep(ms); } catch (InterruptedException e) { throw new RuntimeException(e); }
    }

    public static void main(String[] args) throws Exception {
        int port = 30000 + (int) (Math.random() * 10000);
        ep = "127.0.0.1:" + port;
        String exe = System.getenv("DIBSD") != null ? System.getenv("DIBSD")
                : new File("../../target/debug/dibsd" + (System.getProperty("os.name").startsWith("Windows") ? ".exe" : "")).getAbsolutePath();
        Process p = new ProcessBuilder(exe, "--dev", "--listen", ep).redirectErrorStream(true).redirectOutput(ProcessBuilder.Redirect.DISCARD).start();
        try {
            for (int i = 0; i < 50; i++) {
                try { as("probe", "human").close(); break; } catch (DibsException e) { sleep(100); }
            }

            test("the guide's guard-a-write snippet (docs/sdks.md)", () -> {
                Dibs dibs = as("alice", "human");
                long id = 42;
                Object order = "order";
                long expectedVersion = 1;
                class Repo { long save(Object o, long v) { return v + 1; } }
                Repo repo = new Repo();

                // docs:guard-java
                try (Lease lease = dibs.hold("order/" + id)) {
                    long version = repo.save(order, expectedVersion);
                    lease.report(version);
                }
                // docs:end

                check(dibs.status("order/42") == null, "released after the block");
            });

            test("the README's urgency, queue, policy, poll, observe and status snippets", () -> {
                Dibs dibs = as("alice", "human");
                Dibs bob = as("bob", "human");
                long id = 1;
                Map<String, String> last = null;

                // docs:urgency-java
                Lease lease = dibs.hold("note/1", HoldOptions.defaults().urgency("high"));   // goes ahead of normal waiters (a normal waiter also ages to high)
                // docs:end
                check(dibs.status("note/1") != null, "alice holds note/1");
                lease.close();

                Lease first = bob.hold("note/1");
                Thread waiter = new Thread(() -> { try (Lease l = dibs.hold("note/1")) { sleep(50); } });
                waiter.start();
                for (int i = 0; i < 100 && dibs.queue("note/1").isEmpty(); i++) sleep(20);
                long token = ((Number) dibs.queue("note/1").get(0).get("token")).longValue();

                // docs:queue-java
                List<Map<String, Object>> line = dibs.queue("note/1");         // token, actor, urgency, effective, why (urgent|aged|cut_in|fifo), in promotion order
                dibs.reprioritize("note/1", token, "high");                    // anyone may; only queued claims
                dibs.statusMany(List.of("note/1", "note/2"));                  // records of the keys that are held
                // docs:end
                check(line.size() == 1 && "high".equals(dibs.queue("note/1").get(0).get("urgency")), "the waiter is high now");

                // docs:policy-java
                dibs.setPolicy("title/", 5_000L, 60_000L);   // cut-in cap, aging time; null leaves a field at the server value
                dibs.removePolicy("title/");
                // docs:end

                // docs:poll-java
                Dibs.Poll r = dibs.poll(List.of("note/1", "note/2"), last);   // last is null the first time
                last = r.state;
                r.changed.forEach((key, rec) -> show(key, rec));              // rec is null when it went idle
                // docs:end
                check(shown.contains("note/1") && !shown.contains("note/2"), "only the held record changed");

                // docs:observe-java
                try (Observation ob = dibs.observe("note/" + id,
                        ObserveOptions.defaults().fields("title").onGap(() -> reloadFromDatabase()),
                        e -> System.out.println(e.get("event") + " " + e.get("change")))) {
                    // changed, granted, ended, queue_changed, viewer_joined, viewer_left arrive as parsed JSON maps
                }
                // docs:end

                first.close();
                try { waiter.join(5000); } catch (InterruptedException e) { throw new RuntimeException(e); }
                // docs:status-java
                Map<String, Object> rec = dibs.status("order/42");   // owner, queue, viewers, or null when nobody holds it
                // docs:end
                check(rec == null, "nobody holds order/42");
            });

            test("the README's delegate and retry snippet", () -> {
                // alice holds the key, bob waits, and carol (the `dibs` below) retries a hold behind him
                Dibs alice = as("alice", "human");
                Dibs bob = as("bob", "human");
                Dibs dibs = as("carol", "human");
                String key = "note/2";
                long id = 42;
                Lease lease = alice.hold(key);
                Lease[] bobs = new Lease[1];
                Thread bt = new Thread(() -> bobs[0] = bob.hold(key));
                bt.start();
                for (int i = 0; i < 100 && dibs.queue(key).isEmpty(); i++) sleep(20);
                long token = ((Number) dibs.queue(key).get(0).get("token")).longValue();
                Thread finish = new Thread(() -> {
                    try { bt.join(5000); } catch (InterruptedException e) { throw new RuntimeException(e); }
                    sleep(100); bobs[0].close(); sleep(100); lease.close();
                });
                finish.start();

                // docs:delegate-java
                lease.delegate(token);           // hand the key to that waiter (token from queue()); it comes back to you when it releases

                Dibs.retryConflicts(() -> {      // full-jitter backoff, 5 tries by default
                    try (Lease l = dibs.hold(key)) {
                        Note note = load(id);                          // read afresh on every try
                        if (!saveIfVersion(note.version)) throw new DibsException.Conflict("stale");   // your version check failed
                        return note;
                    }
                });
                // docs:end
                try { finish.join(5000); } catch (InterruptedException e) { throw new RuntimeException(e); }
            });

            test("hold shows the owner and release frees it", () -> {
                Dibs a = as("alice", "human");
                try (Lease l = a.hold("t/1")) {
                    check(l.token() > 0, "token");
                    check("alice".equals(ownerId(a, "t/1")), "owner");
                    l.report(3, "title");
                }
                check(a.status("t/1") == null, "free after close");
            });

            test("poll returns only what changed since the last look", () -> {
                Dibs a = as("alice", "human"), b = as("bob", "human");
                List<String> keys = List.of("poll/1", "poll/2");
                Dibs.Poll r = a.poll(keys, null);
                check(r.changed.isEmpty() && r.state.isEmpty(), "empty at first");
                Lease lease = a.hold("poll/1");
                r = a.poll(keys, r.state);
                check(r.changed.keySet().equals(java.util.Set.of("poll/1")), "owner shows: " + r.changed);
                check(a.poll(keys, r.state).changed.isEmpty(), "nothing moved: a renewal is not a change");
                Lease[] got = new Lease[1];
                Thread t = new Thread(() -> got[0] = b.hold("poll/1", HoldOptions.defaults().waitTimeout(Duration.ofSeconds(10))));
                t.start();
                for (int i = 0; i < 250 && !a.poll(keys, r.state).changed.containsKey("poll/1"); i++) sleep(20);
                Dibs.Poll r2 = a.poll(keys, r.state);
                check(r2.changed.containsKey("poll/1"), "the waiter shows");
                lease.close();
                try { t.join(5000); } catch (InterruptedException e) { throw new RuntimeException(e); }
                Dibs.Poll r3 = a.poll(keys, r2.state);
                check(r3.changed.containsKey("poll/1") && !r3.state.get("poll/1").equals(r2.state.get("poll/1")), "bob owns it now");
                got[0].close();
                Dibs.Poll r4 = a.poll(keys, r3.state);
                check(r4.changed.size() == 1 && r4.changed.get("poll/1") == null && r4.state.isEmpty(), "idle again");
            });

            test("guard returns the body's value and releases", () -> {
                Dibs a = as("alice", "human");
                String who = a.guard("t/g", (Supplier<String>) () -> ownerId(a, "t/g"));
                check("alice".equals(who), "held inside guard");
                check(a.status("t/g") == null, "released after guard");
                try { a.guard("t/g", () -> { throw new IllegalStateException("boom"); }); } catch (IllegalStateException expected) { /* released in finally */ }
                check(a.status("t/g") == null, "released after a throw");
            });

            test("busy without a queue names the owner", () -> {
                Dibs a = as("alice", "human"), b = as("bob", "autonomous");
                try (Lease l = a.hold("t/2")) {
                    try {
                        b.hold("t/2", HoldOptions.defaults().queue(false));
                        check(false, "should be busy");
                    } catch (DibsException.Busy e) {
                        check("alice".equals(e.owner.id), "owner is alice");
                    }
                }
            });

            test("the queue is FIFO", () -> {
                Dibs a = as("a", "human"), b = as("b", "human"), c = as("c", "human");
                List<String> order = new CopyOnWriteArrayList<>();
                Lease la = a.hold("t/3");
                Thread tb = new Thread(() -> b.guard("t/3", () -> { order.add("b"); sleep(200); }));
                tb.start();
                sleep(300);
                Thread tc = new Thread(() -> c.guard("t/3", () -> { order.add("c"); sleep(200); }));
                tc.start();
                sleep(300);
                check(order.isEmpty(), "nobody gets in while a holds");
                la.close();
                try { tb.join(10000); tc.join(10000); } catch (InterruptedException e) { throw new RuntimeException(e); }
                check(order.equals(List.of("b", "c")), "order was " + order);
            });

            test("wait timeout leaves no ghost in the queue", () -> {
                Dibs a = as("a", "human"), b = as("b", "human");
                Lease la = a.hold("t/4");
                long t0 = System.nanoTime();
                try {
                    b.hold("t/4", HoldOptions.defaults().waitTimeout(Duration.ofMillis(500)));
                    check(false, "should time out");
                } catch (DibsException.WaitTimeout expected) { /* ok */ }
                check((System.nanoTime() - t0) / 1_000_000 < 3000, "timed out promptly");
                la.close();
                b.hold("t/4").close();
            });

            test("a cancelled wait leaves the queue at once and never gets the key", () -> {
                Dibs a = as("a", "human"), b = as("b", "human");
                Lease la = a.hold("t/6");
                java.util.concurrent.atomic.AtomicBoolean stop = new java.util.concurrent.atomic.AtomicBoolean();
                List<Throwable> errors = new CopyOnWriteArrayList<>();
                Thread t = new Thread(() -> {
                    try { b.hold("t/6", HoldOptions.defaults().cancelIf(stop::get)); } catch (Throwable e) { errors.add(e); }
                });
                t.start();
                sleep(400);
                check(((List<?>) a.status("t/6").get("queue")).size() == 1, "b is waiting in line");
                long t0 = System.nanoTime();
                stop.set(true);
                try { t.join(5000); } catch (InterruptedException e) { throw new RuntimeException(e); }
                check(errors.size() == 1 && errors.get(0) instanceof DibsException.Cancelled, "cancelled: " + errors);
                check((System.nanoTime() - t0) / 1_000_000 < 1000, "noticed within a second");
                Object q = a.status("t/6").get("queue");
                check(q == null || ((List<?>) q).isEmpty(), "no ghost left in the line");
                la.close();
                check(a.status("t/6") == null, "free, not granted to the one who left");
                try { b.hold("t/6", HoldOptions.defaults().cancelIf(stop::get)); check(false, "should refuse"); }
                catch (DibsException.Cancelled expected) { /* already cancelled: does not even queue */ }
            });

            test("observe filters by field, shows presence and leaves on close", () -> {
                Dibs a = as("a", "human"), v = as("viewer", "assisted");
                List<String> seen = new CopyOnWriteArrayList<>();
                Observation ob = v.observe("t/7", ObserveOptions.defaults().fields("title"), e -> seen.add((String) e.get("event")));
                check(((List<?>) a.status("t/7").get("viewers")).size() == 1, "the viewer shows in status");
                try (Lease l = a.hold("t/7")) { l.report(2, "body"); }      // a change to another field
                try (Lease l = a.hold("t/7")) { l.report(3, "title"); }     // a change the viewer cares about
                sleep(300);
                check(seen.stream().filter("changed"::equals).count() == 1, "only the title change: " + seen);
                check(seen.contains("viewer_joined"), "presence events arrive: " + seen);
                ob.close();
                check(a.status("t/7") == null, "the viewer left");
            });

            test("observe resumes after a dropped connection and replays what it missed", () -> {
                Dibs a = as("a", "human"), v = as("viewer", "assisted");
                List<String> versions = new CopyOnWriteArrayList<>();
                Observation ob = v.observe("t/8", ObserveOptions.defaults().window(Duration.ofMillis(1500)),
                        e -> { if ("changed".equals(e.get("event"))) versions.add(String.valueOf(((Map<?, ?>) e.get("change")).get("version"))); });
                try (Lease l = a.hold("t/8")) { l.report(1, "x"); }
                sleep(200);
                ob.dropConnectionForTest();                                  // the viewer's connection drops
                try (Lease l = a.hold("t/8")) { l.report(2, "x"); }          // missed while away
                sleep(2500);
                try (Lease l = a.hold("t/8")) { l.report(3, "x"); }
                sleep(300);
                check(versions.equals(List.of("1", "2", "3")), "nothing lost, nothing twice: " + versions);
                check(((List<?>) a.status("t/8").get("viewers")).size() == 1, "the viewer re-took its claim");
                ob.close();
            });

            test("high urgency, declared or set later by anyone, goes ahead of waiters in line", () -> {
                Dibs a = as("a", "human"), b = as("b", "human"), j = as("job", "code"), pr = as("promoter", "human");
                Lease la = a.hold("t/9");
                List<String> order = new CopyOnWriteArrayList<>();
                List<Thread> threads = new java.util.ArrayList<>();
                Object[][] waiters = { {b, "b", "normal"}, {j, "job", "high"}, {pr, "p", "normal"} };
                for (int i = 0; i < waiters.length; i++) {
                    Dibs d = (Dibs) waiters[i][0];
                    String name = (String) waiters[i][1], urgency = (String) waiters[i][2];
                    Thread t = new Thread(() -> { try (Lease l = d.hold("t/9", HoldOptions.defaults().urgency(urgency))) { order.add(name); } });
                    t.start();
                    threads.add(t);
                    sleep(250);
                    if (i == 1) {
                        List<Map<String, Object>> q = a.queue("t/9");
                        check(q.get(0).get("actor").equals("job") && q.get(1).get("actor").equals("b"), "declared high is ahead of b: " + q);
                        check("urgent".equals(q.get(0).get("why")), "and says why: " + q);
                    }
                }
                List<Map<String, Object>> q = a.queue("t/9");
                long token = ((Number) q.stream().filter(e -> e.get("actor").equals("promoter")).findFirst().get().get("token")).longValue();
                a.reprioritize("t/9", token, "high");                                       // someone promotes it
                check(a.queue("t/9").stream().map(e -> e.get("actor")).collect(java.util.stream.Collectors.toList())
                        .equals(List.of("job", "promoter", "b")), "promoted: " + a.queue("t/9"));
                la.close();
                for (Thread t : threads) { try { t.join(10000); } catch (InterruptedException e) { throw new RuntimeException(e); } }
                check(order.equals(List.of("job", "p", "b")), "served in promotion order: " + order);
            });

            test("statusMany returns the records of the keys that are held", () -> {
                Dibs a = as("a", "human");
                try (Lease l1 = a.hold("m/1"); Lease l2 = a.hold("m/2")) {
                    Map<String, Object> r = a.statusMany(List.of("m/1", "m/2", "m/3"));
                    check(r.containsKey("m/1") && r.containsKey("m/2") && !r.containsKey("m/3"), "only held keys: " + r.keySet());
                }
            });

            test("holdAll takes every key, sorted, and releases them together", () -> {
                Dibs a = as("a", "human"), b = as("b", "human");
                List<Lease> ls = a.holdAll(List.of("ha/3", "ha/1", "ha/2", "ha/1"));
                check(ls.size() == 3 && ls.get(0).key().equals("ha/1") && ls.get(2).key().equals("ha/3"), "sorted, duplicates once: " + ls.size());
                check("a".equals(ownerId(b, "ha/1")) && "a".equals(ownerId(b, "ha/3")), "all three held");
                for (Lease l : ls) l.close();
                check(b.status("ha/1") == null && b.status("ha/2") == null && b.status("ha/3") == null, "all released");
            });

            test("holdAll takes the set with one acquire_many", () -> {
                Dibs a = as("a", "human"), b = as("b", "human");
                List<String> sent = new CopyOnWriteArrayList<>();
                a.sentOps = sent::add;
                List<Lease> ls = a.holdAll(List.of("hm/2", "hm/1", "hm/3"));
                check(ls.get(0).key().equals("hm/1") && ls.get(2).key().equals("hm/3"), "sorted");
                check(sent.stream().filter("acquire_many"::equals).count() == 1 && !sent.contains("acquire"), "one acquire_many: " + sent);
                check("a".equals(ownerId(b, "hm/2")), "held");
                for (Lease l : ls) l.close();
                check(b.status("hm/2") == null, "released");
            });

            test("a failed ack releases every key of the set", () -> {
                Dibs a = as("a", "human"), b = as("b", "human");
                a.sentOps = op -> { if ("renew".equals(op)) throw new IllegalStateException("ack failed"); };
                boolean failed = false;
                try { a.holdAll(List.of("hk/1", "hk/2", "hk/3")); } catch (IllegalStateException e) { failed = true; }
                a.sentOps = null;
                check(failed, "the call fails");
                check(b.status("hk/1") == null && b.status("hk/2") == null && b.status("hk/3") == null, "none left held");
            });

            test("holdAll names every blocker from one acquire_many and takes nothing", () -> {
                Dibs a = as("a", "human"), b = as("b", "human"), c = as("c", "human");
                try (Lease l2 = b.hold("hn/2"); Lease l3 = c.hold("hn/3")) {
                    List<String> sent = new CopyOnWriteArrayList<>();
                    a.sentOps = sent::add;
                    try {
                        a.holdAll(List.of("hn/1", "hn/2", "hn/3"));
                        check(false, "must be busy");
                    } catch (DibsException.BusyAll e) {
                        check(e.blocked.size() == 2 && e.blocked.get(0).key.equals("hn/2") && e.blocked.get(1).owner.id.equals("c"), "both blockers: " + e.blocked.size());
                    }
                    check(sent.equals(List.of("status_many", "acquire_many")), "ops: " + sent);
                    check(b.status("hn/1") == null, "nothing taken");
                }
            });

            test("holdAll returns a key the same actor holds elsewhere and never releases it", () -> {
                Dibs a1 = as("al", "human"), a2 = as("al", "human");
                try (Lease held = a1.hold("ho/2")) {
                    List<Lease> ls = a2.holdAll(List.of("ho/1", "ho/2"));
                    check(ls.size() == 2, "both");
                    a2.guardAll(List.of("ho/1", "ho/2", "ho/3"), () -> null);
                    check("al".equals(ownerId(a1, "ho/2")), "the borrowed key is still held");
                    check(a1.status("ho/3") == null, "the new key was released");
                    for (Lease l : ls) l.close();
                }
            });

            test("holdAll falls back to one acquire per key when the server refuses acquire_many", () -> {
                int port2 = port + 1;
                String ep2 = "127.0.0.1:" + port2;
                Process p2 = serve(exe, ep2, "--disable-acquire-many");
                try {
                    Dibs a = null;
                    for (int i = 0; i < 50 && a == null; i++) {
                        try { a = Dibs.connect(new String[] {ep2}, new Actor("alice", "human"), Duration.ofSeconds(30), Duration.ofMillis(500)); }
                        catch (DibsException.Unavailable e) { sleep(100); }
                    }
                    Dibs b = Dibs.connect(new String[] {ep2}, new Actor("b", "human"), Duration.ofSeconds(30), Duration.ofSeconds(2));
                    List<String> sent = new CopyOnWriteArrayList<>();
                    a.sentOps = sent::add;
                    List<Lease> ls = a.holdAll(List.of("hp/1", "hp/2"));
                    check(sent.stream().filter("acquire_many"::equals).count() == 1 && sent.stream().filter("acquire"::equals).count() == 2, "ops: " + sent);
                    check("alice".equals(ownerId(b, "hp/2")), "held");
                    for (Lease l : ls) l.close();
                    sent.clear();
                    for (Lease l : a.holdAll(List.of("hp/3"))) l.close();
                    check(!sent.contains("acquire_many"), "remembered for a while: " + sent);
                    try (Lease l5 = b.hold("hp/5")) {
                        try { a.holdAll(List.of("hp/4", "hp/5")); check(false, "must be busy"); } catch (DibsException.BusyAll e) { /* expected */ }
                        check(b.status("hp/4") == null, "nothing taken");
                    }
                } finally { p2.destroy(); }
            });

            test("holdAll with one busy key holds nothing and names every blocker", () -> {
                Dibs a = as("a", "human"), b = as("b", "human"), c = as("c", "human");
                try (Lease l2 = b.hold("hb/2"); Lease l4 = c.hold("hb/4")) {
                    try {
                        a.holdAll(List.of("hb/1", "hb/2", "hb/3", "hb/4"));
                        check(false, "should have been busy");
                    } catch (DibsException.BusyAll e) {
                        check(e.blocked.size() == 2, "both blockers: " + e.getMessage());
                        check(e.blocked.get(0).key.equals("hb/2") && "b".equals(e.blocked.get(0).owner.id), "first: " + e.getMessage());
                        check(e.blocked.get(1).key.equals("hb/4") && "c".equals(e.blocked.get(1).owner.id), "second: " + e.getMessage());
                    }
                    check(b.status("hb/1") == null && b.status("hb/3") == null, "the keys it took were given back");
                }
            });

            test("holdAll keeps keys this connection already holds, also when it fails", () -> {
                Dibs a = as("a", "human"), b = as("b", "human");
                try (Lease mine = a.hold("hc/1"); Lease theirs = b.hold("hc/3")) {
                    try { a.holdAll(List.of("hc/1", "hc/2", "hc/3")); check(false, "should have been busy"); }
                    catch (DibsException.BusyAll e) { check(e.blocked.size() == 1 && e.blocked.get(0).key.equals("hc/3"), e.getMessage()); }
                    check("a".equals(ownerId(b, "hc/1")) && !mine.isLost(), "hc/1 is still held by the earlier lease");
                    check(b.status("hc/2") == null, "hc/2 was given back");
                    theirs.close();
                    List<Lease> ls = a.holdAll(List.of("hc/1", "hc/2", "hc/3"));
                    check(ls.get(0) == mine && ls.size() == 3, "the earlier lease comes back as it is");
                    ls.get(1).close();
                    ls.get(2).close();
                    check("a".equals(ownerId(b, "hc/1")), "closing the new ones leaves the earlier one held");
                }
            });

            test("holdAll refuses a queue, an empty list and too many keys; guardAll releases after an error", () -> {
                Dibs a = as("a", "human"), b = as("b", "human");
                try { a.holdAll(List.of()); check(false, "empty"); } catch (IllegalArgumentException expected) { }
                List<String> many = new ArrayList<>();
                for (int i = 0; i <= Dibs.HOLD_ALL_MAX_KEYS; i++) many.add("hd/many" + i);
                try { a.holdAll(many); check(false, "too many"); } catch (IllegalArgumentException expected) { }
                try { a.guardAll(List.of("hd/1", "hd/2"), () -> { throw new IllegalStateException("boom"); }); check(false, "boom"); } catch (IllegalStateException expected) { }
                check(b.status("hd/1") == null && b.status("hd/2") == null, "guardAll released both");
            });

            test("holdAll ignores the queue option and never waits", () -> {
                Dibs a = as("a", "human"), b = as("b", "human");
                try (Lease theirs = b.hold("he/1")) {
                    try { a.holdAll(List.of("he/1"), HoldOptions.defaults().queue(true)); check(false, "busy"); }
                    catch (DibsException.BusyAll e) { check(e.blocked.size() == 1, e.getMessage()); }
                    check(a.status("he/1") != null && ((List<?>) ((Map<?, ?>) a.status("he/1")).get("queue")).isEmpty(), "nothing queued");
                }
            });

            test("guardAll leaves a hold the caller already had, and a hold of the same actor from another connection", () -> {
                Dibs a = as("a", "human"), a2 = as("a", "human"), b = as("b", "human");
                try (Lease mine = a.hold("hf/1")) {
                    a.guardAll(List.of("hf/1", "hf/2"), () -> null);
                    check("a".equals(ownerId(b, "hf/1")) && !mine.isLost(), "hf/1 stays held");
                    check(b.status("hf/2") == null, "hf/2 was given back");
                }
                Lease other = a2.hold("hg/1");
                try (Lease theirs = b.hold("hg/3")) {
                    try { a.holdAll(List.of("hg/1", "hg/2", "hg/3")); check(false, "busy"); }
                    catch (DibsException.BusyAll e) { check(e.blocked.size() == 1, e.getMessage()); }
                    check("a".equals(ownerId(b, "hg/1")) && !other.isLost(), "the other connection's hold survives a failed holdAll");
                    check(b.status("hg/2") == null, "hg/2 was given back");
                }
                a.guardAll(List.of("hg/1", "hg/2"), () -> null);
                check("a".equals(ownerId(b, "hg/1")), "and a finished guardAll");
                other.close();
            });

            test("a claim still waiting in line is not a hold for holdAll", () -> {
                Dibs a = as("a", "human"), b = as("b", "human");
                try (Lease theirs = b.hold("hh/1")) {
                    Thread t = new Thread(() -> { try (Lease l = a.hold("hh/1", HoldOptions.defaults().waitTimeout(Duration.ofSeconds(3)))) { } catch (RuntimeException ignored) { } });
                    t.start();
                    waitFor(() -> { Map<String, Object> s = b.status("hh/1"); return s != null && !((List<?>) s.get("queue")).isEmpty(); });
                    try { a.holdAll(List.of("hh/1")); check(false, "busy"); }
                    catch (DibsException.BusyAll expected) { }
                    try { t.join(); } catch (InterruptedException e) { throw new RuntimeException(e); }
                }
            });

            test("a policy for a prefix changes how long a waiter takes to age", () -> {
                Dibs a = as("a", "human"), b = as("b", "human");
                Lease la = a.hold("t/11");
                Thread t = new Thread(() -> { try (Lease l = b.hold("t/11")) { } });
                t.start();
                sleep(250);
                check("fifo".equals(a.queue("t/11").get(0).get("why")), "the default: 5 minutes");
                a.setPolicy("t/", null, 100L);                                                // 0 would switch aging off
                sleep(300);
                Map<String, Object> e = a.queue("t/11").get(0);
                check("aged".equals(e.get("why")) && "high".equals(e.get("effective")), "aged now: " + e);
                a.removePolicy("t/");                                                         // accepted (a waiter that already aged stays aged)
                la.close();
                try { t.join(10000); } catch (InterruptedException ie) { throw new RuntimeException(ie); }
            });

            test("a delegated key goes to the chosen waiter and comes back to the delegator", () -> {
                Dibs a = as("a", "human"), b = as("b", "human"), x = as("x", "human");
                Lease la = a.hold("t/10");
                List<String> order = new CopyOnWriteArrayList<>();
                Thread tx = new Thread(() -> { try (Lease l = x.hold("t/10")) { order.add("x"); } });
                tx.start();
                sleep(250);
                Thread tb = new Thread(() -> { try (Lease l = b.hold("t/10")) { order.add("b"); } });
                tb.start();
                sleep(250);
                long token = ((Number) a.queue("t/10").stream().filter(e -> e.get("actor").equals("b")).findFirst().get().get("token")).longValue();
                la.delegate(token);                                                           // "let b go first"
                try { tb.join(10000); } catch (InterruptedException e) { throw new RuntimeException(e); }
                check(order.equals(List.of("b")), "b went ahead of x: " + order);
                check(!la.lost().isDone(), "the delegator still owns it afterwards");
                check(ownerId(a, "t/10").equals("a"), "the key came back to a");
                la.close();
                try { tx.join(10000); } catch (InterruptedException e) { throw new RuntimeException(e); }
                check(order.equals(List.of("b", "x")), "then x: " + order);
            });

            test("retryConflicts retries a failed version check with backoff and then gives up", () -> {
                int[] tries = {0};
                int v = Dibs.retryConflicts(() -> { if (++tries[0] < 3) throw new DibsException.Conflict("stale"); return tries[0]; }, 5, 5, 10);
                check(v == 3, "third try wins: " + v);
                tries[0] = 0;
                try {
                    Dibs.retryConflicts(() -> { tries[0]++; throw new DibsException.Conflict("stale"); }, 4, 1, 2);
                    check(false, "should give up");
                } catch (DibsException.Conflict expected) { check(tries[0] == 4, "four tries: " + tries[0]); }
                tries[0] = 0;
                try {
                    Dibs.retryConflicts(() -> { tries[0]++; throw new IllegalStateException("boom"); }, 5, 1, 2);
                } catch (IllegalStateException expected) { check(tries[0] == 1, "other errors are not retried"); }
            });

            test("a lease outlives its window while alive and frees when the holder dies", () -> {
                Dibs a = Dibs.connect(new String[] {ep}, new Actor("a", "human"), Duration.ofMillis(900), Duration.ofSeconds(2));
                Dibs b = as("b", "human");
                Lease la = a.hold("t/5");
                sleep(2000);
                check(!la.isLost(), "the heartbeat keeps it");
                try {
                    b.hold("t/5", HoldOptions.defaults().queue(false));
                    check(false, "still held");
                } catch (DibsException.Busy expected) { /* ok */ }
                a.close(); // the holder vanishes without a release
                long t0 = System.nanoTime();
                b.hold("t/5", HoldOptions.defaults().waitTimeout(Duration.ofSeconds(5))).close();
                check((System.nanoTime() - t0) / 1_000_000 < 3000, "freed within the window");
            });

            test("a server that dies fails closed: new holds and reads throw, and a held lease is lost", () -> {
                String ep2 = "127.0.0.1:" + (port + 1);
                Process p2;
                try { p2 = new ProcessBuilder(exe, "--dev", "--listen", ep2).redirectErrorStream(true).redirectOutput(ProcessBuilder.Redirect.DISCARD).start(); }
                catch (java.io.IOException e) { throw new RuntimeException(e); }
                try {
                    Dibs a = null;
                    for (int i = 0; i < 50 && a == null; i++) {
                        try { a = Dibs.connect(new String[] {ep2}, new Actor("a", "human"), Duration.ofSeconds(1), Duration.ofMillis(300)); }
                        catch (DibsException e) { sleep(100); }
                    }
                    Lease lease = a.hold("f/1");
                    check(a.status("f/1") != null, "held before the server dies");
                    p2.destroyForcibly();
                    sleep(300);
                    try { a.hold("f/2"); check(false, "a new governed write is refused"); } catch (DibsException.Unavailable expected) { }
                    try { a.status("f/1"); check(false, "and so is a read of the lock state"); } catch (DibsException.Unavailable expected) { }
                    for (int i = 0; i < 40 && !lease.lost().isDone(); i++) sleep(100);
                    check(lease.lost().isDone(), "lost once it cannot renew for a whole window");
                } finally { p2.destroyForcibly(); }
            });

            test("a token is sent first and a wrong one is refused", () -> {
                java.nio.file.Path dir = tempDir();
                String ep3 = "127.0.0.1:" + (port + 2);
                Process p3 = serve(exe, ep3, "--auth-file", write(dir, "auth.txt", "s3cret-s3cret-s3cret alice team/\n"));
                try {
                    Security good = Security.none().token("s3cret-s3cret-s3cret");
                    Dibs a = connectRetry(ep3, good);
                    try (Lease l = a.hold("team/1")) { check(l.token() > 0, "token"); }
                    try { a.hold("other/1"); check(false, "outside the prefix"); }
                    catch (DibsException.Protocol e) { check("forbidden".equals(e.code()), e.code()); }
                    try { connectRetry(ep3, Security.none().token("not-the-secret-at-all")); check(false, "wrong token"); }
                    catch (DibsException.Protocol expected) { /* ok */ }
                    try { connectRetry(ep3, Security.none()).status("team/1"); check(false, "no token"); }
                    catch (DibsException.Protocol e) { check("unauthorized".equals(e.code()), e.code()); }
                } finally { p3.destroyForcibly(); }
            });

            test("TLS with a trusted certificate", () -> {
                java.nio.file.Path dir = tempDir();
                String crt = dir.resolve("s.pem").toString(), key = dir.resolve("s.key").toString();
                try {
                    Process o = new ProcessBuilder("openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "2", "-subj", "/CN=localhost",
                            "-addext", "subjectAltName=IP:127.0.0.1,DNS:localhost", "-keyout", key, "-out", crt)
                            .redirectErrorStream(true).redirectOutput(ProcessBuilder.Redirect.DISCARD).start();
                    if (o.waitFor() != 0) throw new java.io.IOException("openssl failed");
                } catch (java.io.IOException | InterruptedException e) { System.out.println("      (skipped: no openssl)"); return; }
                String ep4 = "127.0.0.1:" + (port + 3);
                Process p4 = serve(exe, ep4, "--tls-cert", crt, "--tls-key", key);
                try {
                    Dibs a = connectRetry(ep4, Security.none().trust(java.nio.file.Path.of(crt)));
                    try (Lease l = a.hold("t/tls")) { check(l.token() > 0, "token over TLS"); }
                    try { Dibs.connect(new String[] {ep4}, new Actor("x", "code"), Duration.ofSeconds(30), Duration.ofSeconds(2), Security.none().tls()); check(false, "untrusted"); }
                    catch (DibsException.Unavailable expected) { /* ok */ }
                    try { Dibs.connect(new String[] {ep4}, new Actor("x", "code"), Duration.ofSeconds(30), Duration.ofSeconds(2), Security.none()).status("t/x"); check(false, "plain"); }
                    catch (DibsException.Unavailable expected) { /* ok */ }
                } finally { p4.destroyForcibly(); }
            });

            test("a rate-limited request waits and is sent again", () -> {
                String ep5 = "127.0.0.1:" + (port + 5);
                Process p5 = serve(exe, ep5, "--max-requests-per-sec", "20", "--request-burst", "5");
                try {
                    Dibs a = connectRetry(ep5, Security.none());
                    long t0 = System.nanoTime();
                    for (int i = 0; i < 40; i++) a.status("r/1");
                    check((System.nanoTime() - t0) / 1_000_000 > 1000, "40 requests at 20 a second cannot take less");
                    a.close();
                } finally { p5.destroyForcibly(); }
            });

            test("a full server is told apart from a dead one and not dialed again at once", () -> {
                String ep6 = "127.0.0.1:" + (port + 6);
                Process p6 = serve(exe, ep6, "--max-connections", "1");
                try {
                    Dibs first = connectRetry(ep6, Security.none());
                    first.status("c/1");
                    Dibs b = Dibs.connect(new String[] {ep6}, new Actor("b", "code"), Duration.ofSeconds(30), Duration.ofMillis(500));
                    try { b.status("c/1"); check(false, "the second connection should be refused"); }
                    catch (DibsException.Unavailable e) { check(e.getMessage().contains("connection limit"), e.getMessage()); }
                    try { b.status("c/1"); check(false, "still full"); }
                    catch (DibsException.Unavailable e) { check(e.getMessage().contains("not dialing"), e.getMessage()); }
                    first.close();
                    boolean in = false;
                    for (int i = 0; i < 60 && !in; i++) {
                        try { b.status("c/1"); in = true; }
                        catch (DibsException.Unavailable e) { sleep(200); }
                    }
                    check(in, "the place was never freed");
                    b.close();
                } finally { p6.destroyForcibly(); }
            });

            // The server writes `too_many_connections` and closes at once; the client's reader thread then closes its socket
            // while the caller may be about to send. Each new client must still be told it is the connection limit.
            test("a full server's refusal is reported as the connection limit, not as a lost connection", () -> {
                String ep7 = "127.0.0.1:" + (port + 7);
                Process p7 = serve(exe, ep7, "--max-connections", "1");
                try {
                    Dibs first = connectRetry(ep7, Security.none());
                    first.status("c/1");
                    for (int i = 0; i < 60; i++) {
                        Dibs b = Dibs.connect(new String[] {ep7}, new Actor("b" + i, "code"), Duration.ofSeconds(30), Duration.ofMillis(500));
                        try { b.status("c/1"); check(false, "the second connection should be refused"); }
                        catch (DibsException.Unavailable e) { check(e.getMessage().contains("connection limit"), "try " + i + ": " + e.getMessage()); }
                        b.close();
                    }
                    first.close();
                } finally { p7.destroyForcibly(); }
            });

            test("unavailable fails closed", () -> {
                try {
                    Dibs.connect(new String[] {"127.0.0.1:1"}, new Actor("x", "code"), Duration.ofSeconds(30), Duration.ofMillis(300));
                    check(false, "should not connect");
                } catch (DibsException.Unavailable expected) { /* ok */ }
            });

            test("a bad actor kind is named", () -> {
                try {
                    new Actor("x", "agent");
                    check(false, "should refuse");
                } catch (IllegalArgumentException e) {
                    check(e.getMessage().contains("autonomous"), e.getMessage());
                }
            });

            test("the test server starts on a free port and serves a client", () -> {
                try (DibsTestServer server = DibsTestServer.start()) {
                    try (Lease l = server.connect("alice", "human").hold("ts/1")) { check(l.token() > 0, "token"); }
                    check(server.connect("bob", "human").status("ts/1") == null, "free after close");
                }
            });

            test("the test server passes flags on and a restart forgets state", () -> {
                DibsTestServer server = DibsTestServer.start("--max-connections", "50");
                try {
                    server.connect("alice", "human").hold("ts/2");
                    server.stop();
                    try {
                        Dibs.connect(new String[] {server.endpoint()}, new Actor("x", "code"), Duration.ofSeconds(30), Duration.ofMillis(300));
                        check(false, "should be down");
                    } catch (DibsException.Unavailable expected) { /* ok */ }
                    server.restart();
                    check(server.connect("alice", "human").status("ts/2") == null, "state is gone");
                } finally { server.close(); }
            });

            test("a reservation over the exposed API", () -> {
                try (DibsTestServer server = DibsTestServer.start("--manual-clock")) {
                    DibsApi api = new DibsApi(server.connect("alice", "human"), DibsApi.Mode.ALL);
                    Actor alice = new Actor("alice", "human"), mallory = new Actor("mallory", "human");
                    Map<String, List<String>> none = Map.of();
                    String id = (String) api.handle("POST", "/hold", none, "{\"key\":\"api/res\"}", alice).body.get("lease");
                    check(api.handle("POST", "/leases/" + id + "/reserve", none, "{\"duration_ms\":0}", alice).status == 400, "zero is refused");
                    DibsApi.Reply r = api.handle("POST", "/leases/" + id + "/reserve", none, "{\"duration_ms\":3600000}", alice);
                    check(r.status == 200, "reserved " + r.body);
                    long token = ((Number) r.body.get("token")).longValue();
                    check(api.handle("POST", "/leases/" + id + "/heartbeat", none, "{}", alice).status == 404, "the lease is gone");
                    Map<String, Object> seen = (Map<String, Object>) api.handle("GET", "/reservation", Map.of("key", List.of("api/res")), null, mallory).body.get("reservation");
                    check(((Number) seen.get("token")).longValue() == token && ((Number) seen.get("remaining_ms")).longValue() > 0, "visible");
                    String ext = "{\"key\":\"api/res\",\"token\":" + token + ",\"duration_ms\":7200000}";
                    check(api.handle("POST", "/reservations/extend", none, ext, mallory).status == 403, "not yours");
                    check(api.handle("POST", "/reservations/extend", none, ext, alice).status == 200, "extended");
                    String rel = "{\"key\":\"api/res\",\"token\":" + token + ",\"version\":\"9\"}";
                    check(api.handle("POST", "/reservations/release", none, rel, alice).status == 200, "released");
                    check(api.handle("GET", "/reservation", Map.of("key", List.of("api/res")), null, mallory).body.get("reservation") == null, "free");
                    check(api.handle("POST", "/reservations/release", none, rel, alice).status == 404, "gone");
                }
            });

            test("a waiter asks for a turn over the exposed API and the owner's lease declines", () -> {
                try (DibsTestServer server = DibsTestServer.start()) {
                    Dibs admin = server.connect("admin", "human");
                    DibsApi api = new DibsApi(server.connect("alice", "human"), DibsApi.Mode.ALL);
                    DibsApi read = new DibsApi(admin, DibsApi.Mode.READ);
                    Actor alice = new Actor("alice", "human"), bob = new Actor("bob", "human"), mallory = new Actor("mallory", "human");
                    Map<String, List<String>> none = Map.of();
                    String id = (String) api.handle("POST", "/hold", none, "{\"key\":\"api/rt\"}", alice).body.get("lease");
                    Dibs bobClient = server.connect("bob", "human");
                    Lease[] got = new Lease[1];
                    Thread t = new Thread(() -> got[0] = bobClient.hold("api/rt", new HoldOptions().queue(true)));
                    t.start();
                    for (int i = 0; i < 200 && admin.queue("api/rt").isEmpty(); i++) sleep(25);
                    long token = ((Number) admin.queue("api/rt").get(0).get("token")).longValue();
                    String ask = "{\"key\":\"api/rt\",\"token\":" + token + ",\"reason\":\"release deadline\",\"need_ms\":600000}";
                    check(read.handle("POST", "/request-turn", none, ask, bob).status == 403, "read mode refuses");
                    check(api.handle("GET", "/request-turn", none, null, bob).status == 405, "POST only");
                    check(api.handle("POST", "/request-turn", none, "{\"key\":\"api/rt\"}", bob).status == 400, "token needed");
                    check(api.handle("POST", "/request-turn", none, ask, bob).status == 200, "asked");
                    List<OpenRequest> open = admin.requests("api/");
                    check(open.size() == 1 && "release deadline".equals(open.get(0).request().reason()), "one open request");
                    check(api.handle("POST", "/leases/" + id + "/decline", none, "{\"to\":" + token + "}", mallory).status == 403, "not yours");
                    check(api.handle("POST", "/leases/" + id + "/decline", none, "{\"to\":999999}", alice).status == 409, "not queued");
                    check(api.handle("POST", "/leases/" + id + "/decline", none, "{\"to\":" + token + ",\"note\":\"after lunch\"}", alice).status == 200, "declined");
                    check(admin.requests("api/").isEmpty(), "closed");
                    check(api.handle("DELETE", "/leases/" + id, none, null, alice).status == 200, "released");
                    try { t.join(10000); } catch (InterruptedException e) { throw new RuntimeException(e); }
                    got[0].close();
                }
            });

            test("advanceClock ends a lease without waiting", () -> {
                try (DibsTestServer server = DibsTestServer.start("--manual-clock")) {
                    Dibs a = server.connect("alice", "human");
                    Lease l = a.hold("clock/1");
                    check(server.connect("bob", "human").status("clock/1") != null, "owned");
                    check(server.advanceClock(600_000) == 600_000, "new time");
                    check(server.connect("bob", "human").status("clock/1") == null, "expired");
                    try { l.close(); } catch (RuntimeException ignored) { /* the lease is already gone */ }
                }
            });

            test("a reservation outlives its heartbeat, queues others and ends at its time", () -> {
                try (DibsTestServer server = DibsTestServer.start("--manual-clock")) {
                    Dibs ed = server.connect("ed", "human");
                    Dibs bo = server.connect("bo", "human");
                    Lease lease = ed.hold("res/1", HoldOptions.defaults().window(Duration.ofSeconds(10)));
                    Reservation res = lease.reserve(Duration.ofHours(1));
                    check(res.token() == lease.token(), "same token");
                    lease.close(); // keeps the reservation
                    server.advanceClock(3_000_000);
                    Reservation got = bo.reservation("res/1");
                    check(got != null && got.remaining().toMillis() > 500_000, "waiters see the time left");
                    Reservation again = ed.extend("res/1", res.token(), Duration.ofMinutes(1));
                    check(again.expiresAt() >= res.expiresAt(), "never earlier");
                    server.advanceClock(700_000);
                    check(bo.reservation("res/1") == null, "ended at its time");
                    bo.hold("res/1", HoldOptions.defaults().queue(false)).close();
                }
            });

            test("detach stops the heartbeat; renew by key and token keeps the hold, release ends it", () -> {
                try (DibsTestServer server = DibsTestServer.start("--manual-clock")) {
                    Dibs ed = server.connect("ed", "human");
                    Dibs bo = server.connect("bo", "human");
                    Lease lease = ed.hold("det/1", HoldOptions.defaults().window(Duration.ofSeconds(10)));
                    long token = lease.detach();
                    check(token == lease.token(), "detach returns the token");
                    lease.close(); // does nothing now
                    try { bo.hold("det/1", HoldOptions.defaults().queue(false)); check(false, "still held after close"); }
                    catch (DibsException.Busy expected) { /* ok */ }
                    server.advanceClock(6_000);
                    long end = ed.renew("det/1", token);
                    server.advanceClock(6_000); // 12 s in: only the renew keeps it
                    try { bo.hold("det/1", HoldOptions.defaults().queue(false)); check(false, "renew kept it"); }
                    catch (DibsException.Busy expected) { /* ok */ }
                    check(end > 0, "renew returns the new end");
                    server.advanceClock(11_000); // no more renewals: the window ends
                    try { ed.renew("det/1", token); check(false, "lapsed"); }
                    catch (DibsException.Protocol e) { check("unknown_token".equals(e.code()) || "not_owner".equals(e.code()), e.code()); }
                    bo.hold("det/1", HoldOptions.defaults().queue(false)).close();
                    Lease two = ed.hold("det/2");
                    long t2 = two.detach();
                    ed.release("det/2", t2);
                    bo.hold("det/2", HoldOptions.defaults().queue(false)).close();
                }
            });

            test("extend needs a reservation; release and break work from a stored token", () -> {
                try (DibsTestServer server = DibsTestServer.start("--manual-clock")) {
                    Dibs ed = server.connect("ed", "human");
                    Lease lease = ed.hold("res/2");
                    try { ed.extend("res/2", lease.token(), Duration.ofSeconds(1)); check(false, "should fail"); }
                    catch (DibsException.Protocol e) { check("not_reserved".equals(e.code()), e.code()); }
                    try { lease.reserve(Duration.ZERO); check(false, "should fail"); } catch (IllegalArgumentException expected) { /* ok */ }
                    Reservation res = lease.reserve(Duration.ofMinutes(1));
                    ed.release(res.key(), res.token(), 7);
                    check(ed.status("res/2") == null, "released");
                    ed.hold("res/3").reserve(Duration.ofMinutes(1));
                    ed.breakReservation("res/3");
                    check(ed.status("res/3") == null, "broken");
                }
            });

            test("a waiter asks, the owner declines, an administrator breaks and names who goes next", () -> {
                try (DibsTestServer server = DibsTestServer.start("--manual-clock", "--request-gap-ms", "0")) {
                    Dibs ed = server.connect("ed", "human");
                    Dibs bo = server.connect("bo", "human");
                    Dibs cy = server.connect("cy", "human");
                    Lease lease = ed.hold("req/1");
                    Lease[] got = new Lease[2];
                    Thread tb = new Thread(() -> got[0] = bo.hold("req/1"));
                    tb.start();
                    for (int i = 0; i < 100 && ed.queue("req/1").size() < 1; i++) sleep(20);
                    Thread tc = new Thread(() -> got[1] = cy.hold("req/1"));
                    tc.start();
                    for (int i = 0; i < 100 && ed.queue("req/1").size() < 2; i++) sleep(20);
                    long boToken = ((Number) ed.queue("req/1").get(0).get("token")).longValue();
                    long cyToken = ((Number) ed.queue("req/1").get(1).get("token")).longValue();
                    bo.requestTurn("req/1", boToken, "release deadline", Duration.ofMinutes(10));
                    List<OpenRequest> open = ed.requests("req/");
                    check(open.size() == 1, "one open request");
                    check("bo".equals(open.get(0).waiter()) && "ed".equals(open.get(0).owner()), "waiter and owner");
                    check("release deadline".equals(open.get(0).request().reason()), "reason");
                    check(Duration.ofMinutes(10).equals(open.get(0).request().need()), "need");
                    try { ed.requestTurn("req/1", lease.token(), null, null); check(false, "should fail"); }
                    catch (DibsException.Protocol e) { check("not_queued".equals(e.code()), e.code()); }
                    ed.declineTurn("req/1", lease.token(), boToken, "after lunch");
                    check(ed.requests(null).isEmpty(), "declined");
                    cy.requestTurn("req/1", cyToken, "on call", null);
                    ed.breakHold("req/1", cyToken);
                    check("cy".equals(((Map<?, ?>) ((Map<?, ?>) ed.status("req/1").get("owner")).get("actor")).get("id")), "cy goes next");
                    try { ed.breakHold("req/1", 999999L); check(false, "should fail"); }
                    catch (DibsException.Protocol e) { check("not_queued".equals(e.code()), e.code()); }
                    lease.close();
                    try { tc.join(5000); } catch (InterruptedException ie) { throw new RuntimeException(ie); }
                    got[1].close();
                    try { tb.join(5000); } catch (InterruptedException ie) { throw new RuntimeException(ie); }
                    got[0].close();
                }
            });

            test("ping reports the server clock", () -> {
                try (DibsTestServer server = DibsTestServer.start("--manual-clock")) {
                    Dibs a = server.connect("alice", "human");
                    check(((Number) a.ping().get("now")).longValue() == 0, "starts at 0");
                    server.advanceClock(5000);
                    check(((Number) a.ping().get("now")).longValue() == 5000, "moved");
                }
            });

            test("advanceClock needs the flag", () -> {
                try (DibsTestServer server = DibsTestServer.start()) {
                    try { server.advanceClock(1000); check(false, "should fail"); }
                    catch (IllegalStateException e) { check(e.getMessage().contains("manual-clock"), e.getMessage()); }
                }
            });

            test("the test server reports a bad flag", () -> {
                try { DibsTestServer.start("--no-such-flag"); check(false, "should fail"); }
                catch (IllegalStateException e) { check(e.getMessage().contains("exited with code"), e.getMessage()); }
            });
        } finally {
            p.destroyForcibly();
        }
        System.out.println(failed == 0 ? "all passed" : failed + " failed");
        System.exit(failed == 0 ? 0 : 1);
    }
}
