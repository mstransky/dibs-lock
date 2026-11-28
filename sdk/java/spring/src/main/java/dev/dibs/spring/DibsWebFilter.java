package dev.dibs.spring;

import dev.dibs.Actor;
import dev.dibs.Dibs;
import dev.dibs.DibsException;
import dev.dibs.Lease;
import java.nio.charset.StandardCharsets;
import java.security.Principal;
import java.time.Duration;
import java.util.List;
import org.springframework.http.HttpHeaders;
import org.springframework.http.HttpStatus;
import org.springframework.http.MediaType;
import org.springframework.http.server.reactive.ServerHttpResponse;
import org.springframework.web.server.ServerWebExchange;
import org.springframework.web.server.WebFilter;
import org.springframework.web.server.WebFilterChain;
import reactor.core.publisher.Mono;
import reactor.core.scheduler.Schedulers;

/**
 * {@link DibsFilter} for Spring WebFlux: the same rules, answers and options, without blocking an event-loop thread
 * (the hold and the release run on the elastic scheduler). The actor is the authenticated principal or the
 * {@code X-Dibs-Actor} header. The lease is in the exchange attribute {@link #LEASE_ATTRIBUTE}.
 *
 * <pre>{@code
 * new DibsWebFilter(dibs, "PUT /notes/{id} note/{id}")
 * }</pre>
 */
public class DibsWebFilter implements WebFilter {
    public static final String LEASE_ATTRIBUTE = DibsFilter.LEASE_ATTRIBUTE;

    private final Dibs dibs;
    private final Routes routes;

    public DibsWebFilter(Dibs dibs, String... rules) { this(dibs, List.of(rules)); }

    public DibsWebFilter(Dibs dibs, List<String> rules) {
        this.dibs = dibs;
        this.routes = new Routes(rules);
    }

    /** true: wait in line behind the current owner instead of answering 423. */
    public DibsWebFilter queue(boolean v) { routes.queue = v; return this; }

    /** How long a silent hold lasts (renewed while the request runs). Default 30 s. */
    public DibsWebFilter window(Duration v) { routes.window = v; return this; }

    /** With {@link #queue(boolean)}: give up waiting after this long (423). */
    public DibsWebFilter waitTimeout(Duration v) { routes.waitTimeout = v; return this; }

    /** The key a request would hold, or null for a route that is not governed. */
    public String keyFor(String method, String path) { return routes.keyFor(method, path); }

    @Override
    public Mono<Void> filter(ServerWebExchange exchange, WebFilterChain chain) {
        String path = exchange.getRequest().getPath().pathWithinApplication().value();
        String key = keyFor(exchange.getRequest().getMethodValue(), path);
        if (key == null) return chain.filter(exchange);
        String kind = exchange.getRequest().getHeaders().getFirst("X-Dibs-Actor-Kind");
        if (kind == null) kind = "human";
        if (!Actor.KINDS.contains(kind)) return refuse(exchange, Refusal.badKind(kind));
        String actorKind = kind;
        return exchange.getPrincipal().map(Principal::getName).defaultIfEmpty("").flatMap(name -> {
            String who = !name.isEmpty() ? name : exchange.getRequest().getHeaders().getFirst("X-Dibs-Actor");
            Actor actor = new Actor(who == null ? "anonymous" : who, actorKind);
            Mono<Lease> hold = Mono.fromCallable(() -> dibs.hold(key, routes.holdOptions(actor)))
                    .subscribeOn(Schedulers.boundedElastic())
                    .onErrorResume(DibsException.class, e -> {
                        Refusal r = Refusal.of(e, key);
                        return r == null ? Mono.error(e) : refuse(exchange, r).then(Mono.empty());
                    });
            return hold.flatMap(lease -> {
                exchange.getAttributes().put(LEASE_ATTRIBUTE, lease);
                return chain.filter(exchange).doFinally(signal -> Schedulers.boundedElastic().schedule(() -> {
                    try {
                        lease.close();
                    } catch (DibsException ignored) {
                        // it expires by itself
                    }
                }));
            });
        });
    }

    private static Mono<Void> refuse(ServerWebExchange exchange, Refusal r) {
        ServerHttpResponse res = exchange.getResponse();
        res.setStatusCode(HttpStatus.valueOf(r.status));
        res.getHeaders().setContentType(MediaType.APPLICATION_JSON);
        if (r.retryAfterSeconds > 0) res.getHeaders().set(HttpHeaders.RETRY_AFTER, Long.toString(r.retryAfterSeconds));
        byte[] body = r.json.getBytes(StandardCharsets.UTF_8);
        res.getHeaders().setContentLength(body.length);
        return res.writeWith(Mono.just(res.bufferFactory().wrap(body)));
    }
}
