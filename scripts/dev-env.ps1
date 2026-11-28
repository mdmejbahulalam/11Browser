# Dot-source this in PowerShell: . .\scripts\dev-env.ps1
# Loads the MSVC build environment (link.exe, Windows SDK) and sets the target dir.
$vcvars = 'F:\elevenconnect-target\vs\install\VC\Auxiliary\Build\vcvars64.bat'
cmd /c "`"$vcvars`" >nul 2>&1 && set" | ForEach-Object {
  if ($_ -match '^([^=]+)=(.*)$') { Set-Item -Path "env:$($Matches[1])" -Value $Matches[2] }
}
$env:CARGO_TARGET_DIR = 'F:\11browser-target'
Write-Host "MSVC env loaded. CARGO_TARGET_DIR=$env:CARGO_TARGET_DIR"
