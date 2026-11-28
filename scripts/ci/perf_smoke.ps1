# perf_smoke: compare an OLD and a NEW 11browser binary on the same machine.
# Runs are interleaved (old, new, old, new, ...) so drift hits both equally.
# Reports min / median / p90 wall time (ms) and peak RSS (MiB) per case, and
# marks a difference as noise when it is under the noise floor (default 10%).
#
#   .\scripts\ci\perf_smoke.ps1 -Old C:\path\old.exe -New F:\11browser-target\release\11browser.exe
param(
  [Parameter(Mandatory)][string]$Old,
  [Parameter(Mandatory)][string]$New,
  [int]$Runs = 15,
  [double]$NoiseFloor = 0.10,
  [int]$Port = 18931
)
$ErrorActionPreference = "Stop"

function Nest([int]$n) { ("<div>" * $n) + "x" + ("</div>" * $n) }
$pages = @{
  "/static"   = "<html><body><h1>Hello</h1><p>" + ("lorem ipsum " * 400) + "</p></body></html>"
  "/script"   = "<body><ul id=l></ul><script>for(var i=0;i<500;i++){var e=document.createElement('li');e.textContent=i;document.getElementById('l').appendChild(e)}</script>"
  "/depth4"   = Nest 4
  "/depth32"  = Nest 32
  "/depth128" = Nest 128
  "/depth300" = Nest 300
}
$cases = @(
  @{ Name = "fetch static text";   Path = "/static";   Args = @("--dump", "text") },
  @{ Name = "fetch script dom";    Path = "/script";   Args = @("--js", "--dump", "text") },
  @{ Name = "parse depth 4";       Path = "/depth4";   Args = @("--dump", "text") },
  @{ Name = "parse depth 32";      Path = "/depth32";  Args = @("--dump", "text") },
  @{ Name = "parse depth 128";     Path = "/depth128"; Args = @("--dump", "text") },
  @{ Name = "parse depth 300";     Path = "/depth300"; Args = @("--dump", "text") }
)

$listener = [System.Net.HttpListener]::new()
$listener.Prefixes.Add("http://127.0.0.1:$Port/")
$listener.Start()
$job = [powershell]::Create().AddScript({
  param($l, $pages)
  while ($l.IsListening) {
    try { $ctx = $l.GetContext() } catch { break }
    $body = $pages[$ctx.Request.Url.AbsolutePath]
    if ($null -eq $body) { $ctx.Response.StatusCode = 404; $body = "nope" }
    $bytes = [Text.Encoding]::UTF8.GetBytes($body)
    $ctx.Response.ContentType = "text/html; charset=utf-8"
    $ctx.Response.OutputStream.Write($bytes, 0, $bytes.Length)
    $ctx.Response.Close()
  }
}).AddArgument($listener).AddArgument($pages)
$null = $job.BeginInvoke()

function Measure-Run([string]$exe, $case) {
  $psi = [Diagnostics.ProcessStartInfo]::new($exe)
  # Windows PowerShell 5.1 (.NET Framework) has no ArgumentList; none of the arguments need quoting.
  $psi.Arguments = (@("--allow-private-network", "fetch", "-q") + $case.Args + @("http://127.0.0.1:$Port$($case.Path)")) -join " "
  $psi.RedirectStandardOutput = $true
  $psi.RedirectStandardError = $true
  $psi.UseShellExecute = $false
  $sw = [Diagnostics.Stopwatch]::StartNew()
  $p = [Diagnostics.Process]::Start($psi)
  $null = $p.StandardOutput.ReadToEndAsync()
  $null = $p.StandardError.ReadToEndAsync()
  $peak = 0
  while (-not $p.WaitForExit(5)) {
    try { $p.Refresh(); if ($p.PeakWorkingSet64 -gt $peak) { $peak = $p.PeakWorkingSet64 } } catch {}
  }
  $sw.Stop()
  [pscustomobject]@{ Ms = $sw.Elapsed.TotalMilliseconds; Rss = $peak / 1MB; Exit = $p.ExitCode }
}
function Pct($v, [double]$q) { $s = $v | Sort-Object; $s[[Math]::Min($s.Count - 1, [int][Math]::Floor($q * $s.Count))] }

$failed = $false
try {
  "{0,-20} {1,-4} {2,8} {3,8} {4,8} {5,9}" -f "case", "bin", "min ms", "med ms", "p90 ms", "RSS MiB"
  foreach ($c in $cases) {
    $res = @{ old = @(); new = @() }
    $null = Measure-Run $Old $c; $null = Measure-Run $New $c   # warm-up
    for ($i = 0; $i -lt $Runs; $i++) {
      foreach ($k in "old", "new") {
        $r = Measure-Run $(if ($k -eq "old") { $Old } else { $New }) $c
        if ($r.Exit -ne 0) { Write-Warning "$($c.Name) [$k] exit $($r.Exit)"; $failed = $true }
        $res[$k] += $r
      }
    }
    $med = @{}
    foreach ($k in "old", "new") {
      $ms = $res[$k].Ms; $rss = ($res[$k].Rss | Measure-Object -Maximum).Maximum
      $med[$k] = Pct $ms 0.5
      "{0,-20} {1,-4} {2,8:N1} {3,8:N1} {4,8:N1} {5,9:N1}" -f $c.Name, $k, ($ms | Measure-Object -Minimum).Minimum, $med[$k], (Pct $ms 0.9), $rss
    }
    $d = ($med.new - $med.old) / $med.old
    $verdict = if ([Math]::Abs($d) -lt $NoiseFloor) { "noise" } elseif ($d -gt 0) { "SLOWER" } else { "faster" }
    "{0,-20} delta {1:P1} ({2})" -f "", $d, $verdict
    if ($verdict -eq "SLOWER") { $failed = $true }
  }
} finally {
  $listener.Stop(); $listener.Close()
}
if ($failed) { Write-Error "perf_smoke: regression or failed run"; exit 1 }
