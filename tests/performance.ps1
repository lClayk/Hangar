# Called by the Check workflow for each checkout, using the same test profile as CI.
# Comparisons are meaningful within one run. These are not release-build timings.
$ErrorActionPreference = 'Stop'
Write-Output "Benchmarking $(git rev-parse HEAD)"
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
cargo test --locked -p hangar-sync --test perf -- --ignored --nocapture --test-threads=1
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
cargo test --locked -p hangar-server edit_large_place -- --ignored --nocapture --test-threads=1
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
cargo test --locked -p hangar -- --ignored --nocapture --test-threads=1 snapshot_cost studio_call_overhead
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
