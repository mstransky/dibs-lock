package dev.dibs.spring;

import dev.dibs.Actor;
import dev.dibs.HoldOptions;
import java.net.URLDecoder;
import java.net.URLEncoder;
import java.nio.charset.StandardCharsets;
import java.time.Duration;
import java.util.ArrayList;
import java.util.List;
import java.util.regex.Matcher;
import java.util.regex.Pattern;

/** The governed routes and hold settings, shared by the servlet filter and the WebFlux filter (no web types here). */
final class Routes {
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

    private final List<Rule> rules = new ArrayList<>();
    boolean queue;
    Duration window;
    Duration waitTimeout;

    Routes(List<String> rules) {
        for (String r : rules) this.rules.add(new Rule(r));
    }

    String keyFor(String method, String path) {
        for (Rule r : rules) {
            String k = r.key(method, path);
            if (k != null) return k;
        }
        return null;
    }

    HoldOptions holdOptions(Actor actor) {
        HoldOptions o = HoldOptions.defaults().queue(queue).actor(actor);
        if (window != null) o.window(window);
        if (waitTimeout != null) o.waitTimeout(waitTimeout);
        return o;
    }
}
