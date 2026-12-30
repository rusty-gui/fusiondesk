# Measure FusionDesk RSS/latency on Windows. Usage: .\scripts\measure.ps1
$p = Start-Process .\fusion-core.exe -PassThru
Start-Sleep 1
$proc = Get-Process -Id $p.Id
"core pid=$($p.Id) rss_mb=$([math]::Round($proc.WorkingSet64/1MB,2))"
Measure-Command { Invoke-RestMethod http://127.0.0.1:60828/health } | ForEach-Object { "health_ms=$($_.TotalMilliseconds)" }
Stop-Process -Id $p.Id
"core exited; check Task Manager that no worker remains"
