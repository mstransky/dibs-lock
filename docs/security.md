# Security

What Dibs protects, what it leaves to you, and how to run it so only the right clients get in.

## What Dibs is trusted with

Dibs never guards data (ADR 0003): the caller's version check stays mandatory. So the worst a client of Dibs can do is
**disturb coordination**: take a key so others wait, release or end a claim that is not theirs, or flood the server.
It cannot read or change the records themselves, because Dibs does not hold them. This is why authentication here is
small and why the limits in [protocol.md](protocol.md#limits) matter as much as the credentials.

## Who can reach what

| Port | Who should reach it | Protection today |
|---|---|---|
| Client (`--listen`, 7878) | Your backend, jobs and agents | `--tls-cert`/`--tls-key` (and `--tls-client-ca` for client certificates); `--auth-file`: a secret per client, bound to a name and to key prefixes |
| Peer (cluster node address in `--peers`) | The other Dibs nodes only | `--peer-tls-*`: mutual TLS between nodes; `--peer-secret-file`: a shared secret as the first line of every connection |
| Admin (`--admin-listen`, 9090) | Your monitoring | None. Plain HTTP, read-only, off unless asked. Bind it to loopback or a management network |
| Snapshot directory (`--data`) | The `dibsd` user | File permissions. Snapshots hold keys, actor ids and `intent` text, not record data |

Without TLS a secret travels in clear text and can be read by anyone on the path, so use TLS on any network you do not
control, and keep the peer port on a private network either way.

## Clients

| Client | Secret | TLS |
|---|---|---|
| CLI (`dibs`) | `--secret-file FILE` or `$DIBS_SECRET` | `--tls-ca FILE` or `$DIBS_TLS_CA`; `--tls-cert` and `--tls-key` for a client certificate |
| Python | `token=` or `$DIBS_SECRET` | `tls=` (`True`, a CA file or an `ssl.SSLContext`) or `$DIBS_TLS_CA` |
| TypeScript | `token` or `$DIBS_SECRET` | `tls` (`true` or Node TLS options) or `$DIBS_TLS_CA` |
| Java | `Security.token(...)` or `$DIBS_SECRET` | `Security.trust(path)`, `.tls()`, `.tls(context)` or `$DIBS_TLS_CA` |
| .NET | `DibsClientOptions.Token` or `$DIBS_SECRET` | `DibsClientOptions.Tls` or `$DIBS_TLS_CA` |

The environment variable is `DIBS_SECRET`, not `DIBS_TOKEN`: `dibs acquire --hold` gives its child `DIBS_TOKEN` as the
fencing token, and it also passes on `DIBS_SECRET` and `DIBS_TLS_CA` so an SDK in the child connects the same way.
Prefer a file or the environment to a command-line secret, which other users can see in the process list; the CLI has
no `--secret` flag for that reason. Every client checks the server's certificate and its name against the CA you give.

## Setting up TLS

```sh
dibsd --listen 0.0.0.0:7878 --data /var/lib/dibs --auth-file /etc/dibs/auth.txt \
      --tls-cert /etc/dibs/server.pem --tls-key /etc/dibs/server.key
```

- PEM files; the certificate may be a chain, leaf first. Clients check it against their trusted CA and the host name
  they connect to, as with any TLS server. The key file should be readable only by the `dibsd` user.
- Renewing: replace the files. `dibsd` checks them every `--tls-reload-secs` (default 30; 0 turns it off) and on `SIGHUP`
  (Unix), and new connections, from clients and between nodes, use the new certificate. Connections already open keep
  the old one until they close. Write the key and certificate as a pair; if the files do not match for a moment (one is
  replaced before the other) the reload fails, the old certificate stays and the next change retries. Failures are
  logged and counted in `dibs_tls_reload_failures_total`, so alert on it. A bad file at startup still stops the server.
- `--tls-client-ca` turns on mutual TLS for clients: a client without a certificate from that CA is refused in the
  handshake. It can be combined with `--auth-file` (the certificate lets the connection in, the secret says who it
  is).
- Cluster: give every node `--peer-tls-cert`, `--peer-tls-key` and `--peer-tls-ca`. Use a private CA for the nodes. The
  node certificate needs both server and client use and the host or IP from `--peers` as a name; the test suite in
  `crates/dibsd/tests/tls.rs` shows one. A node whose certificate comes from another CA is not part of the cluster.
- TLS runs on `rustls` with the `ring` provider; there are no options for older protocol versions or ciphers.

## Setting up client credentials

```text
# auth.txt, one line per client: SECRET NAME [+reserve] [+break] [KEY-PREFIX ...]
9f2c1d7e4b8a6035c1e2f4a7   backend
0b6e8a3d5c7f19246e8d0a2b   etl      import/ report/
```

```sh
dibsd --listen 0.0.0.0:7878 --data /var/lib/dibs --auth-file /etc/dibs/auth.txt
```

- Secrets are at least 16 characters; generate them (`openssl rand -hex 24`). The file is read at startup, so a change
  needs a restart. Give it mode 0600 and the `dibsd` user as owner.
- A client sends `{"op":"auth","token":SECRET}` first. All four SDKs and the CLI send it for you and speak TLS; see "Clients" below.
- The name limits `actor.id`: `etl` may act as `etl` or `etl/job-7`, never as `backend`. This stops one client posing as
  another in the audit log and in `bypassed_by`.
- A `token` in `renew`, `release`, `leave` or `delegate` must belong to an actor under the name (the same rule), else
  `forbidden`. A token that is not on the key (ended, never issued) is answered by the engine as usual.
- Prefixes limit keys: `etl` above can use `import/1` but gets `forbidden` for `orders/1`, in `status_many` too.
- `set_policy` names a range of keys by `prefix`, so the same rule applies to it: `etl` may set a policy for `import/` or
  `import/reports/` but gets `forbidden` for `orders/`, for `imp` (it would reach `important/...`) and for the empty
  prefix. A credential without prefixes may set any.
- A rotated secret is a new line next to the old one; remove the old line at the next restart once clients have moved.

For a cluster, every node needs the same `--auth-file` (a client may reconnect to any node) and the same
`--peer-secret-file`.

## Dependencies and `unsafe`

Every crate of Dibs has `#![forbid(unsafe_code)]`: the compiler refuses `unsafe` in our code, so there are no reviewed
spots to keep up. (Dependencies such as `rustls`, `ring` and `tokio` use `unsafe` themselves.) `deny.toml` is the
dependency policy, run by `cargo deny check` (the scheduled `deny` job, next to `audit`): licences must be permissive
(Apache-2.0, MIT, ISC, BSD-3-Clause, Unicode-3.0, Unlicense), every crate must come from crates.io, and no dependency may
have a known advisory or be yanked. Two copies of a crate only warn.

## Threat model

| Threat | What happens | Status |
|---|---|---|
| Unauthenticated client | Every op but `ping` returns `unauthorized` | Tested (`crates/dibsd/tests/auth.rs`) |
| Guessing a secret | Compared in constant time over all entries; each miss is counted in `dibs_auth_failures_total`. No lockout or delay yet, so use long random secrets and alert on the counter | **Accepted risk**: `--max-requests-per-sec` slows guessing on one connection, `--max-connections-per-ip` bounds the connections one address can use, but there is no lockout |
| Client acts as another | `forbidden` for an `actor.id` outside its name | Tested |
| Client touches other keys | `forbidden` outside its prefixes | Tested |
| Client uses another client's token number | Tokens are small increasing integers. With `--auth-file`, `renew`, `release`, `leave`, `delegate`, `decline_turn`, `reserve` and `extend` are refused (`forbidden`) when the token on that key was issued to an actor outside the caller's name; a token that is not on the key goes to the engine as before. `reprioritize` and `request_turn` are open to anyone by design (a request takes nothing: the owner answers it). Without `--auth-file` there is no name to bind to | **Mitigated** with `--auth-file`; the version check still protects the data either way (ADR 0003) |
| A reader sees the owner's token | `status` and `/debug/keys` list `owner.token`, and the token is also what `renew`, `release` and `extend` take. With `--auth-file` those ops are refused (`forbidden`) unless the caller's name matches the actor the token was issued to, so a reader under another name cannot end the hold. Without `--auth-file` anyone who can reach the port can already do anything, so a reader is trusted by definition. A separate secret from the fencing number is not built | **Accepted risk**: use `--auth-file` whenever readers are not the holders |
| Several instances of one application | The binding is to the credential's name (the actor id prefix), not to a connection. Instances that share one credential, or use credentials with the same name, may renew, release and extend each other's tokens from any connection; that is what lets a restarted or load-balanced backend keep a hold | By design; give each application its own name |
| `outcome` reads a result by idempotency key | Not limited by prefix. Keys are your choice: make them unguessable (a UUID) | **Accepted risk** |
| A release reuses another client's idempotency key | The first outcome for a key stands until it expires (`outcome_ttl_ms`); a later release with the same key does not replace it. The version bump and `changed` event of a release with a token that is not on the key stay as design rule 3 says | Tested (`crates/dibs-core/src/tests.rs`) |
| A `+break` holder ends someone's lease | `break` and `requests` need the `+break` capability and a prefix that covers the key; the audit log names who broke it (`broken` line). Dibs never breaks on its own | **By design**: give `+break` only to administrators |
| Client sets a policy for other tenants' keys | `set_policy` is refused (`forbidden`) unless its prefix lies inside the caller's prefixes | Tested (`crates/dibsd/tests/auth.rs`) |
| Flooding: huge lines, a client that stops reading, connections that say nothing | Limits close or refuse them | Tested (`limits.rs`): `--max-connections` (default 10000), `--first-request-timeout-ms` (default 15000: a connection that sends nothing, or with `--auth-file` never authenticates, is closed), `--max-connections-per-ip` and `--max-requests-per-sec` (both off until you set them: they depend on whether clients share an address). `--idle-timeout-ms` is off by default because a `watch` is legitimately quiet; without `--auth-file` a client that sends one `ping` is past the first-request deadline, so set it too if you cannot trust the network |
| Memory growth: very long keys or lists, millions of keys, viewers or outcomes | Size and count caps refuse the request with `limit_exceeded` before anything is created: `--max-key-bytes` (1024), `--max-list-entries` (64), `--max-viewers` (1024 per key), `--max-records` and `--max-outcomes` (10 million each, about 1 KB per record). The ceilings are generous: lower them to your RAM | Tested (`crates/dibs-core/src/tests.rs`, `limits.rs`) |
| Rogue peer | Without the secret (or, with `--peer-tls-*`, a certificate from the node CA) the connection is closed before any Raft message is read | Tested (`crates/dibs-raft/tests/tcp.rs`, `crates/dibsd/tests/tls.rs`) |
| Someone on the network path | Without TLS: can read secrets and traffic. With TLS: cannot | Tested (`tls.rs`); on by flag, not by default |
| A server that is not Dibs | A client that checks the certificate refuses it | Depends on the client doing the check |
| Stolen disk or snapshot | Shows keys, actor ids and intent text | **Accepted risk**: use disk encryption; Dibs holds no record data |
| Admin port | Shows keys and who holds them (`/debug/keys`) | Do not expose it; no auth on it |
| Audit log | Lists actors and keys | Written where you point it; protect that file |
