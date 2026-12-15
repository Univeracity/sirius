# sirius-csharp

First-party C# language adapter (`sirius.adapter.v1`) for [Sirius](https://github.com/Univeracity/sirius).

Provides `sigs`, `lookup`, `trust`, `holes`, and `impact` (`compiler_verified` via Roslyn), and supplies declarations to `explain`.

## Install

Requires Python 3.11+ and Sirius 0.5.1 or newer.

```sh
pip install sirius-csharp
```

This installs `sirius-adapter-csharp` and `sirius-csharp-build-index` onto `PATH` (along with `sirius-python`, `tree-sitter`, and `tree-sitter-c-sharp`). Verify conformance with:

```sh
sirius adapter-test "$(command -v sirius-adapter-csharp)"
```

## Semantic `impact` backend (Linux)

Static operations (`sigs`, `lookup`, `trust`, `holes`, `explain`) work out of the box on Linux and macOS without a .NET SDK.

For **semantic `impact`**, use Linux with unprivileged `bubblewrap` (`bwrap`) and a .NET SDK (.NET 8 or newer) with its `Microsoft.NETCore.App.Ref` reference assembly pack. Build the local Roslyn helper once (offline, zero NuGet downloads):

```sh
mkdir -p "$HOME/.local/lib/sirius"
sirius-csharp-build-index /usr/lib/dotnet "$HOME/.local/lib/sirius/sirius-csharp-index.dll"
export SIRIUS_CSHARP_INDEX="$HOME/.local/lib/sirius/sirius-csharp-index.dll"
```

C# impact uses Debug by default. Set `SIRIUS_CSHARP_CONFIGURATION=Release` to analyze the Release branches. Install the reference packs for all targeted frameworks.

C# impact reads SDK-style `.csproj` project files safely without executing MSBuild targets or NuGet restores. For external `<PackageReference>` dependencies, set `SIRIUS_CSHARP_REF_DIR` to an absolute, operator-controlled directory of regular `.dll` reference assemblies.

See [adapters/README.md](https://github.com/Univeracity/sirius/blob/main/adapters/README.md) in the Sirius repository for full project-graph, isolation, and verification details.

## License

Apache-2.0. See `LICENSE` and `NOTICE`.
