# Runs every test executable pack_windows.sh packed, from its crate's folder as `cargo test` does.
$tests = Get-ChildItem "$PSScriptRoot/crates/*/*.exe"
if (!$tests) { throw 'No tests were packed' }
$failed = foreach ($test in $tests) {
    Write-Host "Running $($test.Directory.Name)/$($test.Name)"
    $env:CARGO_MANIFEST_DIR = $test.DirectoryName
    Push-Location $test.DirectoryName
    & $test.FullName | Out-Host
    if ($LASTEXITCODE -ne 0) { "$($test.Directory.Name)/$($test.Name)" }
    Pop-Location
}
if ($failed) { throw "Failed: $($failed -join ', ')" }
