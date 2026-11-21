using System.Collections.Immutable;
using Dibs.Analyzers;
using Microsoft.CodeAnalysis;
using Microsoft.CodeAnalysis.CSharp;
using Microsoft.CodeAnalysis.Diagnostics;

namespace Dibs.Analyzers.Tests;

public class AnalyzerTests
{
    private static readonly MetadataReference[] Refs = AppContext.GetData("TRUSTED_PLATFORM_ASSEMBLIES") is string tpa
        ? tpa.Split(Path.PathSeparator).Where(File.Exists).Select(p => (MetadataReference)MetadataReference.CreateFromFile(p)).ToArray()
        : [];

    private static async Task<string[]> Run(string body)
    {
        var src = """
            using System.Threading.Tasks;
            using Microsoft.AspNetCore.Builder;
            using Microsoft.AspNetCore.Http;
            using Dibs;
            using Dibs.AspNetCore;
            class P
            {
                static async Task Main(WebApplication app, DibsClient dibs)
                {
            """ + body + """

                }
                static IResult Save(HttpContext h) => Results.Ok(h.Request.Headers.IfMatch.ToString());
                static IResult SaveBlind(HttpContext h) => Results.Ok();
                public class Rec { public int Version; }
            }
            """;
        var comp = CSharpCompilation.Create("t", [CSharpSyntaxTree.ParseText(src)], Refs,
            new CSharpCompilationOptions(OutputKind.DynamicallyLinkedLibrary));
        var diags = await comp.WithAnalyzers([new DibsAnalyzer()]).GetAnalyzerDiagnosticsAsync();
        return diags.Select(d => d.Id).OrderBy(x => x).ToArray();
    }

    [Fact]
    public async Task A_write_endpoint_without_WithDibs_is_flagged_with_the_fix_in_the_message()
    {
        Assert.Equal(["DIBS001"], await Run("""app.MapPut("/n/{id}", (HttpContext h) => Results.Ok(h.Request.Headers.IfMatch.ToString()));"""));
        var d = DibsAnalyzer.MissingHold;
        Assert.Contains(".WithDibs(", d.MessageFormat.ToString());
        Assert.Contains("integrate.md", d.HelpLinkUri);
    }

    [Fact]
    public async Task All_write_verbs_count_and_reads_do_not()
    {
        Assert.Equal(["DIBS001", "DIBS001", "DIBS001", "DIBS001"], await Run("""
            app.MapPut("/a", () => 1); app.MapPost("/a", () => 1);
            app.MapPatch("/a", () => 1); app.MapDelete("/a", () => 1);
            app.MapGet("/a", () => 1);
            """));
    }

    [Fact]
    public async Task A_governed_endpoint_with_a_version_check_is_clean()
    {
        Assert.Empty(await Run("""app.MapPut("/n/{id}", (HttpContext h) => Results.Ok(h.Request.Headers.IfMatch.ToString())).WithDibs("note/{id}");"""));
    }

    [Fact]
    public async Task WithDibs_can_come_after_other_chained_calls()
    {
        Assert.Empty(await Run("""app.MapPut("/n/{id}", (HttpContext h) => Results.Ok(h.Request.Headers.ETag.ToString())).WithName("x").WithDibs("note/{id}").WithTags("t");"""));
    }

    [Fact]
    public async Task A_governed_handler_that_never_checks_a_version_is_flagged()
    {
        Assert.Equal(["DIBS002"], await Run("""app.MapPut("/n/{id}", () => Results.Ok()).WithDibs("note/{id}");"""));
    }

    [Fact]
    public async Task Bumping_a_version_is_not_checking_one_but_comparing_it_is()
    {
        Assert.Equal(["DIBS002"], await Run("""app.MapPut("/n/{id}", (int v) => { var next = v + 1; var n = new { Version = next }; return n; }).WithDibs("note/{id}");"""));
        Assert.Empty(await Run("""app.MapPut("/n/{id}", (int sent, Rec cur) => { if (cur.Version != sent) return 409; return 200; }).WithDibs("note/{id}");"""));
    }

    [Fact]
    public async Task A_method_group_handler_is_read_through()
    {
        Assert.Empty(await Run("""app.MapPut("/n/{id}", Save).WithDibs("note/{id}");"""));
        Assert.Equal(["DIBS002"], await Run("""app.MapPut("/n/{id}", SaveBlind).WithDibs("note/{id}");"""));
    }

    [Fact]
    public async Task Ignoring_Lost_is_a_suggestion_and_using_it_or_passing_the_lease_is_not()
    {
        Assert.Equal(["DIBS003"], await Run("""await using var lease = await dibs.HoldAsync("order/1"); lease.Report("v2");"""));
        Assert.Empty(await Run("""await using var lease = await dibs.HoldAsync("order/1"); if (lease.Lost.IsCancellationRequested) return;"""));
        Assert.Empty(await Run("""await using var lease = await dibs.HoldAsync("order/1"); Task.Delay(1, lease.Lost);"""));
        Assert.Empty(await Run("""await using var lease = await dibs.HoldAsync("order/1"); Use(lease);""".Replace("Use(lease);", "System.GC.KeepAlive(lease);")));
    }

    [Fact]
    public void Severity_of_001_and_002_is_warning_so_a_project_can_raise_it_to_error()
    {
        Assert.Equal(DiagnosticSeverity.Warning, DibsAnalyzer.MissingHold.DefaultSeverity);
        Assert.Equal(DiagnosticSeverity.Warning, DibsAnalyzer.MissingVersionCheck.DefaultSeverity);
        Assert.Equal(DiagnosticSeverity.Info, DibsAnalyzer.IgnoresLost.DefaultSeverity);
    }
}
