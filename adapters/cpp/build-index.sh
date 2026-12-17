#!/bin/sh
# Run once on the operator's machine, never during a workspace query.
set -eu
llvm=${1:?usage: build-index.sh LLVM_PREFIX OUTPUT}
out=${2:?usage: build-index.sh LLVM_PREFIX OUTPUT}
llvm=$(CDPATH= cd -- "$llvm" && pwd -P)
compiler="$llvm/bin/clang++"
if [ ! -x "$compiler" ]; then
  echo "sirius-cpp-build-index: clang++ not found at $compiler (pass an LLVM prefix containing bin/clang++ and libclang headers)" >&2
  exit 1
fi
if [ ! -f "$llvm/include/clang-c/Index.h" ]; then
  echo "sirius-cpp-build-index: missing libclang header $llvm/include/clang-c/Index.h (install libclang-dev for this LLVM version or pass a matching LLVM_PREFIX)" >&2
  exit 1
fi
resources=$("$compiler" -print-resource-dir)
test -d "$resources/include"
"$compiler" -std=c++17 -O2 -Wall -Wextra -Werror -I"$llvm/include" \
  "-DSIRIUS_CLANG_RESOURCES=\"$resources\"" "$(dirname "$0")/index.cpp" \
  -L"$llvm/lib" -Wl,-rpath,"$llvm/lib" -lclang -o "$out"
