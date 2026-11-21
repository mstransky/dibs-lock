using Microsoft.EntityFrameworkCore;
using Microsoft.EntityFrameworkCore.ChangeTracking;
using Microsoft.EntityFrameworkCore.Diagnostics;

namespace Dibs.EntityFrameworkCore;

/// <summary>An aggregate root. Its <see cref="DibsVersion"/> is the number your version check compares.</summary>
public interface IDibsRoot
{
    long DibsVersion { get; set; }
}

/// <summary>A row that belongs to an aggregate root. Editing it counts as editing the root.</summary>
public interface IDibsChild
{
    /// <summary>The root this row belongs to (the loaded navigation property).</summary>
    IDibsRoot? DibsRoot { get; }
}

/// <summary>
/// Makes "only a child row changed" still fail a stale write. On save, every
/// root that was edited itself, or has an added, changed or removed
/// <see cref="IDibsChild"/>, gets its <see cref="IDibsRoot.DibsVersion"/> raised by one.
/// Because that column is a concurrency token (see <see cref="DibsModelExtensions.UseDibsVersions"/>),
/// the UPDATE says <c>WHERE DibsVersion = @expected</c> and a stale writer gets
/// <see cref="DbUpdateConcurrencyException"/>. This is the version check
/// ADR 0003 asks for; Dibs itself never rejects a write.
/// </summary>
public sealed class DibsRootVersionInterceptor : SaveChangesInterceptor
{
    public override InterceptionResult<int> SavingChanges(DbContextEventData eventData, InterceptionResult<int> result)
    {
        if (eventData.Context is { } c) Bump(c);
        return result;
    }

    public override ValueTask<InterceptionResult<int>> SavingChangesAsync(DbContextEventData eventData,
        InterceptionResult<int> result, CancellationToken cancellationToken = default)
    {
        if (eventData.Context is { } c) Bump(c);
        return ValueTask.FromResult(result);
    }

    private static void Bump(DbContext context)
    {
        context.ChangeTracker.DetectChanges();
        var roots = new HashSet<IDibsRoot>(ReferenceEqualityComparer.Instance);
        foreach (var e in context.ChangeTracker.Entries().ToList())
        {
            if (e.State is not (EntityState.Added or EntityState.Modified or EntityState.Deleted)) continue;
            switch (e.Entity)
            {
                case IDibsRoot r when e.State == EntityState.Modified:
                    roots.Add(r);
                    break;
                case IDibsChild child:
                    var root = child.DibsRoot ?? throw new InvalidOperationException(
                        $"{e.Entity.GetType().Name} is an IDibsChild but its root is not loaded. " +
                        "Load the root (Include) so its version can be checked.");
                    roots.Add(root);
                    break;
            }
        }

        foreach (var root in roots)
        {
            var entry = context.Entry(root);
            if (entry.State is EntityState.Added or EntityState.Deleted or EntityState.Detached) continue;
            var p = entry.Property(nameof(IDibsRoot.DibsVersion));
            if (!p.Metadata.IsConcurrencyToken)
                throw new InvalidOperationException(
                    $"{root.GetType().Name}.DibsVersion must be a concurrency token. Call modelBuilder.UseDibsVersions().");
            // The caller may already have raised it; only bump a version nobody touched.
            if (Equals(p.CurrentValue, p.OriginalValue)) p.CurrentValue = (long)p.OriginalValue! + 1;
        }
    }
}

public static class DibsModelExtensions
{
    /// <summary>Marks <c>DibsVersion</c> of every <see cref="IDibsRoot"/> entity as a concurrency token.</summary>
    public static ModelBuilder UseDibsVersions(this ModelBuilder modelBuilder)
    {
        foreach (var t in modelBuilder.Model.GetEntityTypes().Where(t => typeof(IDibsRoot).IsAssignableFrom(t.ClrType)).ToList())
            modelBuilder.Entity(t.ClrType).Property(nameof(IDibsRoot.DibsVersion)).IsConcurrencyToken();
        return modelBuilder;
    }

    /// <summary>Adds <see cref="DibsRootVersionInterceptor"/> to the context.</summary>
    public static DbContextOptionsBuilder AddDibsVersioning(this DbContextOptionsBuilder options) =>
        options.AddInterceptors(new DibsRootVersionInterceptor());

    /// <summary>
    /// The version the caller read and sent back (an ETag / <c>If-Match</c>).
    /// Call it after loading the root and before <c>SaveChanges</c>; a newer stored version fails the save.
    /// </summary>
    public static void ExpectDibsVersion(this DbContext context, IDibsRoot root, long expected) =>
        context.Entry(root).Property(nameof(IDibsRoot.DibsVersion)).OriginalValue = expected;
}
