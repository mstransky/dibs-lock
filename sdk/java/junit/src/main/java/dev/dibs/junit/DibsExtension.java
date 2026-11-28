package dev.dibs.junit;

import dev.dibs.Dibs;
import dev.dibs.DibsTestServer;
import org.junit.jupiter.api.extension.AfterAllCallback;
import org.junit.jupiter.api.extension.BeforeAllCallback;
import org.junit.jupiter.api.extension.ExtensionContext;
import org.junit.jupiter.api.extension.ParameterContext;
import org.junit.jupiter.api.extension.ParameterResolutionException;
import org.junit.jupiter.api.extension.ParameterResolver;

/**
 * A private in-memory {@code dibsd} for one test class, started before its first test and stopped after its last.
 * Tests ask for what they need as parameters:
 *
 * <pre>{@code
 * @ExtendWith(DibsExtension.class)
 * class NotesTest {
 *     @Test void second_writer_is_refused(DibsTestServer server) {
 *         Dibs alice = server.connect("alice", "human");
 *         ...
 *     }
 * }
 * }</pre>
 *
 * A {@link Dibs} parameter is a client acting as {@code test} (kind {@code code}); use {@link DibsTestServer#connect}
 * for other actors. For a server with flags, register it yourself:
 * {@code @RegisterExtension static DibsExtension dibs = new DibsExtension("--manual-clock");} and then
 * {@code dibs.server().advanceClock(31_000)} ends a 30 s lease without sleeping.
 *
 * <p>The binary is found like the other SDK tests find it ({@code DIBSD}, then {@code target/debug} and
 * {@code target/release} above the working directory).
 */
public final class DibsExtension implements BeforeAllCallback, AfterAllCallback, ParameterResolver {
    private final String[] args;
    private DibsTestServer server;
    private Dibs client;

    /** For {@code @ExtendWith(DibsExtension.class)}: a server with no extra flags. */
    public DibsExtension() { this(new String[0]); }

    public DibsExtension(String... dibsdArgs) { args = dibsdArgs; }

    /** The running server (valid between the first and last test of the class). */
    public DibsTestServer server() {
        if (server == null) throw new IllegalStateException("the Dibs test server is not running");
        return server;
    }

    @Override
    public void beforeAll(ExtensionContext context) {
        server = DibsTestServer.start(args);
        client = server.connect("test", "code");
    }

    @Override
    public void afterAll(ExtensionContext context) {
        try {
            if (client != null) client.close();
        } finally {
            if (server != null) server.close();
            client = null;
            server = null;
        }
    }

    @Override
    public boolean supportsParameter(ParameterContext p, ExtensionContext c) {
        Class<?> t = p.getParameter().getType();
        return t == DibsTestServer.class || t == Dibs.class;
    }

    @Override
    public Object resolveParameter(ParameterContext p, ExtensionContext c) {
        Class<?> t = p.getParameter().getType();
        if (t == DibsTestServer.class) return server();
        if (t == Dibs.class) return client;
        throw new ParameterResolutionException("not a Dibs parameter: " + t);
    }
}
