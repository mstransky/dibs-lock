package dev.dibs.testcontainers;

import dev.dibs.Actor;
import dev.dibs.Dibs;
import java.io.BufferedReader;
import java.io.IOException;
import java.io.InputStreamReader;
import java.net.Socket;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.List;
import org.testcontainers.containers.GenericContainer;
import org.testcontainers.containers.wait.strategy.Wait;
import org.testcontainers.utility.DockerImageName;

/**
 * A private in-memory {@code dibsd} in Docker, for tests:
 *
 * <pre>{@code
 * try (DibsContainer dibsd = new DibsContainer()) {
 *     dibsd.start();
 *     Dibs alice = dibsd.connect("alice", "human");
 * }
 * }</pre>
 *
 * The image is {@code dibs:latest} (build it with {@code docker build -t dibs .}); pass another name to the
 * constructor, for example the one your registry serves. Clients made with {@link #connect} are closed with the
 * container. With {@link #withManualClock()} time moves only when you call {@link #advanceClock(long)}.
 */
public class DibsContainer extends GenericContainer<DibsContainer> {
    public static final String DEFAULT_IMAGE = "dibs:latest";
    public static final int PORT = 7878;

    private final List<Dibs> clients = new ArrayList<>();
    private boolean manualClock;
    private long now;

    public DibsContainer() { this(DEFAULT_IMAGE); }

    public DibsContainer(String image) {
        super(DockerImageName.parse(image));
        withExposedPorts(PORT);
        withCommand("--dev", "--listen", "0.0.0.0:" + PORT);
        waitingFor(Wait.forListeningPort());
    }

    /** The server's clock stands still until {@link #advanceClock(long)}: leases expire and waiters are granted on demand. */
    public DibsContainer withManualClock() {
        manualClock = true;
        withCommand("--dev", "--manual-clock", "--listen", "0.0.0.0:" + PORT);
        return this;
    }

    /** {@code host:port} as seen from the test. */
    public String endpoint() { return getHost() + ":" + getMappedPort(PORT); }

    /** A client of this server; it is closed when the container stops. */
    public synchronized Dibs connect(String actorId, String kind) {
        Dibs d = Dibs.connect(endpoint(), new Actor(actorId, kind));
        clients.add(d);
        return d;
    }

    /** Move the manual clock forward by {@code ms}; returns the new time. Needs {@link #withManualClock()}. */
    public synchronized long advanceClock(long ms) {
        if (!manualClock) throw new IllegalStateException("advanceClock needs withManualClock()");
        if (ms < 0) throw new IllegalArgumentException("time never goes backwards");
        long to = now + ms;
        try (Socket s = new Socket(getHost(), getMappedPort(PORT))) {
            s.setSoTimeout(5000);
            s.getOutputStream().write(("{\"id\":1,\"op\":\"advance\",\"to\":" + to + "}\n").getBytes(StandardCharsets.UTF_8));
            s.getOutputStream().flush();
            String line = new BufferedReader(new InputStreamReader(s.getInputStream(), StandardCharsets.UTF_8)).readLine();
            if (line == null || !line.contains("\"result\":\"ok\"")) throw new IllegalStateException("advance failed: " + line);
        } catch (IOException e) {
            throw new IllegalStateException("advance failed: " + e.getMessage(), e);
        }
        now = to;
        return to;
    }

    @Override
    protected void containerIsStopping(com.github.dockerjava.api.command.InspectContainerResponse info) {
        synchronized (this) {
            for (Dibs d : clients) {
                try {
                    d.close();
                } catch (RuntimeException ignored) {
                    // the server is going away anyway
                }
            }
            clients.clear();
            now = 0;
        }
    }
}
