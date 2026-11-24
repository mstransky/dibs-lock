package dev.dibs;

import java.io.File;
import java.io.IOException;
import java.net.InetSocketAddress;
import java.net.ServerSocket;
import java.net.Socket;
import java.util.ArrayList;
import java.util.List;

/**
 * A private {@code dibsd} for your own tests: a free port, in memory ({@code --dev}), stopped on {@link #close()}.
 *
 * <pre>{@code
 * try (DibsTestServer server = DibsTestServer.start()) {
 *     Dibs dibs = server.connect("alice", "human");
 *     try (Lease lease = dibs.hold("order/1")) { ... }
 * }
 * }</pre>
 *
 * The binary is found in this order: {@code $DIBSD}, {@code target/debug/dibsd} of the Dibs repository above the
 * working directory, {@code dibsd} on the PATH. Extra flags go to {@link #start(String...)}. {@link #stop()} then
 * {@link #restart()} simulates a restart on the same port (state is lost, as without {@code --data}).
 */
public final class DibsTestServer implements AutoCloseable {
    private final int port;
    private final String exe;
    private final List<String> extra;
    private final List<Dibs> clients = new ArrayList<>();
    private Process process;

    private DibsTestServer(int port, String exe, List<String> extra) {
        this.port = port;
        this.exe = exe;
        this.extra = extra;
    }

    public static DibsTestServer start(String... extraArgs) {
        DibsTestServer s = new DibsTestServer(freePort(), findDibsd(), List.of(extraArgs));
        s.restart();
        return s;
    }

    public int port() { return port; }

    public String endpoint() { return "127.0.0.1:" + port; }

    /** A client of this server; {@link #stop()} closes it. */
    public synchronized Dibs connect(String actorId, String kind) {
        Dibs d = Dibs.connect(endpoint(), new Actor(actorId, kind));
        clients.add(d);
        return d;
    }

    /** Start the process again after {@link #stop()} (a no-op while it runs). */
    public synchronized void restart() {
        if (process != null && process.isAlive()) return;
        List<String> cmd = new ArrayList<>(List.of(exe, "--dev", "--listen", endpoint(), "--tick-ms", "50"));
        cmd.addAll(extra);
        try {
            process = new ProcessBuilder(cmd).redirectErrorStream(true).redirectOutput(ProcessBuilder.Redirect.DISCARD).start();
        } catch (IOException e) {
            throw new IllegalStateException("cannot run " + exe + ": " + e.getMessage() + " (set $DIBSD or run `cargo build -p dibsd`)", e);
        }
        long end = System.nanoTime() + 10_000_000_000L;
        while (System.nanoTime() < end) {
            if (!process.isAlive()) throw new IllegalStateException("dibsd exited with code " + process.exitValue() + "; check the flags " + extra);
            try (Socket s = new Socket()) {
                s.connect(new InetSocketAddress("127.0.0.1", port), 500);
                return;
            } catch (IOException notYet) {
                try { Thread.sleep(30); } catch (InterruptedException e) { Thread.currentThread().interrupt(); break; }
            }
        }
        stop();
        throw new IllegalStateException("dibsd did not start");
    }

    public synchronized void stop() {
        for (Dibs d : clients) { try { d.close(); } catch (RuntimeException ignored) { /* already closed */ } }
        clients.clear();
        Process p = process;
        process = null;
        if (p != null) {
            p.destroyForcibly();
            try { p.waitFor(); } catch (InterruptedException e) { Thread.currentThread().interrupt(); }
        }
    }

    @Override public void close() { stop(); }

    static String findDibsd() {
        String env = System.getenv("DIBSD");
        if (env != null && !env.isEmpty()) return env;
        String name = System.getProperty("os.name").startsWith("Windows") ? "dibsd.exe" : "dibsd";
        for (File dir = new File("").getAbsoluteFile(); dir != null; dir = dir.getParentFile()) {
            File c = new File(dir, "target/debug/" + name);
            if (new File(dir, "Cargo.toml").exists() && c.exists()) return c.getPath();
        }
        return name;   // the PATH; start() reports it if it is not there
    }

    private static int freePort() {
        try (ServerSocket s = new ServerSocket(0, 1, java.net.InetAddress.getByName("127.0.0.1"))) {
            return s.getLocalPort();
        } catch (IOException e) {
            throw new IllegalStateException("no free port", e);
        }
    }
}
