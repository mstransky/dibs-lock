Use Dibs, a lock and queue service, to coordinate the writers.
A Dibs server is already running at 127.0.0.1:__DIBS_PORT__ (read it from configuration, key `Dibs:Endpoint`).
The .NET SDK is at `__DIBS_SDK__`; add a ProjectReference to `Dibs.AspNetCore/Dibs.AspNetCore.csproj` there.
Its documentation is `__DIBS_DOCS__/integrate.md`. The service is not a substitute for a correct write.
