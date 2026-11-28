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
 * The binary is found in this order: {@code $DIBSD}, the binary shipped in the jar ({@code dibs-native/<os>-<arch>/}), {@code target/debug/dibsd} of the
 * Dibs repository above the working directory, {@code dibsd} on the PATH. Extra flags go to {@link #start(String...)}. {@link #stop()} then
 * {@link #restart()} simulates a restart on the same port (state is lost, as without {@code --data}).
 *
 * <p>Start it with {@code "--manual-clock"} and time stands still until you move it: {@code server.advanceClock(31_000)}
 * ends a 30 s lease at once, with no sleeping. Without that flag {@code advanceClock} throws.
 */
public final class DibsTestServer implements AutoCloseable {
    private final int port;
    private final String exe;
    private final List<String> extra;
    private final List<Dibs> clients = new ArrayList<>();
    private Process process;
    private long now;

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

    /** Move the server's manual clock forward by {@code ms} (leases expire, waiters are granted); returns the new time. */
    public synchronized long advanceClock(long ms) {
        if (!extra.contains("--manual-clock")) throw new IllegalStateException("advanceClock needs DibsTestServer.start(\"--manual-clock\")");
        if (ms < 0) throw new IllegalArgumentException("time never goes backwards");
        long to = now + ms;
        try (Socket s = new Socket("127.0.0.1", port)) {
            s.setSoTimeout(5000);
            s.getOutputStream().write(("{\"id\":1,\"op\":\"advance\",\"to\":" + to + "}\n").getBytes(java.nio.charset.StandardCharsets.UTF_8));
            s.getOutputStream().flush();
            String line = new java.io.BufferedReader(new java.io.InputStreamReader(s.getInputStream(), java.nio.charset.StandardCharsets.UTF_8)).readLine();
            if (line == null || !line.contains("\"result\":\"ok\"")) throw new IllegalStateException("advance failed: " + line);
        } catch (IOException e) {
            throw new IllegalStateException("advance failed: " + e.getMessage(), e);
        }
        now = to;
        return to;
    }

    /** Start the process again after {@link #stop()} (a no-op while it runs). */
    public synchronized void restart() {
        if (process != null && process.isAlive()) return;
        now = 0;   // a manual clock starts at 0 with every process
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
        File bundled = bundled(name);
        if (bundled != null) return bundled.getPath();
        for (File dir = new File("").getAbsoluteFile(); dir != null; dir = dir.getParentFile()) {
            File c = new File(dir, "target/debug/" + name);
            if (new File(dir, "Cargo.toml").exists() && c.exists()) return c.getPath();
        }
        return name;   // the PATH; start() reports it if it is not there
    }

    /** The binary shipped in the jar (under {@code dibs-native/<os>-<arch>/}), copied to a temp file; null when there is none. */
    private static File bundled(String name) {
        String os = System.getProperty("os.name").toLowerCase(), arch = System.getProperty("os.arch").toLowerCase();
        String rid = (os.startsWith("windows") ? "win" : os.contains("mac") ? "osx" : "linux") + "-"
                + (arch.equals("amd64") || arch.equals("x86_64") ? "x64" : arch.equals("aarch64") ? "arm64" : arch);
        try (java.io.InputStream in = DibsTestServer.class.getResourceAsStream("/dibs-native/" + rid + "/" + name)) {
            if (in == null) return null;
            File dir = java.nio.file.Files.createTempDirectory("dibsd-").toFile();
            File f = new File(dir, name);
            java.nio.file.Files.copy(in, f.toPath());
            f.setExecutable(true);
            f.deleteOnExit();
            dir.deleteOnExit();
            return f;
        } catch (IOException e) {
            return null;
        }
    }

    private static int freePort() {
        try (ServerSocket s = new ServerSocket(0, 1, java.net.InetAddress.getByName("127.0.0.1"))) {
            return s.getLocalPort();
        } catch (IOException e) {
            throw new IllegalStateException("no free port", e);
        }
    }
}
