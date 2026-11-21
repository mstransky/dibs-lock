# Dibs .NET client

`net8.0`, BCL only (`System.Text.Json`). Two calls matter: `HoldAsync` and `ObserveAsync`.

```csharp
using Dibs;

await using var dibs = await DibsClient.ConnectAsync("127.0.0.1:7878");

// hold: wait in the FIFO queue, auto-renew, release (with the reported change) on dispose
await using (var lease = await dibs.HoldAsync("order/42",
    new HoldOptions { Window = TimeSpan.FromSeconds(30), OnQueued = n => Console.WriteLine($"queued #{n}") }, ct))
{
    // lease.Token is a fencing token; lease.Lost fires if the lease ends or expires.
    var version = await SaveAsync(lease.Token, lease.Lost);   // your write, with your own version check
    lease.Report(version.ToString(), "title", "body");
}

// observe: read presence + change events; resumes after a reconnect
await using var sub = await dibs.ObserveAsync("order/42", ["title"],
    async e => Console.WriteLine($"{e.Name} {e.Change?.Version}"), onGap: () => ReloadAsync());
```

Also: `HoldAsync(key, opts, async lease => {...}, ct)`, `StatusAsync`, `StatusManyAsync`,
`OutcomeAsync`. Errors: `DibsUnavailableException` (fail closed), `DibsWaitTimeoutException`,
`DibsProtocolException.Code`. `DibsConnection` is the thin wire client underneath.

Try mode: `new HoldOptions { Queue = false }` throws `DibsBusyException` (owner, `ExpiresInMs`,
`QueueDepth`) instead of joining the queue.

**Web apps:** `Dibs.AspNetCore` (`dibs-lock-aspnetcore`) wraps all of this as `AddDibs` plus
`.WithDibs("note/{id}")` per endpoint; see [docs/integrate.md](../../docs/integrate.md) section A and
[examples/notes-api](../../examples/notes-api/).

Tests: `cargo build -p dibsd`, then `dotnet test Dibs.Client.Tests` (starts a private copy of `target/debug/dibsd`).
