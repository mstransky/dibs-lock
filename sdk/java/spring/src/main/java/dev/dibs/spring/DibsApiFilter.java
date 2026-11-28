package dev.dibs.spring;

import dev.dibs.Actor;
import dev.dibs.DibsApi;
import dev.dibs.Json;
import java.io.IOException;
import java.io.PrintWriter;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import javax.servlet.FilterChain;
import javax.servlet.ServletException;
import javax.servlet.http.HttpServletRequest;
import javax.servlet.http.HttpServletResponse;
import org.springframework.web.filter.OncePerRequestFilter;

/**
 * Serves the Dibs client as an HTTP API under a prefix (default {@code /dibs}); see {@link DibsApi}. Off unless you add
 * it (or set {@code dibs.expose=read|all}). Put your own authentication in front: the actor is the authenticated user
 * ({@code getRemoteUser()}) or the {@code X-Dibs-Actor} header, and {@code X-Dibs-Actor-Kind} says human, agent, job...
 */
public final class DibsApiFilter extends OncePerRequestFilter {
    private final DibsApi api;
    private final String prefix;

    public DibsApiFilter(DibsApi api) { this(api, "/dibs"); }

    public DibsApiFilter(DibsApi api, String prefix) {
        this.api = api;
        this.prefix = prefix.endsWith("/") ? prefix.substring(0, prefix.length() - 1) : prefix;
    }

    @Override
    protected void doFilterInternal(HttpServletRequest req, HttpServletResponse res, FilterChain chain)
            throws ServletException, IOException {
        String path = req.getRequestURI().substring(req.getContextPath().length());
        if (!path.startsWith(prefix + "/") || !DibsApi.isRoute(path.substring(prefix.length()))) {
            chain.doFilter(req, res);
            return;
        }
        String kind = req.getHeader("X-Dibs-Actor-Kind");
        if (kind == null) kind = "human";
        if (!Actor.KINDS.contains(kind)) {
            write(res, 400, Map.of("error", "bad_actor_kind", "code", "bad_actor_kind",
                    "hint", "send X-Dibs-Actor-Kind as one of: " + String.join(", ", Actor.KINDS) + "."), null);
            return;
        }
        String who = req.getRemoteUser() != null ? req.getRemoteUser() : req.getHeader("X-Dibs-Actor");
        Actor actor = new Actor(who == null ? "anonymous" : who, kind);

        String body = null;
        if (!req.getMethod().equals("GET") && !req.getMethod().equals("DELETE")) {
            body = new String(req.getInputStream().readAllBytes(), StandardCharsets.UTF_8);
        }
        DibsApi.Reply r = api.handle(req.getMethod(), path.substring(prefix.length()), query(req), body, actor);
        if (r.stream != null) {
            stream(res, r);
            return;
        }
        write(res, r.status, r.body, r.headers);
    }

    private static Map<String, List<String>> query(HttpServletRequest req) {
        Map<String, List<String>> q = new LinkedHashMap<>();
        for (Map.Entry<String, String[]> e : req.getParameterMap().entrySet()) q.put(e.getKey(), List.of(e.getValue()));
        return q;
    }

    private static void write(HttpServletResponse res, int status, Map<String, Object> body, Map<String, String> headers)
            throws IOException {
        res.setStatus(status);
        if (headers != null) headers.forEach(res::setHeader);
        res.setContentType("application/json");
        res.setCharacterEncoding("UTF-8");
        res.getWriter().write(Json.write(body));
    }

    private static void stream(HttpServletResponse res, DibsApi.Reply r) throws IOException {
        res.setStatus(200);
        res.setContentType("text/event-stream");
        res.setCharacterEncoding("UTF-8");
        res.setHeader("Cache-Control", "no-cache");
        res.setHeader("X-Accel-Buffering", "no");
        PrintWriter w = res.getWriter();
        boolean[] open = {true};
        r.stream.accept(new DibsApi.Sink() {
            @Override public synchronized boolean emit(String event, Object data) {
                if (!open[0]) return false;
                w.write("event: " + event + "\ndata: " + Json.write(data) + "\n\n");
                w.flush();
                if (w.checkError()) open[0] = false;
                return open[0];
            }

            @Override public boolean isOpen() {
                synchronized (this) {
                    if (open[0]) {
                        w.write(": keep-alive\n\n"); // a write is how a closed browser tab is noticed
                        w.flush();
                        if (w.checkError()) open[0] = false;
                    }
                    return open[0];
                }
            }
        });
    }
}
