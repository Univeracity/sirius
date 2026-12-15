#!/bin/sh
# Run once on the operator's machine, never during a workspace query.
# Compiles index.cs offline against the .NET SDK's bundled Roslyn assemblies.
set -eu
dotnet_root=${1:?usage: build-index.sh DOTNET_ROOT OUTPUT_DLL}
out=${2:?usage: build-index.sh DOTNET_ROOT OUTPUT_DLL}
dotnet_root=$(CDPATH= cd -- "$dotnet_root" && pwd -P)

# Pick the highest installed SDK version (version-sorted) containing Roslyn/bincore/csc.dll.
sdk=""
for candidate in $(ls -1 "$dotnet_root"/sdk 2>/dev/null | sort -V); do
  if [ -f "$dotnet_root/sdk/$candidate/Roslyn/bincore/csc.dll" ]; then
    sdk="$dotnet_root/sdk/$candidate"
  fi
done
if [ -z "$sdk" ]; then
  echo "error: no .NET SDK with Roslyn/bincore/csc.dll found under $dotnet_root/sdk" >&2
  exit 1
fi
roslyn="$sdk/Roslyn/bincore"
major=$(basename "$sdk" | cut -d. -f1)

# Pick the highest matching Microsoft.NETCore.App.Ref reference assembly pack.
ref_dir=""
for pack in $(ls -1 "$dotnet_root"/packs/Microsoft.NETCore.App.Ref 2>/dev/null | grep "^${major}\." | sort -V); do
  if [ -d "$dotnet_root/packs/Microsoft.NETCore.App.Ref/$pack/ref/net${major}.0" ]; then
    ref_dir="$dotnet_root/packs/Microsoft.NETCore.App.Ref/$pack/ref/net${major}.0"
  fi
done
if [ -z "$ref_dir" ]; then
  echo "error: no Microsoft.NETCore.App.Ref pack for net${major}.0 found under $dotnet_root/packs" >&2
  exit 1
fi

dotnet_bin="$dotnet_root/dotnet"
if [ ! -x "$dotnet_bin" ]; then
  dotnet_bin=$(command -v dotnet)
fi

out_dir=$(dirname "$out")
mkdir -p "$out_dir"

rsp=$(mktemp "${TMPDIR:-/tmp}/sirius-csharp-csc.XXXXXX.rsp")
stage_out=$(mktemp "$out_dir/.sirius-csharp-index.XXXXXX.dll")
trap 'rm -f "$rsp" "$stage_out"' EXIT
{
  printf '%s\n' "-nologo"
  printf '%s\n' "-target:exe"
  printf '%s\n' "-optimize+"
  printf '%s\n' "-nullable:enable"
  printf '%s\n' "-warnaserror+"
  printf '%s\n' "-nowarn:1701,1702"
  printf '%s"%s"\n' '-out:' "$stage_out"
  printf '%s"%s"\n' '-r:' "$roslyn/Microsoft.CodeAnalysis.dll"
  printf '%s"%s"\n' '-r:' "$roslyn/Microsoft.CodeAnalysis.CSharp.dll"
  for dll in "$ref_dir"/*.dll; do
    printf '%s"%s"\n' '-r:' "$dll"
  done
  printf '"%s"\n' "$(dirname "$0")/index.cs"
} > "$rsp"

DOTNET_CLI_TELEMETRY_OPTOUT=1 DOTNET_EnableDiagnostics=0 \
  "$dotnet_bin" "$roslyn/csc.dll" "@$rsp"
mv -f "$stage_out" "$out"
