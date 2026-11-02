namespace HelloDibs;

public sealed record Note(string Title, string Body, int Counter, int Version);

public sealed record NotePatch(string? Title, string? Body, int? Counter)
{
    public string[] Fields =>
        new[] { Title is null ? null : "title", Body is null ? null : "body", Counter is null ? null : "counter" }
            .OfType<string>().ToArray();
}

/// <summary>
/// The "database": one record. TryPut is the mandatory optimistic version check
/// (If-Match). Dibs never sees this class; correctness lives here.
/// </summary>
public sealed class NoteStore
{
    private readonly object _gate = new();
    private Note _note = new("Hello, Dibs", "Edit me. Only one of us at a time.", 0, 1);

    public Note Get() { lock (_gate) return _note; }

    /// <summary>Applies the patch only if <paramref name="expectedVersion"/> is current.</summary>
    public bool TryPut(int expectedVersion, NotePatch p, out Note current)
    {
        lock (_gate)
        {
            if (_note.Version != expectedVersion) { current = _note; return false; }
            _note = _note with
            {
                Title = p.Title ?? _note.Title,
                Body = p.Body ?? _note.Body,
                Counter = p.Counter ?? _note.Counter,
                Version = _note.Version + 1,
            };
            current = _note;
            return true;
        }
    }
}
