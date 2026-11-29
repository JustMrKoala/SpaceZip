#!/bin/bash
# Runs the cross-compiled spacezip test binaries on Linux file systems (for WSL).
# Build first on Windows:
#   $env:CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER = "rust-lld"
#   cargo test --target x86_64-unknown-linux-musl --no-default-features --no-run
# Then: wsl -d Ubuntu -- bash bench/linux_tests.sh   (from the project folder)
root="$(cd "$(dirname "$0")/.." && pwd)"
p="$root/target/x86_64-unknown-linux-musl/debug"
cd /tmp
# Test binaries have no extension. Take those of the latest build: written
# within two minutes of the newest one (older builds stay behind in deps/).
candidates=$(ls "$p"/deps/ | grep -v '\.' )
newest=0
for f in $candidates; do t=$(stat -c %Y "$p/deps/$f"); [ "$t" -gt "$newest" ] && newest=$t; done
bins=""
for f in $candidates; do
  t=$(stat -c %Y "$p/deps/$f")
  [ "$t" -ge $((newest - 120)) ] && bins="$bins $p/deps/$f"
done
for fs in /tmp /var/tmp; do
  d=$fs/spacezip-tests
  rm -rf "$d"; mkdir -p "$d"
  echo "=== $fs ($(stat -f -c %T $fs))"
  for t in $bins; do
    out=$(SPACEZIP_TEST_TMP=$d SPACEZIP_TEST_BIN=$p/spacezip SPACEZIP_TEST_ROOT=$root "$t" --test-threads=4 2>&1)
    echo "$out" | grep -q 'test result' || continue   # not a test binary
    echo "--- $(basename "$t")"
    echo "$out" | grep -E 'test result|FAILED|panicked'
  done
  rm -rf "$d"
done
