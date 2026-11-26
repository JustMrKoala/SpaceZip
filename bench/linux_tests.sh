#!/bin/bash
# Runs the cross-compiled spacezip test binaries on Linux file systems (for WSL).
# Build first on Windows:
#   $env:CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER = "rust-lld"
#   cargo test --target x86_64-unknown-linux-musl --no-default-features --no-run
# Then: wsl -d Ubuntu -- bash bench/linux_tests.sh   (from the project folder)
p="$(cd "$(dirname "$0")/.." && pwd)/target/x86_64-unknown-linux-musl/debug"
cd /tmp
for fs in /tmp /var/tmp; do
  d=$fs/spacezip-tests
  rm -rf "$d"; mkdir -p "$d"
  echo "=== $fs ($(stat -f -c %T $fs))"
  for t in "$p"/deps/spacezip-* "$p"/deps/cli-* "$p"/deps/context_menu-* "$p"/deps/extract-*; do
    case "$t" in *.d) continue;; esac
    [ -x "$t" ] || continue
    echo "--- $(basename "$t")"
    SPACEZIP_TEST_TMP=$d SPACEZIP_TEST_BIN=$p/spacezip "$t" --test-threads=4 2>&1 | grep -E 'test result|FAILED|panicked|running' || true
  done
  rm -rf "$d"
done
