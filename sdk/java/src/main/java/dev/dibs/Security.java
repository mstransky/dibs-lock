package dev.dibs;

import java.io.IOException;
import java.io.InputStream;
import java.nio.file.Files;
import java.nio.file.Path;
import java.security.GeneralSecurityException;
import java.security.KeyStore;
import java.security.cert.Certificate;
import java.security.cert.CertificateFactory;
import javax.net.ssl.SSLContext;
import javax.net.ssl.TrustManagerFactory;

/**
 * What a connection needs beyond an address: the secret from the server's {@code --auth-file} (sent as the first
 * request) and TLS. Immutable; each method returns a changed copy.
 *
 * <pre>{@code
 * Security s = Security.none().token("s3cret").trust(Path.of("ca.pem"));
 * Dibs dibs = Dibs.connect(new String[] {"db.internal:7878"}, actor, Duration.ofSeconds(30), Duration.ofSeconds(2), s);
 * }</pre>
 */
public final class Security {
    private final String token;
    private final SSLContext tls;

    private Security(String token, SSLContext tls) {
        this.token = token;
        this.tls = tls;
    }

    /** Plain TCP, no secret. */
    public static Security none() { return new Security(null, null); }

    /** {@code $DIBS_SECRET} for the secret and, when {@code $DIBS_TLS_CA} names a CA file, TLS trusting it. */
    public static Security fromEnv() {
        Security s = none();
        String t = System.getenv("DIBS_SECRET");
        if (t != null && !t.isEmpty()) s = s.token(t);
        String ca = System.getenv("DIBS_TLS_CA");
        if (ca != null && !ca.isEmpty()) s = s.trust(Path.of(ca));
        return s;
    }

    public Security token(String secret) { return new Security(secret, tls); }

    /** TLS with the JVM's default trust store. */
    public Security tls() {
        try {
            return new Security(token, SSLContext.getDefault());
        } catch (GeneralSecurityException e) {
            throw new DibsException("cannot set up TLS: " + e.getMessage(), e);
        }
    }

    /** TLS with your own context, e.g. one that also holds a client certificate. */
    public Security tls(SSLContext context) { return new Security(token, context); }

    /** TLS trusting only the CA certificate(s) in this PEM file. */
    public Security trust(Path caPem) {
        try (InputStream in = Files.newInputStream(caPem)) {
            KeyStore ks = KeyStore.getInstance(KeyStore.getDefaultType());
            ks.load(null, null);
            int i = 0;
            for (Certificate c : CertificateFactory.getInstance("X.509").generateCertificates(in)) ks.setCertificateEntry("ca" + i++, c);
            TrustManagerFactory tmf = TrustManagerFactory.getInstance(TrustManagerFactory.getDefaultAlgorithm());
            tmf.init(ks);
            SSLContext ctx = SSLContext.getInstance("TLS");
            ctx.init(null, tmf.getTrustManagers(), null);
            return new Security(token, ctx);
        } catch (IOException | GeneralSecurityException e) {
            throw new DibsException("cannot read the CA file " + caPem + ": " + e.getMessage(), e);
        }
    }

    String token() { return token; }

    SSLContext context() { return tls; }
}
