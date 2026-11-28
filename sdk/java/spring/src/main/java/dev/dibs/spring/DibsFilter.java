package dev.dibs.spring;

import dev.dibs.Actor;
import dev.dibs.Dibs;
import dev.dibs.DibsException;
import dev.dibs.HoldOptions;
import dev.dibs.Lease;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.time.Duration;
import java.util.List;
import javax.servlet.FilterChain;
import javax.servlet.ServletException;
import javax.servlet.http.HttpServletRequest;
import javax.servlet.http.HttpServletResponse;
import org.springframework.web.filter.OncePerRequestFilter;

/**
 * Holds a record while a request that changes it runs. One rule per governed route, one line to install:
 *
 * <pre>{@code
 * new DibsFilter(dibs, "PUT /notes/{id} note/{id}", "DELETE /notes/{id} note/{id}")
 * }</pre>
 *
 * A rule is {@code METHOD pattern key-template}; {@code {name}} in the pattern matches one path segment and is filled
 * into the key. The hold lasts until the response has been written. Another actor holds the record: {@code 423} with the
 * owner and {@code Retry-After} ({@link #queue(boolean) queue(true)} waits in line instead). Dibs cannot be reached:
 * {@code 503} (fail closed). The actor is {@code request.getRemoteUser()} or the {@code X-Dibs-Actor} header, with the
 * kind from {@code X-Dibs-Actor-Kind} ({@code human}, {@code assisted}, {@code autonomous}, {@code code}; anything else
 * is a {@code 400} that names them). Your own version check stays mandatory (ADR 0003). The lease is in the request
 * attribute {@link #LEASE_ATTRIBUTE} for your handler.
 */
public class DibsFilter extends OncePerRequestFilter {
    public static final String LEASE_ATTRIBUTE = "dibs.lease";

    private final Dibs dibs;
    private final Routes routes;

    public DibsFilter(Dibs dibs, String... rules) { this(dibs, List.of(rules)); }

    public DibsFilter(Dibs dibs, List<String> rules) {
        this.dibs = dibs;
        this.routes = new Routes(rules);
    }

    /** true: wait in line behind the current owner instead of answering 423. */
    public DibsFilter queue(boolean v) { routes.queue = v; return this; }

    /** How long a silent hold lasts (renewed while the request runs). Default 30 s. */
    public DibsFilter window(Duration v) { routes.window = v; return this; }

    /** With {@link #queue(boolean)}: give up waiting after this long (423). */
    public DibsFilter waitTimeout(Duration v) { routes.waitTimeout = v; return this; }

    /** The key a request would hold, or null for a route that is not governed. */
    public String keyFor(String method, String path) {
        return routes.keyFor(method, path);
    }

    @Override
    protected void doFilterInternal(HttpServletRequest req, HttpServletResponse res, FilterChain chain)
            throws ServletException, IOException {
        String path = req.getRequestURI().substring(req.getContextPath().length());
        String key = keyFor(req.getMethod(), path);
        if (key == null) {
            chain.doFilter(req, res);
            return;
        }
        String kind = req.getHeader("X-Dibs-Actor-Kind");
        if (kind == null) kind = "human";
        if (!Actor.KINDS.contains(kind)) {
            reply(res, Refusal.badKind(kind));
            return;
        }
        String who = req.getRemoteUser() != null ? req.getRemoteUser() : req.getHeader("X-Dibs-Actor");
        HoldOptions o = routes.holdOptions(new Actor(who == null ? "anonymous" : who, kind));
        Lease lease;
        try {
            lease = dibs.hold(key, o);
        } catch (DibsException e) {
            Refusal r = Refusal.of(e, key);
            if (r == null) throw e;
            reply(res, r);
            return;
        }
        req.setAttribute(LEASE_ATTRIBUTE, lease);
        try {
            chain.doFilter(req, res);
        } finally {
            try {
                lease.close();
            } catch (DibsException e) {
                logger.warn("could not release " + key + "; it expires by itself: " + e.getMessage());
            }
        }
    }

    private static void reply(HttpServletResponse res, Refusal r) throws IOException {
        res.setStatus(r.status);
        res.setContentType("application/json");
        res.setCharacterEncoding("UTF-8");
        if (r.retryAfterSeconds > 0) res.setHeader("Retry-After", Long.toString(r.retryAfterSeconds));
        byte[] body = r.json.getBytes(StandardCharsets.UTF_8);
        res.setContentLength(body.length);
        res.getOutputStream().write(body);
    }
}
