<#
  Smoke test for the Windows service. Run it in PowerShell as Administrator:

      powershell -ExecutionPolicy Bypass -File scripts\windows-service-smoke.ps1 [-Dir target\release]

  -Dir holds dibsd.exe and dibsd-service.exe (cargo build --release). It installs a service named
  "dibsd-smoke" on 127.0.0.1:17878, checks start, state kept across a stop and start, restart after the
  process is killed, and removal, then prints PASS or FAIL. Nothing is left behind.
#>
param([string]$Dir = "target\release")
$ErrorActionPreference = "Stop"
$name = "dibsd-smoke"
$port = 17878
$fails = @()

if (-not ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    Write-Host "FAIL: run this in a PowerShell opened as Administrator"; exit 1
}
$dir = (Resolve-Path $Dir).Path
$svc = Join-Path $dir "dibsd-service.exe"
if (-not (Test-Path $svc) -or -not (Test-Path (Join-Path $dir "dibsd.exe"))) {
    Write-Host "FAIL: $dir needs dibsd.exe and dibsd-service.exe (cargo build --release)"; exit 1
}
$data = Join-Path $env:TEMP "dibsd-smoke-data"
$log = Join-Path $env:TEMP "dibsd-smoke.log"
Remove-Item -Recurse -Force $data, $log -ErrorAction SilentlyContinue

function Call($json) {
    $c = New-Object System.Net.Sockets.TcpClient("127.0.0.1", $port)
    try {
        $s = $c.GetStream(); $s.ReadTimeout = 3000
        $w = New-Object System.IO.StreamWriter($s); $w.AutoFlush = $true
        $r = New-Object System.IO.StreamReader($s)
        $w.WriteLine($json)
        return ($r.ReadLine() | ConvertFrom-Json)
    } finally { $c.Close() }
}
function WaitPing($secs) {
    $end = (Get-Date).AddSeconds($secs)
    while ((Get-Date) -lt $end) {
        try { if ((Call '{"id":1,"op":"ping"}')) { return $true } } catch { Start-Sleep -Milliseconds 300 }
    }
    return $false
}
function Quiet($exe, $arguments) {
    # A native program that writes to stderr is an error under -ErrorAction Stop; here that is expected.
    $old = $ErrorActionPreference; $ErrorActionPreference = "Continue"
    try { & $exe @arguments 2>&1 | Out-Null } finally { $ErrorActionPreference = $old }
}
function Check($what, $ok) {
    if ($ok) { Write-Host "  ok    $what" } else { Write-Host "  FAIL  $what"; $script:fails += $what }
}

try {
    Quiet $svc @("uninstall", "--name", $name)
    & $svc install --name $name --log $log -- --listen "127.0.0.1:$port" --data $data --snapshot-ms 100
    Check "install" ($LASTEXITCODE -eq 0)
    Check "registered to start at boot" ((Get-Service $name).StartType -eq "Automatic")

    Start-Service $name
    Check "starts and answers ping" (WaitPing 15)

    $a = Call '{"id":2,"op":"acquire","key":"smoke/1","actor":{"id":"alice","kind":"code"},"window_ms":600000}'
    Check "acquire is granted" ($a.result -eq "owner")
    Start-Sleep -Milliseconds 600   # a snapshot every 100 ms

    Stop-Service $name
    Check "stops" ((Get-Service $name).Status -eq "Stopped")
    Start-Service $name
    Check "starts again" (WaitPing 15)
    $s = Call '{"id":3,"op":"status","key":"smoke/1"}'
    Check "the claim survived stop and start" ($s.record.owner.token -eq $a.token)

    Get-Process dibsd -ErrorAction SilentlyContinue | Where-Object { $_.Path -like "$dir*" } | Stop-Process -Force
    Start-Sleep -Seconds 1
    Check "service restarts the server after it is killed (within 30 s)" (WaitPing 30)

    Stop-Service $name -ErrorAction SilentlyContinue
    & $svc uninstall --name $name
    Check "uninstall" ($LASTEXITCODE -eq 0)
    # A deleted service can linger as "marked for deletion" for a moment while handles close.
    $gone = $false
    for ($i = 0; $i -lt 10 -and -not $gone; $i++) {
        $gone = $null -eq (Get-Service $name -ErrorAction SilentlyContinue)
        if (-not $gone) { Start-Sleep -Milliseconds 500 }
    }
    Check "service is gone" $gone
} catch {
    Write-Host "  FAIL  $($_.Exception.Message)"; $fails += $_.Exception.Message
} finally {
    if (Get-Service $name -ErrorAction SilentlyContinue) {
        Stop-Service $name -ErrorAction SilentlyContinue
        Quiet $svc @("uninstall", "--name", $name)
    }
    Remove-Item -Recurse -Force $data -ErrorAction SilentlyContinue
}
Write-Host ""
if (Test-Path $log) { Write-Host "--- service log ---"; Get-Content $log | Select-Object -Last 15 }
if ($fails.Count -eq 0) { Write-Host "PASS" } else { Write-Host "FAIL ($($fails.Count)): $($fails -join '; '); the service log is $log"; exit 1 }
