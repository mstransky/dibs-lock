Use Dibs, a lock and queue service, to coordinate the writers.
A Dibs server is already running at 127.0.0.1:__DIBS_PORT__ (read it from configuration, key `Dibs:Endpoint`).
The .NET SDK is at `__DIBS_SDK__`; add a ProjectReference to `Dibs.AspNetCore/Dibs.AspNetCore.csproj` there.
You have no other Dibs documentation. `dibs init` has already written the rules into `AGENTS.md`, `CLAUDE.md` and a skill under `.claude/skills/` in this directory: read those first.
The command line tool is `../dibs` (`../dibs.exe` on Windows): `../dibs scan .` lists the write paths and proposes keys, and `../dibs lint .` names every write route that is not safe yet. Run lint before you finish.
