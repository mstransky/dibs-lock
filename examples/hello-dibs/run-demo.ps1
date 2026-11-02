# Starts dibsd and the demo app. Ctrl+C stops the app; dibsd is stopped on exit.
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$root = Resolve-Path (Join-Path $here "..\..")
Push-Location $root
cargo build -p dibsd
if ($LASTEXITCODE -ne 0) { Pop-Location; exit 1 }
$exe = Join-Path $root "target\debug\dibsd.exe"
$dibsd = Start-Process -FilePath $exe -ArgumentList "--listen","127.0.0.1:7878","--data",(Join-Path $here "data-demo") -PassThru -NoNewWindow
try {
    Start-Sleep -Seconds 1
    Write-Host "Open http://localhost:5080/?actor=Alice  (and ?actor=Bob, ?actor=Carol)"
    Set-Location (Join-Path $here "app")
    dotnet run
} finally {
    if (-not $dibsd.HasExited) { Stop-Process -Id $dibsd.Id -Force }
    Pop-Location
}
