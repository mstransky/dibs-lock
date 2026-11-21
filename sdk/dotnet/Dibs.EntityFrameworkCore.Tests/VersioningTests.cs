using Dibs.EntityFrameworkCore;
using Microsoft.Data.Sqlite;
using Microsoft.EntityFrameworkCore;

namespace Dibs.EntityFrameworkCore.Tests;

public class Order : IDibsRoot
{
    public int Id { get; set; }
    public string Title { get; set; } = "";
    public long DibsVersion { get; set; }
    public List<Line> Lines { get; set; } = [];
}

public class Line : IDibsChild
{
    public int Id { get; set; }
    public int OrderId { get; set; }
    public int Qty { get; set; }
    public Order? Order { get; set; }
    IDibsRoot? IDibsChild.DibsRoot => Order;
}

public class Orphan : IDibsChild
{
    public int Id { get; set; }
    IDibsRoot? IDibsChild.DibsRoot => null;
}

public class ShopContext(DbContextOptions<ShopContext> o) : DbContext(o)
{
    public DbSet<Order> Orders => Set<Order>();
    public DbSet<Line> Lines => Set<Line>();
    public DbSet<Orphan> Orphans => Set<Orphan>();
    protected override void OnModelCreating(ModelBuilder b) => b.UseDibsVersions();
}

public sealed class VersioningTests : IDisposable
{
    private readonly SqliteConnection _db = new("DataSource=:memory:");

    public VersioningTests()
    {
        _db.Open();
        using var c = Ctx(interceptor: false);
        c.Database.EnsureCreated();
        c.Orders.Add(new Order { Id = 1, Title = "o", Lines = { new Line { Id = 1, Qty = 1 }, new Line { Id = 2, Qty = 1 } } });
        c.SaveChanges();
    }

    public void Dispose() => _db.Dispose();

    private ShopContext Ctx(bool interceptor = true)
    {
        var b = new DbContextOptionsBuilder<ShopContext>().UseSqlite(_db);
        if (interceptor) b.AddDibsVersioning();
        return new ShopContext(b.Options);
    }

    private static Order Load(ShopContext c) => c.Orders.Include(o => o.Lines).Single(o => o.Id == 1);

    [Fact]
    public void A_child_only_edit_raises_the_root_version_so_a_stale_writer_fails()
    {
        using var alice = Ctx();
        using var bob = Ctx();
        var a = Load(alice);
        var b = Load(bob);

        a.Lines[0].Qty = 5;
        alice.SaveChanges();                       // root version 0 -> 1, though only a child changed
        Assert.Equal(1, a.DibsVersion);

        b.Lines[1].Qty = 9;                        // Bob read version 0
        Assert.Throws<DbUpdateConcurrencyException>(() => bob.SaveChanges());
    }

    [Fact]
    public void Without_the_interceptor_the_same_stale_child_write_goes_through_silently()
    {
        using var alice = Ctx(interceptor: false);
        using var bob = Ctx(interceptor: false);
        var a = Load(alice);
        var b = Load(bob);
        a.Lines[0].Qty = 5;
        alice.SaveChanges();
        b.Lines[1].Qty = 9;
        bob.SaveChanges();                         // the trap this package closes
        Assert.Equal(0, Load(Ctx(interceptor: false)).DibsVersion);
    }

    [Fact]
    public void Many_changes_in_one_save_raise_the_version_once()
    {
        using var c = Ctx();
        var o = Load(c);
        o.Title = "new";
        o.Lines[0].Qty = 2;
        o.Lines[1].Qty = 3;
        c.Lines.Add(new Line { Id = 3, Qty = 1, Order = o });
        c.SaveChanges();
        Assert.Equal(1, Load(Ctx()).DibsVersion);
    }

    [Fact]
    public void Removing_a_child_counts_as_a_change()
    {
        using var c = Ctx();
        var o = Load(c);
        c.Lines.Remove(o.Lines[0]);
        c.SaveChanges();
        Assert.Equal(1, Load(Ctx()).DibsVersion);
    }

    [Fact]
    public void A_save_that_changes_nothing_leaves_the_version_alone()
    {
        using var c = Ctx();
        Load(c);
        c.SaveChanges();
        Assert.Equal(0, Load(Ctx()).DibsVersion);
    }

    [Fact]
    public void ExpectDibsVersion_rejects_a_stale_if_match()
    {
        using (var first = Ctx())
        {
            var o = Load(first);
            o.Lines[0].Qty = 7;
            first.SaveChanges();                   // stored version is now 1
        }
        using var c = Ctx();
        var order = Load(c);
        c.ExpectDibsVersion(order, 0);             // the client still holds version 0
        order.Lines[1].Qty = 8;
        Assert.Throws<DbUpdateConcurrencyException>(() => c.SaveChanges());
    }

    [Fact]
    public void A_child_whose_root_is_not_loaded_is_reported_clearly()
    {
        using var c = Ctx();
        c.Orphans.Add(new Orphan { Id = 1 });
        var e = Assert.Throws<InvalidOperationException>(() => c.SaveChanges());
        Assert.Contains("root is not loaded", e.Message);
    }
}
