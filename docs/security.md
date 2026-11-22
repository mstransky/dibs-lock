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
| Client (`--listen`, 7878) | Your backend, jobs and agents | `--auth-file`: a secret per client, bound to a name and to key prefixes. No encryption yet |
| Peer (cluster node address in `--peers`) | The other Dibs nodes only | `--peer-secret-file`: a shared secret as the first line of every connection. No encryption yet |
| Admin (`--admin-listen`, 9090) | Your monitoring | None. Plain HTTP, read-only, off unless asked. Bind it to loopback or a management network |
| Snapshot directory (`--data`) | The `dibsd` user | File permissions. Snapshots hold keys, actor ids and `intent` text, not record data |

Until TLS is in, put the client and peer ports on a private network or behind a tunnel: a secret sent in clear text can
be read by anyone on the path.

## Setting up client credentials

```text
# auth.txt, one line per client: SECRET NAME [KEY-PREFIX ...]
9f2c1d7e4b8a6035c1e2f4a7   backend
0b6e8a3d5c7f19246e8d0a2b   etl      import/ report/
```

```sh
dibsd --listen 0.0.0.0:7878 --data /var/lib/dibs --auth-file /etc/dibs/auth.txt
```

- Secrets are at least 16 characters; generate them (`openssl rand -hex 24`). The file is read at startup, so a change
  needs a restart. Give it mode 0600 and the `dibsd` user as owner.
- A client sends `{"op":"auth","token":SECRET}` first. The SDKs and the CLI do not send it yet; until they do, use a client that writes the line itself.
- The name limits `actor.id`: `etl` may act as `etl` or `etl/job-7`, never as `backend`. This stops one client posing as
  another in the audit log and in `bypassed_by`.
- Prefixes limit keys: `etl` above can use `import/1` but gets `forbidden` for `orders/1`, in `status_many` too.
- A rotated secret is a new line next to the old one; remove the old line at the next restart once clients have moved.

For a cluster, every node needs the same `--auth-file` (a client may reconnect to any node) and the same
`--peer-secret-file`.

## Threat model

| Threat | What happens | Status |
|---|---|---|
| Unauthenticated client | Every op but `ping` returns `unauthorized` | Tested (`crates/dibsd/tests/auth.rs`) |
| Guessing a secret | Compared in constant time over all entries; each miss is counted in `dibs_auth_failures_total`. No lockout or delay yet, so use long random secrets and alert on the counter | **Accepted risk** until rate limits exist |
| Client acts as another | `forbidden` for an `actor.id` outside its name | Tested |
| Client touches other keys | `forbidden` outside its prefixes | Tested |
| Client uses another client's token number | Tokens are small increasing integers. Another client with access to the same keys can `release` or `renew` with a guessed token. The version check still protects the data, and the audit log shows who sent it | **Accepted risk** (ADR 0003); bind tokens to the connection's name if this matters to you |
| `outcome` reads a result by idempotency key | Not limited by prefix. Keys are your choice: make them unguessable (a UUID) | **Accepted risk** |
| Flooding: huge lines, many keys, a client that stops reading, idle connections | Limits close or refuse them | Tested (`limits.rs`). Open: a cap on connections and a request rate |
| Rogue peer | Without the secret the connection is closed before any Raft message is read | Tested (`crates/dibs-raft/tests/tcp.rs`) |
| Someone on the network path | Can read secrets and traffic, and can replay a session | **Open**: TLS |
| Stolen disk or snapshot | Shows keys, actor ids and intent text | **Accepted risk**: use disk encryption; Dibs holds no record data |
| Admin port | Shows keys and who holds them (`/debug/keys`) | Do not expose it; no auth on it |
| Audit log | Lists actors and keys | Written where you point it; protect that file |
