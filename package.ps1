# Builds the Windows x64 download from the release executables, the way updates.rs expects it: the
# exes at the zip's root, and SHA256SUMS.txt beside it. release.yml shows the build. Needs cargo-about,
# unless -Notices names the crates' licenses it already generated.
param([string]$Notices)
$ErrorActionPreference = 'Stop'
$root = $PSScriptRoot
$version = ((cargo metadata --no-deps --format-version 1 --manifest-path "$root\Cargo.toml" | ConvertFrom-Json).packages |
    Where-Object name -eq 'hangar').version
$target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { "$root\target" }
$out = "$root\dist"
$bundle = "$out\Hangar"
$licenses = "$bundle\licenses"
if (Test-Path $out) { Remove-Item -Recurse -Force $out }
New-Item -ItemType Directory -Force $licenses | Out-Null

foreach ($exe in 'Hangar', 'HangarMCP', 'hangar-sync') { Copy-Item "$target\release\$exe.exe" $bundle }
Copy-Item "$root\README.md", "$root\LICENSE", "$root\PRIVACY.md" $bundle

if ($Notices) { Copy-Item $Notices "$licenses\rust-crates.txt" } else {
    cargo about generate --locked --workspace --manifest-path "$root\Cargo.toml" -o "$licenses\rust-crates.txt" "$root\about.hbs"
    if ($LASTEXITCODE -ne 0) { throw 'cargo about failed' }
}
Copy-Item "$root\crates\app\assets\fonts\Inter-LICENSE.txt" $licenses
# The Studio plugin's MPL-2.0 modules are embedded in the executables; ship their source alongside.
Copy-Item -Recurse "$root\crates\server\bridge" "$licenses\bridge"

$zip = "$out\Hangar-$version-windows-x64.zip"
Compress-Archive -Path "$bundle\*" -DestinationPath $zip
$hash = (Get-FileHash -Algorithm SHA256 $zip).Hash.ToLower()
Set-Content -Encoding ascii "$out\SHA256SUMS.txt" "$hash  $(Split-Path -Leaf $zip)"
Write-Host ("Built {0} ({1:N1} MB)" -f (Split-Path -Leaf $zip), ((Get-Item $zip).Length / 1MB))
