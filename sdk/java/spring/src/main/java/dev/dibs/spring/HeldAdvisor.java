package dev.dibs.spring;

import dev.dibs.Dibs;
import dev.dibs.HoldOptions;
import dev.dibs.Lease;
import java.lang.reflect.Method;
import java.net.URLEncoder;
import java.nio.charset.StandardCharsets;
import java.time.Duration;
import java.util.regex.Matcher;
import java.util.regex.Pattern;
import org.aopalliance.aop.Advice;
import org.aopalliance.intercept.MethodInterceptor;
import org.aopalliance.intercept.MethodInvocation;
import org.springframework.aop.Pointcut;
import org.springframework.aop.support.AbstractPointcutAdvisor;
import org.springframework.aop.support.annotation.AnnotationMatchingPointcut;
import org.springframework.beans.BeanWrapperImpl;
import org.springframework.core.DefaultParameterNameDiscoverer;
import org.springframework.core.ParameterNameDiscoverer;
import org.springframework.core.annotation.AnnotatedElementUtils;

/** Makes {@link Held} work: a Spring AOP advisor (no AspectJ needed). */
public class HeldAdvisor extends AbstractPointcutAdvisor {
    private static final Pattern PLACEHOLDER = Pattern.compile("\\{([^{}]+)}");

    private final Pointcut pointcut = new AnnotationMatchingPointcut(null, Held.class, true);
    private final Advice advice;

    public HeldAdvisor(Dibs dibs) { this.advice = new Interceptor(dibs); }

    @Override public Pointcut getPointcut() { return pointcut; }
    @Override public Advice getAdvice() { return advice; }

    /** The key a call would hold: {@code template} filled from the method's arguments. */
    static String key(String template, Method method, Object[] args, ParameterNameDiscoverer names) {
        String[] pn = names.getParameterNames(method);
        Matcher m = PLACEHOLDER.matcher(template);
        StringBuilder out = new StringBuilder();
        while (m.find()) {
            String expr = m.group(1);
            String head = expr.contains(".") ? expr.substring(0, expr.indexOf('.')) : expr;
            String rest = expr.contains(".") ? expr.substring(expr.indexOf('.') + 1) : null;
            int at = -1;
            if (head.matches("\\d+")) at = Integer.parseInt(head);
            else if (pn != null) for (int i = 0; i < pn.length; i++) if (pn[i].equals(head)) at = i;
            if (at < 0 || at >= args.length) {
                throw new IllegalStateException("@Held(\"" + template + "\") on " + method.getName() + ": no parameter '"
                        + head + "' (compile with -parameters, or use {0}, {1}...)");
            }
            Object v = args[at];
            if (rest != null && v != null) v = new BeanWrapperImpl(v).getPropertyValue(rest);
            if (v == null) throw new IllegalArgumentException("@Held(\"" + template + "\"): '" + expr + "' is null");
            m.appendReplacement(out, Matcher.quoteReplacement(
                    URLEncoder.encode(String.valueOf(v), StandardCharsets.UTF_8).replace("+", "%20")));
        }
        m.appendTail(out);
        return out.toString();
    }

    private static final class Interceptor implements MethodInterceptor {
        private final Dibs dibs;
        private final ParameterNameDiscoverer names = new DefaultParameterNameDiscoverer();

        Interceptor(Dibs dibs) { this.dibs = dibs; }

        @Override
        public Object invoke(MethodInvocation call) throws Throwable {
            Held held = AnnotatedElementUtils.findMergedAnnotation(call.getMethod(), Held.class);
            String key = key(held.value(), call.getMethod(), call.getArguments(), names);
            HoldOptions o = HoldOptions.defaults().queue(held.queue()).urgency(held.urgency());
            if (held.waitTimeoutSeconds() > 0) o.waitTimeout(Duration.ofSeconds(held.waitTimeoutSeconds()));
            Lease lease = dibs.hold(key, o);
            Lease outer = HeldLease.swap(lease);
            try {
                return call.proceed();
            } finally {
                HeldLease.swap(outer);
                lease.close();
            }
        }
    }
}
