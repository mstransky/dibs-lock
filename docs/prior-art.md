# Prior art (surveyed 2026-10)

Question: does a standalone component already combine per-record ownership
leases, a FIFO waiter queue, push to waiters, short-job cut-in, one model for
humans and AI agents, and HA? **No** — pieces exist, the combination doesn't.

| Project | Covers | Missing |
|---|---|---|
| [Apache Curator InterProcessMutex](https://curator.apache.org/apidocs/org/apache/curator/framework/recipes/locks/InterProcessMutex.html) (ZooKeeper) | fair FIFO via ephemeral sequential nodes, session lease, HA | presence UX, cut-in, actor model; ZooKeeper ops weight |
| etcd `concurrency` mutex | lease, revision as fencing token, HA | same as above |
| [Ably Spaces locks](https://ably.com/docs/spaces/locking) | locks tied to member presence, auto-release on disconnect | no queue (`101003 lock already held`), SaaS |
| [Directus collaborative editing](https://directus.io/docs/guides/content/collaborative-editing/usage) | field-level locks, avatars, Redis for multi-instance | embedded in Directus |
| [Payload document locking](https://payloadcms.com/docs/admin/locked-documents) | lock with inactivity timeout | embedded; API ignores locks by default |
| [WordPress post locking](https://developer.wordpress.org/reference/functions/wp_refresh_post_lock) | heartbeat lock + takeover | embedded; known backgrounded-tab lock loss |
| [LockServiceCentral](https://github.com/UnitVectorY-Labs/LockServiceCentral) | REST lease acquire/renew/release, pluggable backends | no queue, no push |
| [RDLM](https://github.com/thefab/restful-distributed-lock-manager/) | REST lock with blocking wait | single process, no push |
| [agenthub](https://github.com/aiden-guan/agenthub), [Airlock](https://glama.ai/mcp/servers/adamorad/airlock) | FIFO leases / presence for AI coding agents over MCP | agents only, no version-check model, no HA (unverified depth) |
| SAP enqueue server + ERS | logical lock server separate from DB, replicated for HA | proprietary |
| PLM check-out/reserve (Teamcenter, Windchill, Aras) | reservation queue, priority on release | proprietary, embedded |

Lessons taken: version cascade to the aggregate root is never free in ORMs;
crashed sessions must self-heal (ack-on-grant, lease expiry); a central
registry must be HA, not fail-open (SAP's ERS bet).
