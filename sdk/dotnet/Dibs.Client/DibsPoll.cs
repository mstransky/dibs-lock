using System.Text;
using System.Text.Json;

namespace Dibs;

/// <summary>The result of <see cref="DibsPolling.PollAsync"/>: the records that changed (null: it went idle) and the state to pass back.</summary>
public sealed record DibsPoll(IReadOnlyDictionary<string, JsonElement?> Changed, IReadOnlyDictionary<string, string> State);

public static class DibsPolling
{
    /// <summary>
    /// What changed since the last look, for a page that polls: <c>var r = await dibs.PollAsync(keys, last); last = r.State;</c>.
    /// <c>Changed</c> has the records whose owner, queue, viewers or version differ from <paramref name="last"/> (null: it went
    /// idle); the first call, with no <paramref name="last"/>, returns every record that is not idle.
    /// </summary>
    public static async Task<DibsPoll> PollAsync(this IDibsClient dibs, IEnumerable<string> keys,
        IReadOnlyDictionary<string, string>? last = null, CancellationToken ct = default)
    {
        var list = keys.ToList();
        var records = await dibs.StatusManyAsync(list, ct);
        var changed = new Dictionary<string, JsonElement?>();
        var state = new Dictionary<string, string>();
        foreach (var k in list)
        {
            JsonElement? rec = records.TryGetValue(k, out var r) && r.ValueKind == JsonValueKind.Object ? r : null;
            var fp = rec is null ? "" : Fingerprint(rec.Value);
            if (fp.Length > 0) state[k] = fp;
            var before = last != null && last.TryGetValue(k, out var b) ? b : "";
            if (fp != before) changed[k] = rec;
        }
        return new DibsPoll(changed, state);
    }

    /// <summary>Who owns, waits, views and the version, without the lease clocks that change on every renewal. Same text in every SDK.</summary>
    public static string Fingerprint(JsonElement rec)
    {
        string T(JsonElement c) => c.ValueKind == JsonValueKind.Object && c.TryGetProperty("token", out var t) ? t.ToString() : "-";
        string Ts(string name)
        {
            if (!rec.TryGetProperty(name, out var l) || l.ValueKind != JsonValueKind.Array) return "";
            return string.Join(",", l.EnumerateArray().Select(T));
        }
        string One(string name) => rec.TryGetProperty(name, out var c) ? T(c) : "-";
        var v = rec.TryGetProperty("version", out var ve) && ve.ValueKind != JsonValueKind.Null ? ve.ToString() : "-";
        return new StringBuilder().Append('o').Append(One("owner")).Append("|s").Append(One("suspended")).Append("|q").Append(Ts("queue"))
            .Append("|v").Append(v).Append("|w").Append(Ts("viewers")).ToString();
    }
}
