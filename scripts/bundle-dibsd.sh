#!/bin/sh
# Copy a built dibsd into every SDK package, so the test servers work without a Rust toolchain.
#   scripts/bundle-dibsd.sh target/x86_64-unknown-linux-musl/release/dibsd linux-x64
# The second argument is <os>-<arch>: linux|win|osx and x64|arm64. Run it once per platform before packing.
set -eu
bin=${1:?usage: bundle-dibsd.sh <path to dibsd> <os>-<arch>}
rid=${2:?usage: bundle-dibsd.sh <path to dibsd> <os>-<arch>}
name=$(basename "$bin")
root=$(cd "$(dirname "$0")/.." && pwd)
for dir in sdk/typescript/native sdk/python/dibs_lock/native sdk/java/src/main/resources/dibs-native sdk/dotnet/Dibs.Testing/native; do
  mkdir -p "$root/$dir/$rid"
  cp "$bin" "$root/$dir/$rid/$name"
  chmod +x "$root/$dir/$rid/$name"
  echo "$dir/$rid/$name"
done
