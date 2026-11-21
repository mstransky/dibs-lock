using System;
using System.Collections.Generic;
using System.Collections.Immutable;
using System.Linq;
using Microsoft.CodeAnalysis;
using Microsoft.CodeAnalysis.CSharp;
using Microsoft.CodeAnalysis.CSharp.Syntax;
using Microsoft.CodeAnalysis.Diagnostics;

namespace Dibs.Analyzers;

/// <summary>
/// Keeps an integration honest while an agent (or a person) edits it. All three
/// rules are heuristics over syntax and symbols; each message names the fix.
/// </summary>
[DiagnosticAnalyzer(LanguageNames.CSharp)]
public sealed class DibsAnalyzer : DiagnosticAnalyzer
{
    private const string Help = "https://gitlab.com/mstransky/dibs-lock/-/blob/main/docs/integrate.md#analyzer";

    public static readonly DiagnosticDescriptor MissingHold = new(
        "DIBS001",
        "Write endpoint has no Dibs hold",
        "'{0}' is a write endpoint without .WithDibs(\"type/{{id}}\"): add it right after the handler (key = the record the version check protects), or, if this endpoint does not change a governed record, suppress with '#pragma warning disable DIBS001' and say why",
        "Dibs", DiagnosticSeverity.Warning, true, helpLinkUri: Help);

    public static readonly DiagnosticDescriptor MissingVersionCheck = new(
        "DIBS002",
        "Dibs endpoint has no version check",
        "'{0}' takes a Dibs hold but its handler never checks a version: read If-Match / ETag / a row version (or compare lease.Token against a stored last_token) and fail the stale write with 409/412. Dibs orders writers; it does not make a write correct",
        "Dibs", DiagnosticSeverity.Warning, true, helpLinkUri: Help);

    public static readonly DiagnosticDescriptor IgnoresLost = new(
        "DIBS003",
        "Lease.Lost is never observed",
        "'{0}' is never checked for Lost: pass 'lease.Lost' to your write (or test lease.Lost.IsCancellationRequested before writing) so a hold that ended is not written under",
        "Dibs", DiagnosticSeverity.Info, true, helpLinkUri: Help);

    public override ImmutableArray<DiagnosticDescriptor> SupportedDiagnostics { get; } =
        ImmutableArray.Create(MissingHold, MissingVersionCheck, IgnoresLost);

    public override void Initialize(AnalysisContext context)
    {
        context.ConfigureGeneratedCodeAnalysis(GeneratedCodeAnalysisFlags.None);
        context.EnableConcurrentExecution();
        context.RegisterCompilationStartAction(start =>
        {
            var hasMiddleware = start.Compilation.GetTypeByMetadataName("Dibs.AspNetCore.DibsExtensions") is not null;
            var hasClient = start.Compilation.GetTypeByMetadataName("Dibs.DibsClient") is not null;
            if (!hasMiddleware && !hasClient) return;
            start.RegisterSyntaxNodeAction(c => OnInvocation(c, hasMiddleware, hasClient), SyntaxKind.InvocationExpression);
        });
    }

    private static readonly string[] WriteMaps = ["MapPut", "MapPost", "MapPatch", "MapDelete"];

    /// <summary>Words that show a version (or fencing token) is being checked.</summary>
    private static readonly string[] VersionWords =
        ["ifmatch", "if-match", "etag", "expectedversion", "expectdibsversion", "rowversion", "row_version", "lasttoken", "last_token", "concurrency"];

    private static void OnInvocation(SyntaxNodeAnalysisContext c, bool middleware, bool client)
    {
        var inv = (InvocationExpressionSyntax)c.Node;
        if (c.SemanticModel.GetSymbolInfo(inv, c.CancellationToken).Symbol is not IMethodSymbol m) return;
        if (middleware && IsWriteMap(m)) CheckEndpoint(c, inv);
        if (client && m.Name == "HoldAsync" && m.ContainingType?.Name == "DibsClient") CheckLost(c, inv);
    }

    private static bool IsWriteMap(IMethodSymbol m) =>
        WriteMaps.Contains(m.Name)
        && m.ContainingType?.Name == "EndpointRouteBuilderExtensions"
        && m.ContainingNamespace?.ToDisplayString() == "Microsoft.AspNetCore.Builder";

    /// <summary>The call chain that continues from a Map* call, outermost last.</summary>
    private static IEnumerable<InvocationExpressionSyntax> Chain(InvocationExpressionSyntax map)
    {
        SyntaxNode node = map;
        while (node.Parent is MemberAccessExpressionSyntax ma && ma.Expression == node
               && ma.Parent is InvocationExpressionSyntax next)
        {
            yield return next;
            node = next;
        }
    }

    private static void CheckEndpoint(SyntaxNodeAnalysisContext c, InvocationExpressionSyntax map)
    {
        var withDibs = Chain(map).Any(i => i.Expression is MemberAccessExpressionSyntax { Name.Identifier.ValueText: "WithDibs" });
        var where = map.Expression is MemberAccessExpressionSyntax mm ? mm.Name.Identifier.ValueText : "endpoint";
        var route = map.ArgumentList.Arguments.FirstOrDefault()?.Expression is LiteralExpressionSyntax lit
            ? lit.Token.ValueText
            : null;
        var label = route is null ? where : $"{where}(\"{route}\")";
        if (!withDibs)
        {
            c.ReportDiagnostic(Diagnostic.Create(MissingHold, map.GetLocation(), label));
            return;
        }
        var handler = map.ArgumentList.Arguments.Skip(1).FirstOrDefault()?.Expression;
        if (handler is null) return;
        var body = HandlerBody(c.SemanticModel, handler);
        if (body is null) return; // cannot see it: stay quiet rather than guess
        if (!MentionsVersion(body))
            c.ReportDiagnostic(Diagnostic.Create(MissingVersionCheck, map.GetLocation(), label));
    }

    private static SyntaxNode? HandlerBody(SemanticModel model, ExpressionSyntax handler)
    {
        switch (handler)
        {
            case ParenthesizedLambdaExpressionSyntax p: return p.Body;
            case SimpleLambdaExpressionSyntax s: return s.Body;
            case AnonymousMethodExpressionSyntax a: return a.Body;
        }
        var info = model.GetSymbolInfo(handler);
        if ((info.Symbol ?? info.CandidateSymbols.FirstOrDefault()) is IMethodSymbol ms
            && ms.DeclaringSyntaxReferences.FirstOrDefault()?.GetSyntax() is MethodDeclarationSyntax decl)
            return (SyntaxNode?)decl.Body ?? decl.ExpressionBody;
        return null;
    }

    /// <summary>
    /// A version header or marker is read, or a version-named value is compared
    /// (<c>x.Version != sent</c>). Merely writing <c>Version = v + 1</c> is not a check.
    /// </summary>
    private static bool MentionsVersion(SyntaxNode body) =>
        body.DescendantTokens().Any(t =>
            (t.IsKind(SyntaxKind.IdentifierToken) || t.IsKind(SyntaxKind.StringLiteralToken))
            && VersionWords.Any(w => t.ValueText.IndexOf(w, StringComparison.OrdinalIgnoreCase) >= 0))
        || body.DescendantNodesAndSelf().OfType<BinaryExpressionSyntax>().Any(b =>
            b.IsKind(SyntaxKind.EqualsExpression) || b.IsKind(SyntaxKind.NotEqualsExpression)
            || b.IsKind(SyntaxKind.LessThanExpression) || b.IsKind(SyntaxKind.GreaterThanExpression)
            || b.IsKind(SyntaxKind.LessThanOrEqualExpression) || b.IsKind(SyntaxKind.GreaterThanOrEqualExpression)
                ? b.DescendantTokens().Any(t => t.IsKind(SyntaxKind.IdentifierToken)
                    && t.ValueText.IndexOf("version", StringComparison.OrdinalIgnoreCase) >= 0)
                : false);

    private static void CheckLost(SyntaxNodeAnalysisContext c, InvocationExpressionSyntax hold)
    {
        // `await using var lease = await dibs.HoldAsync(...)` or `var lease = await ...`
        SyntaxNode? n = hold.Parent is AwaitExpressionSyntax ? hold.Parent : hold;
        if (n.Parent is not EqualsValueClauseSyntax { Parent: VariableDeclaratorSyntax decl }) return;
        var scope = hold.Ancestors().FirstOrDefault(a =>
            a is BaseMethodDeclarationSyntax or LocalFunctionStatementSyntax or AnonymousFunctionExpressionSyntax
                or GlobalStatementSyntax);
        if (scope is null) return;
        var name = decl.Identifier.ValueText;
        foreach (var id in scope.DescendantNodes().OfType<IdentifierNameSyntax>())
        {
            if (id.Identifier.ValueText != name || id.Parent == decl) continue;
            // `lease.Lost` observed, or the lease is handed to something else
            if (id.Parent is MemberAccessExpressionSyntax ma && ma.Expression == id)
            {
                if (ma.Name.Identifier.ValueText == "Lost") return;
            }
            else if (id.Parent is ArgumentSyntax) return;
        }
        c.ReportDiagnostic(Diagnostic.Create(IgnoresLost, decl.GetLocation(), name));
    }
}
