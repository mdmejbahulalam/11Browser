# Builds the release-dist binary and produces dist\11browser-<version>-windows-x64.zip
# plus SHA256SUMS. Run after `. .\scripts\dev-env.ps1`.
param([string]$Version = "0.1.0")
$ErrorActionPreference = "Stop"
$ErrorActionPreference = "Continue"
cargo build --profile release-dist -p eleven-cli
if ($LASTEXITCODE -ne 0) { throw "build failed" }
$ErrorActionPreference = "Stop"
$out = Join-Path $PSScriptRoot "..\dist"
New-Item -ItemType Directory -Force $out | Out-Null
$stage = Join-Path $out "11browser-$Version"
Remove-Item -Recurse -Force $stage -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force $stage | Out-Null
$bin = Join-Path $env:CARGO_TARGET_DIR "release-dist\11browser.exe"
Copy-Item $bin $stage
Copy-Item (Join-Path $PSScriptRoot "..\LICENSE"), (Join-Path $PSScriptRoot "..\README.md") $stage
$zip = Join-Path $out "11browser-$Version-windows-x64.zip"
Remove-Item $zip -ErrorAction SilentlyContinue
Compress-Archive -Path "$stage\*" -DestinationPath $zip
$hash = (Get-FileHash $zip -Algorithm SHA256).Hash.ToLower()
"$hash  $(Split-Path $zip -Leaf)" | Set-Content (Join-Path $out "SHA256SUMS") -Encoding ascii
Write-Host "zip: $zip`nsha256: $hash"
