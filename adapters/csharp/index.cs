// Index a sanitized multi-project C# workspace inside Sirius's read-only sandbox.
// Uses the .NET SDK's bundled Roslyn compiler directly — never runs MSBuild, NuGet,
// source generators from untrusted packages, or workspace build targets.
using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using System.Text;
using System.Text.Json;
using System.Text.Json.Serialization;
using System.Threading.Tasks;
using Microsoft.CodeAnalysis;
using Microsoft.CodeAnalysis.CSharp;
using Microsoft.CodeAnalysis.CSharp.Syntax;
using Microsoft.CodeAnalysis.Operations;
using Microsoft.CodeAnalysis.Text;

internal sealed class TargetSpec
{
    [JsonPropertyName("file")] public string File { get; set; } = "";
    [JsonPropertyName("line")] public int Line { get; set; }
    [JsonPropertyName("col")] public int Col { get; set; }
    [JsonPropertyName("name")] public string Name { get; set; } = "";
}

internal sealed class AssemblyAttributeParamSpec
{
    [JsonPropertyName("value")] public string Value { get; set; } = "";
    [JsonPropertyName("is_literal")] public bool IsLiteral { get; set; }
}

internal sealed class AssemblyAttributeSpec
{
    [JsonPropertyName("type")] public string Type { get; set; } = "";
    [JsonPropertyName("params")] public List<AssemblyAttributeParamSpec> Params { get; set; } = new();
}

internal sealed class ProjectSpec
{
    [JsonPropertyName("name")] public string Name { get; set; } = "";
    [JsonPropertyName("assembly_name")] public string AssemblyName { get; set; } = "";
    [JsonPropertyName("files")] public List<string> Files { get; set; } = new();
    [JsonPropertyName("references")] public List<string> References { get; set; } = new();
    [JsonPropertyName("ref_dirs")] public List<string> RefDirs { get; set; } = new();
    [JsonPropertyName("defines")] public List<string> Defines { get; set; } = new();
    [JsonPropertyName("implicit_usings")] public List<string> ImplicitUsings { get; set; } = new();
    [JsonPropertyName("internals_visible_to")] public List<string> InternalsVisibleTo { get; set; } = new();
    [JsonPropertyName("assembly_attributes")] public List<AssemblyAttributeSpec> AssemblyAttributes { get; set; } = new();
    [JsonPropertyName("nullable")] public string Nullable { get; set; } = "disable";
    [JsonPropertyName("allow_unsafe")] public bool AllowUnsafe { get; set; }
    [JsonPropertyName("output_kind")] public string OutputKind { get; set; } = "dll";
    [JsonPropertyName("lang_version")] public string LangVersion { get; set; } = "default";
}

internal sealed class PlanSpec
{
    [JsonPropertyName("target")] public TargetSpec Target { get; set; } = new();
    [JsonPropertyName("projects")] public List<ProjectSpec> Projects { get; set; } = new();
}

internal static class Program
{
    private const string WorkPrefix = "/work/";

    private static int Main()
    {
        Console.OutputEncoding = new UTF8Encoding(false);
        PlanSpec? plan;
        try
        {
            using var reader = new StreamReader(Console.OpenStandardInput(), new UTF8Encoding(false));
            var json = reader.ReadToEnd();
            plan = JsonSerializer.Deserialize<PlanSpec>(json);
            if (plan is null || plan.Projects.Count == 0 || string.IsNullOrEmpty(plan.Target.File))
            {
                Console.Error.WriteLine("invalid indexer plan");
                return 2;
            }
        }
        catch (Exception ex)
        {
            Console.Error.WriteLine($"failed to parse indexer plan: {ex.Message}");
            return 2;
        }

        var metadataCache = new Dictionary<string, MetadataReference>(StringComparer.Ordinal);
        var compilations = new Dictionary<string, CSharpCompilation>(StringComparer.Ordinal);
        var treesByProject = new Dictionary<string, List<(string RelPath, SyntaxTree Tree)>>(StringComparer.Ordinal);

        foreach (var proj in plan.Projects)
        {
            if (!TryParseLanguageVersion(proj.LangVersion, out var langVersion))
            {
                Console.Error.WriteLine($"unsupported C# LangVersion '{proj.LangVersion}' in project {proj.Name}");
                return 1;
            }

            var parseOptions = new CSharpParseOptions(
                languageVersion: langVersion,
                documentationMode: DocumentationMode.Parse,
                kind: SourceCodeKind.Regular,
                preprocessorSymbols: proj.Defines);

            var trees = new List<SyntaxTree>();
            var projectTrees = new List<(string RelPath, SyntaxTree Tree)>();

            foreach (var rel in proj.Files)
            {
                var fullPath = WorkPrefix + rel;
                if (!File.Exists(fullPath))
                {
                    Console.Error.WriteLine($"missing staged source file: {rel}");
                    return 1;
                }
                var text = File.ReadAllText(fullPath, Encoding.UTF8);
                var tree = CSharpSyntaxTree.ParseText(
                    SourceText.From(text, Encoding.UTF8),
                    parseOptions,
                    path: fullPath);
                trees.Add(tree);
                projectTrees.Add((rel, tree));
            }

            if (proj.ImplicitUsings.Count > 0)
            {
                var sb = new StringBuilder();
                foreach (var ns in proj.ImplicitUsings)
                {
                    sb.Append("global using global::").Append(ns).Append(";\n");
                }
                trees.Add(CSharpSyntaxTree.ParseText(
                    SourceText.From(sb.ToString(), Encoding.UTF8),
                    parseOptions,
                    path: $"<SiriusImplicitUsings:{proj.Name}>.g.cs"));
            }

            if (proj.InternalsVisibleTo.Count > 0)
            {
                var sb = new StringBuilder();
                foreach (var friend in proj.InternalsVisibleTo)
                {
                    sb.Append("[assembly: global::System.Runtime.CompilerServices.InternalsVisibleTo(")
                        .Append(SymbolDisplay.FormatLiteral(friend, quote: true)).Append(")]\n");
                }
                trees.Add(CSharpSyntaxTree.ParseText(
                    SourceText.From(sb.ToString(), Encoding.UTF8),
                    parseOptions,
                    path: $"<SiriusInternalsVisibleTo:{proj.Name}>.g.cs"));
            }

            if (proj.AssemblyAttributes.Count > 0)
            {
                var sb = new StringBuilder();
                foreach (var attr in proj.AssemblyAttributes)
                {
                    sb.Append("[assembly: global::").Append(attr.Type).Append("(");
                    for (int i = 0; i < attr.Params.Count; i++)
                    {
                        if (i > 0) sb.Append(", ");
                        var p = attr.Params[i];
                        sb.Append(p.IsLiteral ? p.Value : SymbolDisplay.FormatLiteral(p.Value, quote: true));
                    }
                    sb.Append(")]\n");
                }
                trees.Add(CSharpSyntaxTree.ParseText(
                    SourceText.From(sb.ToString(), Encoding.UTF8),
                    parseOptions,
                    path: $"<SiriusAssemblyAttributes:{proj.Name}>.g.cs"));
            }

            var refs = new List<MetadataReference>();
            foreach (var dir in proj.RefDirs)
            {
                if (!Directory.Exists(dir))
                {
                    Console.Error.WriteLine($"missing reference assembly directory: {dir}");
                    return 1;
                }
                foreach (var dll in Directory.GetFiles(dir, "*.dll", SearchOption.TopDirectoryOnly)
                    .OrderBy(p => p, StringComparer.Ordinal))
                {
                    if (!metadataCache.TryGetValue(dll, out var metaRef))
                    {
                        try
                        {
                            metaRef = MetadataReference.CreateFromFile(dll);
                        }
                        catch (Exception ex)
                        {
                            Console.Error.WriteLine($"failed to load reference assembly {Path.GetFileName(dll)}: {ex.Message}");
                            return 1;
                        }
                        metadataCache[dll] = metaRef;
                    }
                    refs.Add(metaRef);
                }
            }

            foreach (var dep in proj.References)
            {
                if (!compilations.TryGetValue(dep, out var depComp))
                {
                    Console.Error.WriteLine($"unresolved project reference '{dep}' from '{proj.Name}'");
                    return 1;
                }
                refs.Add(depComp.ToMetadataReference());
            }

            var outputKind = proj.OutputKind == "exe"
                ? OutputKind.ConsoleApplication
                : OutputKind.DynamicallyLinkedLibrary;

            var nullable = proj.Nullable.ToLowerInvariant() switch
            {
                "enable" => NullableContextOptions.Enable,
                "warnings" => NullableContextOptions.Warnings,
                "annotations" => NullableContextOptions.Annotations,
                _ => NullableContextOptions.Disable,
            };

            var compOptions = new CSharpCompilationOptions(
                outputKind: outputKind,
                allowUnsafe: proj.AllowUnsafe,
                nullableContextOptions: nullable,
                concurrentBuild: true);

            var asmName = string.IsNullOrEmpty(proj.AssemblyName) ? proj.Name : proj.AssemblyName;
            var compilation = CSharpCompilation.Create(
                assemblyName: asmName,
                syntaxTrees: trees,
                references: refs,
                options: compOptions);

            var errors = compilation.GetDiagnostics()
                .Where(d => d.Severity == DiagnosticSeverity.Error)
                .ToList();
            if (errors.Count > 0)
            {
                var first = errors[0];
                var span = first.Location.GetLineSpan();
                var locPath = span.Path ?? proj.Name;
                if (locPath.StartsWith(WorkPrefix, StringComparison.Ordinal))
                {
                    locPath = locPath.Substring(WorkPrefix.Length);
                }
                var errLine = span.StartLinePosition.Line + 1;
                Console.Error.WriteLine($"{locPath}:{errLine}: {first.Id}: {first.GetMessage()}");
                return 1;
            }

            compilations[proj.Name] = compilation;
            treesByProject[proj.Name] = projectTrees;
        }

        // Resolve target declaration symbol(s) at (target.File, target.Line, target.Col).
        var targetSymbols = new List<ISymbol>();
        var targetKeys = new HashSet<string>(StringComparer.Ordinal);
        var primaryKeys = new HashSet<string>(StringComparer.Ordinal);
        var targetDeclLocations = new HashSet<(string File, int Line, int Col)>();
        var targetFullPath = WorkPrefix + plan.Target.File;

        foreach (var proj in plan.Projects)
        {
            var compilation = compilations[proj.Name];
            foreach (var (rel, tree) in treesByProject[proj.Name])
            {
                if (!string.Equals(rel, plan.Target.File, StringComparison.Ordinal))
                {
                    continue;
                }
                var model = compilation.GetSemanticModel(tree);
                var resolved = ResolveTargetSymbols(tree, model, plan.Target.Line, plan.Target.Col);
                if (resolved.Count == 0)
                {
                    continue;
                }
                var primaryKey = CanonicalKey(NormalizeSymbol(resolved[0]));
                if (primaryKey is not null)
                {
                    primaryKeys.Add(primaryKey);
                }
                foreach (var sym in resolved)
                {
                    var norm = NormalizeSymbol(sym);
                    targetSymbols.Add(norm);
                    var key = CanonicalKey(norm);
                    if (key is not null)
                    {
                        targetKeys.Add(key);
                    }
                    foreach (var loc in norm.Locations)
                    {
                        if (loc.IsInSource && loc.SourceTree?.FilePath == targetFullPath)
                        {
                            var ls = loc.GetLineSpan().StartLinePosition;
                            targetDeclLocations.Add((plan.Target.File, ls.Line + 1, ls.Character + 1));
                        }
                    }
                }
            }
        }

        if (targetSymbols.Count == 0)
        {
            Console.Error.WriteLine($"no active declaration at {plan.Target.File}:{plan.Target.Line}");
            return 1;
        }

        // Fail closed if the same source anchor resolves to distinct symbols across projects.
        if (primaryKeys.Count > 1)
        {
            Console.Error.WriteLine("target declaration resolved to conflicting symbols across projects");
            return 1;
        }

        var found = new HashSet<(string File, int Line, int Col)>();
        var work = plan.Projects.SelectMany(proj => treesByProject[proj.Name].Select(
            item => (item.RelPath, item.Tree, Compilation: compilations[proj.Name])));
        Parallel.ForEach(work, item =>
        {
            var local = new HashSet<(string File, int Line, int Col)>();
            CollectReferences(
                item.RelPath,
                item.Tree.GetRoot(),
                item.Compilation.GetSemanticModel(item.Tree),
                targetSymbols,
                targetKeys,
                local);
            lock (found)
            {
                found.UnionWith(local);
            }
        });

        // Exclude the selected target declaration anchor itself.
        found.Remove((plan.Target.File, plan.Target.Line, plan.Target.Col));
        foreach (var declLoc in targetDeclLocations)
        {
            if (declLoc == (plan.Target.File, plan.Target.Line, plan.Target.Col))
            {
                found.Remove(declLoc);
            }
        }

        var ordered = found
            .OrderBy(r => r.File, StringComparer.Ordinal)
            .ThenBy(r => r.Line)
            .ThenBy(r => r.Col);

        using var stdout = new StreamWriter(Console.OpenStandardOutput(), new UTF8Encoding(false));
        foreach (var (file, line, col) in ordered)
        {
            stdout.Write('R');
            stdout.Write('\0');
            stdout.Write(file);
            stdout.Write('\0');
            stdout.Write(line);
            stdout.Write('\0');
            stdout.Write(col);
            stdout.Write('\0');
        }
        stdout.Write("OK\0");
        stdout.Flush();
        return 0;
    }

    private static bool TryParseLanguageVersion(string raw, out LanguageVersion version)
    {
        if (string.IsNullOrWhiteSpace(raw) ||
            raw.Equals("default", StringComparison.OrdinalIgnoreCase) ||
            raw.Equals("latest", StringComparison.OrdinalIgnoreCase))
        {
            version = LanguageVersion.Latest;
            return true;
        }
        if (raw.Equals("latestmajor", StringComparison.OrdinalIgnoreCase))
        {
            version = LanguageVersion.LatestMajor;
            return true;
        }
        if (raw.Equals("preview", StringComparison.OrdinalIgnoreCase))
        {
            version = LanguageVersion.Preview;
            return true;
        }
        return LanguageVersionFacts.TryParse(raw, out version);
    }

    private static List<ISymbol> ResolveTargetSymbols(SyntaxTree tree, SemanticModel model, int line, int col)
    {
        var results = new List<ISymbol>();
        var text = tree.GetText();
        if (line < 1 || line > text.Lines.Count)
        {
            return results;
        }
        var textLine = text.Lines[line - 1];
        var pos = textLine.Start + Math.Max(0, col - 1);
        if (pos >= text.Length)
        {
            return results;
        }
        var token = tree.GetRoot().FindToken(pos);
        // Disabled preprocessor text is trivia on a neighboring token. Never
        // substitute that token's declaration for the requested source anchor.
        if (token.SpanStart != pos || token.Span.IsEmpty)
        {
            return results;
        }

        for (SyntaxNode? node = token.Parent; node is not null; node = node.Parent)
        {
            if (node is BaseTypeDeclarationSyntax
                or DelegateDeclarationSyntax
                or BaseMethodDeclarationSyntax
                or LocalFunctionStatementSyntax
                or BasePropertyDeclarationSyntax
                or VariableDeclaratorSyntax
                or EnumMemberDeclarationSyntax
                or ParameterSyntax)
            {
                var sym = model.GetDeclaredSymbol(node);
                if (sym is not null)
                {
                    results.Add(sym);
                    // For positional record parameters like `record Point(int X, int Y)`, also
                    // match the synthesized property on the record type declared at the same node.
                    if (node is ParameterSyntax &&
                        sym is IParameterSymbol paramSym &&
                        paramSym.ContainingSymbol is IMethodSymbol ctor &&
                        ctor.ContainingType is INamedTypeSymbol recordType &&
                        recordType.IsRecord)
                    {
                        foreach (var member in recordType.GetMembers(paramSym.Name))
                        {
                            if (member is IPropertySymbol &&
                                member.DeclaringSyntaxReferences.Any(r => r.Span == node.Span))
                            {
                                results.Add(member);
                            }
                        }
                    }
                    break;
                }
            }
        }
        return results;
    }

    private static ISymbol NormalizeSymbol(ISymbol symbol)
    {
        if (symbol is IMethodSymbol method)
        {
            if (method.ReducedFrom is not null)
            {
                method = method.ReducedFrom;
            }
            if (method.ConstructedFrom is not null && !SymbolEqualityComparer.Default.Equals(method.ConstructedFrom, method))
            {
                method = method.ConstructedFrom;
            }
            symbol = method;
        }
        return symbol.OriginalDefinition;
    }

    private static string? CanonicalKey(ISymbol symbol)
    {
        var norm = NormalizeSymbol(symbol);
        // Documentation IDs ignore the scope of local functions and file-local types,
        // so add the part of the declaration that tells same-named ones apart.
        var scope = "";
        for (ISymbol? part = norm; part is not null && part is not INamespaceSymbol; part = part.ContainingSymbol)
        {
            var declaration = part.DeclaringSyntaxReferences.FirstOrDefault();
            if (part is IMethodSymbol { MethodKind: MethodKind.LocalFunction } && declaration is not null)
            {
                return $"local|{declaration.SyntaxTree.FilePath}|{declaration.Span.Start}|{norm.Kind}|{norm.Name}";
            }
            if (part is INamedTypeSymbol { IsFileLocal: true } && declaration is not null)
            {
                scope = declaration.SyntaxTree.FilePath;
            }
        }
        var docId = norm.GetDocumentationCommentId();
        if (string.IsNullOrEmpty(docId))
        {
            return null;
        }
        var asm = norm.ContainingAssembly?.Name ?? "";
        return $"{asm}|{scope}|{docId}";
    }

    private static bool MatchesTarget(ISymbol? candidate, List<ISymbol> targetSymbols, HashSet<string> targetKeys)
    {
        if (candidate is null)
        {
            return false;
        }
        var norm = NormalizeSymbol(candidate);
        foreach (var t in targetSymbols)
        {
            if (SymbolEqualityComparer.Default.Equals(norm, t))
            {
                return true;
            }
        }
        var key = CanonicalKey(norm);
        return key is not null && targetKeys.Contains(key);
    }

    private static void AddToken(string rel, SyntaxToken token, HashSet<(string, int, int)> found)
    {
        if (token.IsMissing || token.Span.IsEmpty)
        {
            return;
        }
        var span = token.GetLocation().GetLineSpan();
        var pos = span.StartLinePosition;
        found.Add((rel, pos.Line + 1, pos.Character + 1));
    }

    // The last identifier of a type name, or null for types that have none.
    private static SyntaxToken? NameToken(TypeSyntax type) => type switch
    {
        QualifiedNameSyntax q => q.Right.Identifier,
        AliasQualifiedNameSyntax a => a.Name.Identifier,
        SimpleNameSyntax s => s.Identifier,
        _ => null,
    };

    private static bool CallableWithoutArguments(IMethodSymbol method) =>
        method.Parameters.All(p => p.IsOptional || p.IsParams);

    // The constructor a `base()` call without arguments binds to.
    private static IMethodSymbol? DefaultConstructor(ITypeSymbol? type)
    {
        if (type is not INamedTypeSymbol named)
        {
            return null;
        }
        return named.InstanceConstructors.FirstOrDefault(c => c.Parameters.Length == 0)
            ?? named.InstanceConstructors.FirstOrDefault(CallableWithoutArguments);
    }

    // The instance method a language pattern such as foreach or await using selects by name.
    private static IMethodSymbol? PatternMethod(ITypeSymbol? type, string name)
    {
        for (var current = type; current is not null; current = current.BaseType)
        {
            var method = current.GetMembers(name).OfType<IMethodSymbol>().FirstOrDefault(m =>
                !m.IsStatic && m.DeclaredAccessibility != Accessibility.Private && CallableWithoutArguments(m));
            if (method is not null)
            {
                return method;
            }
        }
        return null;
    }

    private static ISymbol? Implementation(ITypeSymbol? type, INamedTypeSymbol? contract, string name)
    {
        var member = contract?.GetMembers(name).FirstOrDefault();
        return member is null ? null : type?.FindImplementationForInterfaceMember(member);
    }

    private static ITypeSymbol? ElementType(ITypeSymbol? type)
    {
        if (type is IArrayTypeSymbol array)
        {
            return array.ElementType;
        }
        for (var current = PatternMethod(type, "GetEnumerator")?.ReturnType; current is not null; current = current.BaseType)
        {
            if (current.GetMembers("Current").OfType<IPropertySymbol>().FirstOrDefault() is { } property)
            {
                return property.Type;
            }
        }
        var interfaces = type is INamedTypeSymbol self ? type.AllInterfaces.Add(self) : type?.AllInterfaces;
        return interfaces?.FirstOrDefault(i =>
            i.OriginalDefinition.SpecialType == SpecialType.System_Collections_Generic_IEnumerable_T)?.TypeArguments[0];
    }

    // Calls the compiler inserts for language constructs. No identifier in the source names the
    // member, so each is reported at the token of the construct that requires it.
    private static void CollectImplicitCalls(
        SyntaxNode node,
        SemanticModel model,
        HashSet<string> names,
        bool targetHasCtor,
        Action<ISymbol?, SyntaxToken> hit)
    {
        void HitInfo(SymbolInfo info, SyntaxToken token) => hit(info.Symbol, token);

        void HitDeconstruction(DeconstructionInfo info, SyntaxToken token)
        {
            hit(info.Method, token);
            foreach (var nested in info.Nested)
            {
                HitDeconstruction(nested, token);
            }
        }

        // A call through an interface on a receiver whose concrete type is known also
        // runs that type's implementation, which may be an explicit one.
        void HitCall(ITypeSymbol? receiver, ISymbol? member, SyntaxToken token)
        {
            hit(member, token);
            if (member?.ContainingType?.TypeKind == TypeKind.Interface &&
                receiver is not null && receiver.TypeKind != TypeKind.Interface)
            {
                hit(receiver.FindImplementationForInterfaceMember(member), token);
            }
        }

        void HitDispose(ITypeSymbol? type, bool isAsync, SyntaxToken token)
        {
            if (type is ITypeParameterSymbol parameter)
            {
                foreach (var constraint in parameter.ConstraintTypes)
                {
                    HitDispose(constraint, isAsync, token);
                }
                return;
            }
            if (type is INamedTypeSymbol { OriginalDefinition.SpecialType: SpecialType.System_Nullable_T } nullable)
            {
                type = nullable.TypeArguments[0];
            }
            var name = isAsync ? "DisposeAsync" : "Dispose";
            var pattern = isAsync || type?.IsRefLikeType == true ? PatternMethod(type, name) : null;
            hit(pattern ?? Implementation(
                type,
                model.Compilation.GetTypeByMetadataName(isAsync ? "System.IAsyncDisposable" : "System.IDisposable"),
                name), token);
        }

        switch (node)
        {
            case CommonForEachStatementSyntax loop:
            {
                if (names.Overlaps(new[]
                    {
                        "GetEnumerator", "GetAsyncEnumerator", "MoveNext", "MoveNextAsync", "Current", "Dispose",
                        "DisposeAsync",
                    }) || names.Any(n => n.Contains('.')))
                {
                    var info = model.GetForEachStatementInfo(loop);
                    var enumerator = info.GetEnumeratorMethod?.ReturnType;
                    HitCall(model.GetTypeInfo(loop.Expression).Type, info.GetEnumeratorMethod, loop.ForEachKeyword);
                    HitCall(enumerator, info.MoveNextMethod, loop.ForEachKeyword);
                    HitCall(enumerator, info.CurrentProperty, loop.ForEachKeyword);
                    HitCall(enumerator, info.DisposeMethod, loop.ForEachKeyword);
                }
                if (loop is ForEachVariableStatementSyntax variables && names.Contains("Deconstruct"))
                {
                    HitDeconstruction(model.GetDeconstructionInfo(variables), variables.Variable.GetFirstToken());
                }
                break;
            }
            case AssignmentExpressionSyntax assignment when names.Contains("Deconstruct") &&
                assignment.Left is TupleExpressionSyntax or DeclarationExpressionSyntax:
            {
                HitDeconstruction(model.GetDeconstructionInfo(assignment), assignment.OperatorToken);
                break;
            }
            case RecursivePatternSyntax { PositionalPatternClause: { } positional } when names.Contains("Deconstruct"):
            {
                hit((model.GetOperation(node) as IRecursivePatternOperation)?.DeconstructSymbol, positional.OpenParenToken);
                break;
            }
            case ListPatternSyntax list:
            {
                if (model.GetOperation(list) is IListPatternOperation pattern)
                {
                    hit(pattern.LengthSymbol, list.OpenBracketToken);
                    hit(pattern.IndexerSymbol, list.OpenBracketToken);
                }
                break;
            }
            case SlicePatternSyntax slice:
            {
                hit((model.GetOperation(slice) as ISlicePatternOperation)?.SliceSymbol, slice.DotDotToken);
                break;
            }
            case InitializerExpressionSyntax initializer when names.Contains("Add") &&
                initializer.IsKind(SyntaxKind.CollectionInitializerExpression):
            {
                foreach (var element in initializer.Expressions)
                {
                    HitInfo(model.GetCollectionInitializerSymbolInfo(element), element.GetFirstToken());
                }
                break;
            }
            case CollectionExpressionSyntax collection:
            {
                var type = model.GetTypeInfo(collection).ConvertedType;
                if (type is not INamedTypeSymbol named || named.TypeKind == TypeKind.Interface)
                {
                    break;
                }
                var builder = named.OriginalDefinition.GetAttributes().FirstOrDefault(a =>
                    a.AttributeClass?.ToDisplayString() ==
                        "System.Runtime.CompilerServices.CollectionBuilderAttribute" &&
                    a.ConstructorArguments.Length == 2);
                if (builder is not null)
                {
                    if (builder.ConstructorArguments[0].Value is INamedTypeSymbol owner &&
                        builder.ConstructorArguments[1].Value is string method)
                    {
                        foreach (var candidate in owner.GetMembers(method).OfType<IMethodSymbol>().Where(m =>
                            m.IsStatic && m.Arity == named.Arity && m.Parameters.Length == 1))
                        {
                            hit(candidate, collection.OpenBracketToken);
                        }
                    }
                }
                else if (targetHasCtor)
                {
                    hit(DefaultConstructor(named), collection.OpenBracketToken);
                }
                foreach (var element in collection.Elements)
                {
                    var value = (element as ExpressionElementSyntax)?.Expression.ToString();
                    if (element is SpreadElementSyntax spread)
                    {
                        var source = model.GetTypeInfo(spread.Expression).Type;
                        hit(PatternMethod(source, "GetEnumerator"), spread.OperatorToken);
                        var item = ElementType(source)?.ToDisplayString(SymbolDisplayFormat.FullyQualifiedFormat);
                        value = item is null ? null : $"default({item})!";
                    }
                    if (builder is null && value is not null && names.Contains("Add"))
                    {
                        // Bind the call the compiler makes, so overloads and extensions resolve as usual.
                        var call = SyntaxFactory.ParseExpression(
                            $"default({named.ToDisplayString(SymbolDisplayFormat.FullyQualifiedFormat)})!.Add({value})");
                        HitInfo(model.GetSpeculativeSymbolInfo(
                            element.SpanStart, call, SpeculativeBindingOption.BindAsExpression), element.GetFirstToken());
                    }
                }
                break;
            }
            case AwaitExpressionSyntax wait when names.Overlaps(new[] { "GetAwaiter", "IsCompleted", "GetResult" }):
            {
                var info = model.GetAwaitExpressionInfo(wait);
                hit(info.GetAwaiterMethod, wait.AwaitKeyword);
                hit(info.IsCompletedProperty, wait.AwaitKeyword);
                hit(info.GetResultMethod, wait.AwaitKeyword);
                break;
            }
            case QueryClauseSyntax clause:
            {
                var info = model.GetQueryClauseInfo(clause);
                HitInfo(info.CastInfo, clause.GetFirstToken());
                HitInfo(info.OperationInfo, clause.GetFirstToken());
                break;
            }
            case SelectOrGroupClauseSyntax clause:
            {
                HitInfo(model.GetSymbolInfo(clause), clause.GetFirstToken());
                break;
            }
            case OrderingSyntax ordering:
            {
                HitInfo(model.GetSymbolInfo(ordering), ordering.GetFirstToken());
                break;
            }
            case UsingStatementSyntax statement:
            {
                var resource = statement.Declaration is { } declaration
                    ? model.GetTypeInfo(declaration.Type).Type
                    : statement.Expression is { } expression ? model.GetTypeInfo(expression).Type : null;
                HitDispose(resource, !statement.AwaitKeyword.IsKind(SyntaxKind.None), statement.UsingKeyword);
                break;
            }
            case LocalDeclarationStatementSyntax local when !local.UsingKeyword.IsKind(SyntaxKind.None):
            {
                HitDispose(
                    model.GetTypeInfo(local.Declaration.Type).Type,
                    !local.AwaitKeyword.IsKind(SyntaxKind.None),
                    local.UsingKeyword);
                break;
            }
            case FixedStatementSyntax pin when names.Contains("GetPinnableReference"):
            {
                foreach (var variable in pin.Declaration.Variables)
                {
                    if (variable.Initializer is { } initializer)
                    {
                        hit(PatternMethod(model.GetTypeInfo(initializer.Value).Type, "GetPinnableReference"),
                            pin.FixedKeyword);
                    }
                }
                break;
            }
            case InterpolatedStringExpressionSyntax text when targetHasCtor ||
                names.Contains("AppendLiteral") || names.Contains("AppendFormatted"):
            {
                var operation = model.GetOperation(text);
                var handler = operation as IInterpolatedStringHandlerCreationOperation
                    ?? operation?.Parent as IInterpolatedStringHandlerCreationOperation;
                if (handler is null)
                {
                    break;
                }
                hit((handler.HandlerCreation as IObjectCreationOperation)?.Constructor, text.StringStartToken);
                foreach (var append in handler.Content.DescendantsAndSelf().OfType<IInterpolatedStringAppendOperation>())
                {
                    hit((append.AppendCall as IInvocationOperation)?.TargetMethod, append.Syntax.GetFirstToken());
                }
                break;
            }
            case ConstructorDeclarationSyntax { Initializer: null } constructor when targetHasCtor:
            {
                if (model.GetDeclaredSymbol(constructor) is { IsStatic: false, ContainingType.TypeKind: TypeKind.Class } self)
                {
                    hit(DefaultConstructor(self.ContainingType.BaseType), constructor.Identifier);
                }
                break;
            }
            case PrimaryConstructorBaseTypeSyntax primary when targetHasCtor:
            {
                HitInfo(model.GetSymbolInfo(primary), NameToken(primary.Type) ?? primary.GetFirstToken());
                break;
            }
            case SimpleBaseTypeSyntax simple when targetHasCtor &&
                simple.Parent?.Parent is TypeDeclarationSyntax declaration:
            {
                // `class Derived : Base` without its own constructor, or with a primary constructor
                // that passes nothing on, still calls the base constructor.
                if (model.GetTypeInfo(simple.Type).Type is { TypeKind: TypeKind.Class } parent &&
                    model.GetDeclaredSymbol(declaration) is { } derived &&
                    (derived.InstanceConstructors.Any(c => c.IsImplicitlyDeclared && c.Parameters.Length == 0) ||
                     derived.InstanceConstructors.Any(c => c.DeclaringSyntaxReferences.Any(r =>
                        r.GetSyntax() is TypeDeclarationSyntax))))
                {
                    hit(DefaultConstructor(parent), NameToken(simple.Type) ?? simple.GetFirstToken());
                }
                break;
            }
        }
    }

    private static void CollectReferences(
        string rel,
        SyntaxNode root,
        SemanticModel model,
        List<ISymbol> targetSymbols,
        HashSet<string> targetKeys,
        HashSet<(string File, int Line, int Col)> found)
    {
        bool targetHasCtor = targetSymbols.Any(s => s is IMethodSymbol m && m.MethodKind == MethodKind.Constructor);
        bool targetHasOperator = targetSymbols.Any(s =>
            s is IMethodSymbol m && m.MethodKind is MethodKind.UserDefinedOperator or MethodKind.Conversion);
        bool targetHasIndexer = targetSymbols.Any(s => s is IPropertySymbol p && p.IsIndexer);
        bool targetHasOverridableOrInterface = targetSymbols.Any(s =>
            s.IsVirtual || s.IsAbstract || s.IsOverride || s.ContainingType?.TypeKind == TypeKind.Interface);

        bool targetHasSlicePart = targetHasIndexer ||
            targetSymbols.Any(s => s.Name is "Length" or "Count" or "Slice");
        var targetNames = targetSymbols.Select(s => s.Name).ToHashSet(StringComparer.Ordinal);

        void Hit(ISymbol? candidate, SyntaxToken token)
        {
            if (MatchesTarget(candidate, targetSymbols, targetKeys))
            {
                AddToken(rel, token, found);
            }
        }

        void HitMember(SyntaxNode declaration, SyntaxToken token)
        {
            var member = model.GetDeclaredSymbol(declaration);
            if (member is not null && ImplementsOrOverridesTarget(member, targetSymbols, targetKeys))
            {
                AddToken(rel, token, found);
            }
        }

        foreach (var node in root.DescendantNodes())
        {
            CollectImplicitCalls(node, model, targetNames, targetHasCtor, Hit);
            switch (node)
            {
                case SimpleNameSyntax simpleName:
                {
                    var info = model.GetSymbolInfo(simpleName);
                    if (MatchesTarget(info.Symbol, targetSymbols, targetKeys))
                    {
                        AddToken(rel, simpleName.Identifier, found);
                    }
                    else if (info.Symbol is null &&
                             info.CandidateReason is CandidateReason.MemberGroup or CandidateReason.LateBound &&
                             info.CandidateSymbols.Any(c => MatchesTarget(c, targetSymbols, targetKeys)))
                    {
                        // `nameof(Type.Method)` names every overload, and a call with a dynamic
                        // argument picks one at run time, so neither binds to a single method.
                        AddToken(rel, simpleName.Identifier, found);
                    }
                    else if (info.Symbol is IMethodSymbol m && m.MethodKind == MethodKind.Constructor &&
                             MatchesTarget(m.ContainingType, targetSymbols, targetKeys))
                    {
                        // `new Widget()` binds `Widget` to the type or constructor depending on syntax.
                        AddToken(rel, simpleName.Identifier, found);
                    }
                    else if (simpleName.Parent is AttributeSyntax attr)
                    {
                        var attrInfo = model.GetSymbolInfo(attr);
                        if (attrInfo.Symbol is IMethodSymbol attrCtor &&
                            (MatchesTarget(attrCtor, targetSymbols, targetKeys) ||
                             MatchesTarget(attrCtor.ContainingType, targetSymbols, targetKeys)))
                        {
                            AddToken(rel, simpleName.Identifier, found);
                        }
                    }
                    break;
                }
                case ObjectCreationExpressionSyntax objCreate when targetHasCtor:
                {
                    var info = model.GetSymbolInfo(objCreate);
                    if (MatchesTarget(info.Symbol, targetSymbols, targetKeys))
                    {
                        var typeToken = objCreate.Type switch
                        {
                            QualifiedNameSyntax q => q.Right.Identifier,
                            SimpleNameSyntax s => s.Identifier,
                            _ => objCreate.NewKeyword,
                        };
                        AddToken(rel, typeToken, found);
                    }
                    break;
                }
                case ImplicitObjectCreationExpressionSyntax impCreate when targetHasCtor:
                {
                    var info = model.GetSymbolInfo(impCreate);
                    if (MatchesTarget(info.Symbol, targetSymbols, targetKeys))
                    {
                        AddToken(rel, impCreate.NewKeyword, found);
                    }
                    break;
                }
                case ConstructorInitializerSyntax ctorInit when targetHasCtor:
                {
                    var info = model.GetSymbolInfo(ctorInit);
                    if (MatchesTarget(info.Symbol, targetSymbols, targetKeys))
                    {
                        AddToken(rel, ctorInit.ThisOrBaseKeyword, found);
                    }
                    break;
                }
                case AssignmentExpressionSyntax assignment when targetHasOperator:
                {
                    if (model.GetOperation(assignment) is ICompoundAssignmentOperation compound &&
                        MatchesTarget(compound.OperatorMethod, targetSymbols, targetKeys))
                    {
                        AddToken(rel, assignment.OperatorToken, found);
                    }
                    break;
                }
                case ElementBindingExpressionSyntax binding when targetHasIndexer:
                {
                    if (model.GetOperation(binding) is IPropertyReferenceOperation property &&
                        MatchesTarget(property.Property, targetSymbols, targetKeys))
                    {
                        AddToken(rel, binding.ArgumentList.OpenBracketToken, found);
                    }
                    break;
                }
                case BinaryExpressionSyntax bin when targetHasOperator:
                {
                    var info = model.GetSymbolInfo(bin);
                    if (MatchesTarget(info.Symbol, targetSymbols, targetKeys))
                    {
                        AddToken(rel, bin.OperatorToken, found);
                    }
                    break;
                }
                case PrefixUnaryExpressionSyntax pre when targetHasOperator:
                {
                    var info = model.GetSymbolInfo(pre);
                    if (MatchesTarget(info.Symbol, targetSymbols, targetKeys))
                    {
                        AddToken(rel, pre.OperatorToken, found);
                    }
                    break;
                }
                case PostfixUnaryExpressionSyntax post when targetHasOperator:
                {
                    var info = model.GetSymbolInfo(post);
                    if (MatchesTarget(info.Symbol, targetSymbols, targetKeys))
                    {
                        AddToken(rel, post.OperatorToken, found);
                    }
                    break;
                }
                case ElementAccessExpressionSyntax elem when targetHasIndexer:
                {
                    var info = model.GetSymbolInfo(elem);
                    if (MatchesTarget(info.Symbol, targetSymbols, targetKeys))
                    {
                        AddToken(rel, elem.ArgumentList.OpenBracketToken, found);
                    }
                    break;
                }
                case ImplicitElementAccessSyntax implicitAccess when targetHasIndexer:
                {
                    // `new Map { ["key"] = value }`
                    Hit((model.GetOperation(implicitAccess) as IPropertyReferenceOperation)?.Property,
                        implicitAccess.ArgumentList.OpenBracketToken);
                    break;
                }
                case MethodDeclarationSyntax methodDecl when targetHasOverridableOrInterface:
                    HitMember(methodDecl, methodDecl.Identifier);
                    break;
                case PropertyDeclarationSyntax propDecl when targetHasOverridableOrInterface:
                    HitMember(propDecl, propDecl.Identifier);
                    break;
                case IndexerDeclarationSyntax indexerDecl when targetHasOverridableOrInterface:
                    HitMember(indexerDecl, indexerDecl.ThisKeyword);
                    break;
                case OperatorDeclarationSyntax operatorDecl when targetHasOverridableOrInterface:
                    HitMember(operatorDecl, operatorDecl.OperatorToken);
                    break;
                case EventDeclarationSyntax eventDecl when targetHasOverridableOrInterface:
                    HitMember(eventDecl, eventDecl.Identifier);
                    break;
                case VariableDeclaratorSyntax { Parent.Parent: EventFieldDeclarationSyntax } eventField
                    when targetHasOverridableOrInterface:
                    HitMember(eventField, eventField.Identifier);
                    break;
                case ParameterSyntax { Parent.Parent: RecordDeclarationSyntax } positional
                    when targetHasOverridableOrInterface:
                {
                    // `record Reading(int Value) : IReading` implements the property positionally.
                    var property = (model.GetDeclaredSymbol(positional)?.ContainingSymbol?.ContainingType)
                        ?.GetMembers(positional.Identifier.ValueText).OfType<IPropertySymbol>().FirstOrDefault(p =>
                            p.DeclaringSyntaxReferences.Any(r => r.Span == positional.Span));
                    if (property is not null && ImplementsOrOverridesTarget(property, targetSymbols, targetKeys))
                    {
                        AddToken(rel, positional.Identifier, found);
                    }
                    break;
                }
            }

            // `items[^1]` and `items[1..]` on types that only offer Length/Count, an int indexer or Slice.
            if (targetHasSlicePart && node is ElementAccessExpressionSyntax access &&
                model.GetOperation(access) is IImplicitIndexerReferenceOperation implied)
            {
                Hit(implied.LengthSymbol, access.ArgumentList.OpenBracketToken);
                Hit(implied.IndexerSymbol, access.ArgumentList.OpenBracketToken);
            }
        }
    }

    private static bool ImplementsOrOverridesTarget(
        ISymbol member,
        List<ISymbol> targetSymbols,
        HashSet<string> targetKeys)
    {
        if (MatchesTarget(member, targetSymbols, targetKeys))
        {
            return false;
        }
        ISymbol? overridden = member switch
        {
            IMethodSymbol m => m.OverriddenMethod,
            IPropertySymbol p => p.OverriddenProperty,
            IEventSymbol e => e.OverriddenEvent,
            _ => null,
        };
        while (overridden is not null)
        {
            if (MatchesTarget(overridden, targetSymbols, targetKeys))
            {
                return true;
            }
            overridden = overridden switch
            {
                IMethodSymbol m => m.OverriddenMethod,
                IPropertySymbol p => p.OverriddenProperty,
                IEventSymbol e => e.OverriddenEvent,
                _ => null,
            };
        }

        var explicitImpls = member switch
        {
            IMethodSymbol m => m.ExplicitInterfaceImplementations.Cast<ISymbol>(),
            IPropertySymbol p => p.ExplicitInterfaceImplementations.Cast<ISymbol>(),
            IEventSymbol e => e.ExplicitInterfaceImplementations.Cast<ISymbol>(),
            _ => Enumerable.Empty<ISymbol>(),
        };
        foreach (var ifaceMember in explicitImpls)
        {
            if (MatchesTarget(ifaceMember, targetSymbols, targetKeys))
            {
                return true;
            }
        }

        if (member.ContainingType is INamedTypeSymbol owner)
        {
            foreach (var iface in owner.AllInterfaces)
            {
                foreach (var ifaceMember in iface.GetMembers(member.Name))
                {
                    if (!MatchesTarget(ifaceMember, targetSymbols, targetKeys))
                    {
                        continue;
                    }
                    var impl = owner.FindImplementationForInterfaceMember(ifaceMember);
                    if (impl is not null && SymbolEqualityComparer.Default.Equals(NormalizeSymbol(impl), NormalizeSymbol(member)))
                    {
                        return true;
                    }
                }
            }
        }
        return false;
    }
}
