// Request for turn: a waiter asks the owner to go first; the owner declines, then accepts; an administrator steps in.
//
// No LLM and no real people: four clients play Ann (the owner), Ben and Cy (waiters) and an administrator. Needs a
// running `dibsd --dev --request-gap-ms 0` (the flag only lets the demo ask twice in a row; the default gap is 30 s).
//
//     dibsd --dev --listen 127.0.0.1:7878 --request-gap-ms 0 &
//     dotnet run
using System.Collections.Concurrent;
using Dibs;

var endpoint = Environment.GetEnvironmentVariable("DIBS_ENDPOINT") ?? "127.0.0.1:7878";
const string Key = "report/42";
const string Other = "report/43";

Task<DibsClient> Connect(string id) => DibsClient.ConnectAsync(new DibsClientOptions
{
    Endpoints = [endpoint],
    Actor = new DibsActor(id, "human"),
});

// A waiter's own token, which is what RequestTurnAsync needs: it comes from the queue.
static async Task<long> QueuedToken(IDibsClient c, string key, string actor)
{
    for (var i = 0; i < 50; i++)
    {
        foreach (var w in (await c.QueueAsync(key)).EnumerateArray())
            if (w.GetProperty("actor").GetString() == actor) return w.GetProperty("token").GetInt64();
        await Task.Delay(100);
    }
    throw new InvalidOperationException($"{actor} never showed up in the queue");
}

await using var ann = await Connect("ann");
await using var ben = await Connect("ben");
await using var cy = await Connect("cy");
await using var admin = await Connect("admin"); // with an auth file its secret needs +break

// 1. Ann holds the record and watches it, so her screen can show a request the moment it arrives.
var lease = await ann.HoldAsync(Key, new HoldOptions { Window = TimeSpan.FromSeconds(30) });
var seen = new ConcurrentQueue<DibsEvent>();
await using var watch = await ann.ObserveAsync(Key, null, e => { seen.Enqueue(e); return Task.CompletedTask; });
async Task<DibsEvent> Next(string name)
{
    for (var i = 0; i < 50; i++)
    {
        while (seen.TryDequeue(out var e)) if (e.Name == name) return e;
        await Task.Delay(100);
    }
    throw new TimeoutException($"timed out waiting for {name}");
}
Console.WriteLine($"ann holds {Key}");

// 2. Ben joins the line. He needs his own token, from the queue, to ask.
var benHold = ben.HoldAsync(Key, new HoldOptions { Window = TimeSpan.FromSeconds(30) });
var benToken = await QueuedToken(ann, Key, "ben");

// 3. Ben asks Ann for a turn. Nothing is taken from her: this is a message with a reason and a time.
await ben.RequestTurnAsync(Key, benToken, "release at five", TimeSpan.FromMinutes(10));
var asked = await Next("turn_requested");
Console.WriteLine($"ann's screen: ben asks for a turn ('{asked.Raw.GetProperty("request").GetProperty("reason").GetString()}')");

// 4. Ann is busy and says so. She keeps her lease and Ben keeps his place.
await ann.DeclineTurnAsync(Key, lease.Token, benToken, "after lunch");
var declined = await Next("turn_declined");
Console.WriteLine($"ben hears: declined ('{declined.Raw.GetProperty("note").GetString()}'); still queued, ann still owns it");
if (benHold.IsCompleted) throw new InvalidOperationException("ben must not own the key yet");

// 5. Later Ben asks again and Ann agrees. Accepting is the existing delegate: she is suspended, not expired.
await ben.RequestTurnAsync(Key, benToken, "release at five, really", TimeSpan.FromMinutes(10));
await Next("turn_requested");
await lease.DelegateAsync(benToken);
if (await Task.WhenAny(benHold, Task.Delay(5000)) != benHold) throw new TimeoutException("ben should own the key now");
Console.WriteLine("ann delegated; ben works and the key comes back to ann when he releases");

// 6. An administrator (needs +break) sees open requests anywhere and can end any hold, naming who goes next.
//    A separate key: Ann holds it, Ben and Cy queue, Cy asks, and the administrator puts Cy first.
await ann.HoldAsync(Other, new HoldOptions { Window = TimeSpan.FromSeconds(30) });
_ = ben.HoldAsync(Other, new HoldOptions { Window = TimeSpan.FromSeconds(30) });
await QueuedToken(ann, Other, "ben");
_ = cy.HoldAsync(Other, new HoldOptions { Window = TimeSpan.FromSeconds(30) });
var cyToken = await QueuedToken(ann, Other, "cy");
await cy.RequestTurnAsync(Other, cyToken, "on call tonight");
foreach (var r in await admin.RequestsAsync("report/"))
    Console.WriteLine($"admin sees: {r.Waiter} asks {r.Owner} for {r.Key}: '{r.Request.Reason}'");
await admin.BreakAsync(Other, cyToken); // the audit log names the administrator; the grant says why: admin
Console.WriteLine("admin broke the hold and named cy next; ann's old token no longer works");
