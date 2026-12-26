#!/bin/bash
# Packs the test executables `cargo xwin test --no-run` built, with what they read and how to run
# them, into windows-tests.tzst for check.yml's Windows job.
set -euo pipefail
out=windows-tests
rm -rf $out
mkdir -p $out/crates/sync/tests
cp -R crates/sync/tests/fixtures $out/crates/sync/tests/
cp tests/windows.ps1 $out/run.ps1
cargo xwin test --workspace --locked --no-run --target x86_64-pc-windows-msvc --message-format json |
    jq -r 'select(.executable != null and .profile.test) | [.executable, .manifest_path] | @tsv' |
    while read -r exe manifest; do
        crate=$(basename "$(dirname "$manifest")")
        mkdir -p "$out/crates/$crate"
        cp "$exe" "$out/crates/$crate/"
    done
tar cf - $out | zstd -T0 -3 > $out.tzst
