package dev.dibs.spring;

import dev.dibs.Actor;
import dev.dibs.Dibs;
import dev.dibs.DibsException;
import dev.dibs.HoldOptions;
import dev.dibs.Lease;
import java.io.IOException;
import java.net.URLDecoder;
import java.net.URLEncoder;
import java.nio.charset.StandardCharsets;
import java.time.Duration;
import java.util.ArrayList;
import java.util.List;
import java.util.regex.Matcher;
import java.util.regex.Pattern;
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

    private static final class Rule {
        final String method;
        final Pattern path;
        final List<String> names = new ArrayList<>();
        final String template;

        Rule(String text) {
            String[] p = text.trim().split("\\s+");
            if (p.length != 3) {
                throw new IllegalArgumentException("a rule is 'METHOD /path/{name} key/{name}', not '" + text + "'");
            }
            method = p[0].toUpperCase();
            template = p[2];
            StringBuilder rx = new StringBuilder();
            Matcher m = Pattern.compile("\\{(\\w+)}").matcher(p[1]);
            int at = 0;
            while (m.find()) {
                rx.append(Pattern.quote(p[1].substring(at, m.start()))).append("([^/]+)");
                names.add(m.group(1));
                at = m.end();
            }
            rx.append(Pattern.quote(p[1].substring(at)));
            path = Pattern.compile(rx.toString());
        }

        String key(String requestMethod, String requestPath) {
            if (!method.equals(requestMethod.toUpperCase())) return null;
            Matcher m = path.matcher(requestPath);
            if (!m.matches()) return null;
            String key = template;
            for (int i = 0; i < names.size(); i++) {
                String v = URLDecoder.decode(m.group(i + 1).replace("+", "%2B"), StandardCharsets.UTF_8);
                key = key.replace("{" + names.get(i) + "}",
                        URLEncoder.encode(v, StandardCharsets.UTF_8).replace("+", "%20"));
            }
            return key;
        }
    }

    private final Dibs dibs;
    private final List<Rule> rules = new ArrayList<>();
    private boolean queue;
    private Duration window;
    private Duration waitTimeout;

    public DibsFilter(Dibs dibs, String... rules) { this(dibs, List.of(rules)); }

    public DibsFilter(Dibs dibs, List<String> rules) {
        this.dibs = dibs;
        for (String r : rules) this.rules.add(new Rule(r));
    }

    /** true: wait in line behind the current owner instead of answering 423. */
    public DibsFilter queue(boolean v) { queue = v; return this; }

    /** How long a silent hold lasts (renewed while the request runs). Default 30 s. */
    public DibsFilter window(Duration v) { window = v; return this; }

    /** With {@link #queue(boolean)}: give up waiting after this long (423). */
    public DibsFilter waitTimeout(Duration v) { waitTimeout = v; return this; }

    /** The key a request would hold, or null for a route that is not governed. */
    public String keyFor(String method, String path) {
        for (Rule r : rules) {
            String k = r.key(method, path);
            if (k != null) return k;
        }
        return null;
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
            reply(res, 400, 0, "{\"error\":\"bad_actor_kind\",\"code\":\"bad_actor_kind\",\"hint\":"
                    + quote("'" + kind + "' is not an actor kind; send X-Dibs-Actor-Kind as one of: "
                            + String.join(", ", Actor.KINDS) + ".") + "}");
            return;
        }
        String who = req.getRemoteUser() != null ? req.getRemoteUser() : req.getHeader("X-Dibs-Actor");
        HoldOptions o = HoldOptions.defaults().queue(queue).actor(new Actor(who == null ? "anonymous" : who, kind));
        if (window != null) o.window(window);
        if (waitTimeout != null) o.waitTimeout(waitTimeout);
        Lease lease;
        try {
            lease = dibs.hold(key, o);
        } catch (DibsException.Busy b) {
            long wait = Math.max(1, (b.expiresInMs + 999) / 1000);
            reply(res, 423, wait, "{\"error\":\"locked\",\"code\":\"locked\",\"key\":" + quote(key)
                    + ",\"owner\":" + (b.owner == null ? "null"
                            : "{\"id\":" + quote(b.owner.id) + ",\"kind\":" + quote(b.owner.kind) + "}")
                    + ",\"expires_in_ms\":" + b.expiresInMs + ",\"queue_depth\":" + b.queueDepth
                    + ",\"hint\":" + quote("another actor owns this record; retry after expires_in_ms, "
                            + "or install the filter with queue(true) to wait in line.") + "}");
            return;
        } catch (DibsException.WaitTimeout e) {
            reply(res, 423, 1, "{\"error\":\"wait_timeout\",\"code\":\"wait_timeout\",\"key\":" + quote(key)
                    + ",\"hint\":" + quote("the record stayed busy for the whole wait; retry shortly.") + "}");
            return;
        } catch (DibsException.Unavailable | DibsException.Protocol e) {
            reply(res, 503, 1, "{\"error\":\"dibs_unavailable\",\"code\":\"dibs_unavailable\",\"key\":" + quote(key)
                    + ",\"hint\":" + quote("the Dibs server cannot be reached, so this write is refused "
                            + "(fail closed); retry shortly.") + "}");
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

    private static void reply(HttpServletResponse res, int status, long retryAfterSeconds, String json)
            throws IOException {
        res.setStatus(status);
        res.setContentType("application/json");
        res.setCharacterEncoding("UTF-8");
        if (retryAfterSeconds > 0) res.setHeader("Retry-After", Long.toString(retryAfterSeconds));
        byte[] body = json.getBytes(StandardCharsets.UTF_8);
        res.setContentLength(body.length);
        res.getOutputStream().write(body);
    }

    private static String quote(String s) {
        StringBuilder b = new StringBuilder("\"");
        for (char c : s.toCharArray()) {
            if (c == '"' || c == '\\') b.append('\\').append(c);
            else if (c < 0x20) b.append(String.format("\\u%04x", (int) c));
            else b.append(c);
        }
        return b.append('"').toString();
    }
}
