# Examples

Runnable examples, smallest first. Each one has its own README with the exact commands. Start the server first
(`dibsd`, see [deploy.md](../docs/deploy.md)); every example talks to it on `127.0.0.1:7878`.

| Example | Language | What it shows | Pick it when |
|---|---|---|---|
| [hello-dibs-dotnet](hello-dibs-dotnet/) | .NET | One page in three browser tabs: owner, queue, cut-in, expiry, delegation, viewers | You want to *see* every concept before writing code |
| [two-agents-python](two-agents-python/) | Python | Two simulated agents, one record, with and without Dibs; no LLM | You build with AI agents and want the point in a minute |
| [offline-reservation-python](offline-reservation-python/) | Python | Reserve a record, go offline, come back, extend and release while another caller queues (0.3) | You have work that outlasts a heartbeat |
| [transfer-python](transfer-python/) | Python | One task, several records: `guard_all` takes the set or nothing, and names who is in the way (0.6) | Your task touches more than one key |
| [request-turn-python](request-turn-python/) | Python | A waiter asks the owner for a turn; the owner declines, then accepts; an administrator lists requests and breaks a hold (0.4) | You build a UI where people or agents need a record urgently |
| [request-turn-typescript](request-turn-typescript/) | TypeScript | The same request-for-turn story in TypeScript (0.4) | You are on Node |
| [request-turn-dotnet](request-turn-dotnet/) | .NET | The same request-for-turn story in C# (0.4) | You are on .NET |
| [notes-api-dotnet](notes-api-dotnet/) | .NET (minimal API) | A notes service governed with one line per endpoint | You are on ASP.NET |
| [notes-api-spring](notes-api-spring/) | Java (Spring Boot, JPA) | The same service with a Spring guard and JPA version check | You are on Spring |
| [notes-sidecar-python](notes-sidecar-python/) | Python (standard library) | Dibs next to the API as a sidecar; one file of about 150 lines | You want the smallest readable example |
| [notes-sidecar-java](notes-sidecar-java/) | Java 11 (no dependencies) | The same HTTP API; the React screen works unchanged | You are on plain Java |
| [notes-sidecar-react-ts](notes-sidecar-react-ts/) | Node, React | API, React screen and `dibsd` on one server, with end-to-end tests | You want a front end with live "who is editing" |

The sidecar examples share one HTTP API, so the React screen in `notes-sidecar-react-ts/web` works against all three
back ends. In every example your database's version check stays in charge of correctness
([ADR 0003](../docs/decisions/0003-report-not-gatekeep.md)); Dibs only orders the work.

Agents: [docs/for-agents.md](../docs/for-agents.md). New to Dibs? Read [docs/how-dibs-works.html](../docs/how-dibs-works.html) first, then try `hello-dibs-dotnet`.
