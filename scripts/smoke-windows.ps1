# PowerShell 7, on Windows with WebView2. Run after building the release binary.
# Opens temporary FusionDesk windows. Uses the same port as the packaged launcher.
$ErrorActionPreference='Stop'
Push-Location (Join-Path $PSScriptRoot '..')
$vars='FUSIONDESK_RPC_PORT','FUSIONDESK_CONFIG','WEBVIEW2_USER_DATA_FOLDER','FUSIONDESK_POTEXT','FUSIONDESK_POTEXT_SHA256'
$previous=@{}
foreach ($key in $vars) {$previous[$key]=[Environment]::GetEnvironmentVariable($key,'Process')}
try {
$env:FUSIONDESK_RPC_PORT='61973'; $ErrorActionPreference='Stop'
if (Get-NetTCPConnection -State Listen -LocalPort 61973 -ErrorAction SilentlyContinue) {throw 'port in use'}
$test=New-Item -ItemType Directory ("$env:TEMP\FusionDesk-smoke-"+[guid]::NewGuid())
$env:FUSIONDESK_CONFIG=Join-Path $test 'features.json'
$env:WEBVIEW2_USER_DATA_FOLDER=Join-Path $test 'webview'
'{"schema_version":1,"features":{"ocr.local":{"enabled":false},"capture.basic":{"enabled":true},"translate.selection":{"enabled":true}}}' | Set-Content $env:FUSIONDESK_CONFIG
'{"id":"demo","display":"Demo","version":"1.0","plugin_type":"translate"}' | Set-Content "$test\info.json"
'async function translate(text,from,to){return text + "!";}' | Set-Content "$test\main.js"
Compress-Archive -Path "$test\info.json","$test\main.js" -DestinationPath "$test\demo.zip"
Copy-Item "$test\demo.zip" "$test\demo.potext"
$env:FUSIONDESK_POTEXT="$test\demo.potext"
$env:FUSIONDESK_POTEXT_SHA256=(Get-FileHash "$test\demo.potext").Hash
$exe=Get-Item .\target\release\fusion-core.exe
"size $($exe.Length)"
$p=Start-Process -FilePath $exe.FullName -WindowStyle Hidden -PassThru -RedirectStandardError (Join-Path $test 'err.log')
try {
Start-Sleep -Seconds 2
if ($p.HasExited) { throw 'core exited' }
$p.Refresh(); "core working set bytes $($p.WorkingSet64)"
$base='http://127.0.0.1:61973'
$headers=@{'X-FusionDesk-Token'=(Get-Content (Join-Path $test 'rpc-token') -Raw)}
function Check-Route([string]$route,[int]$expected,[string]$body='', [switch]$anon) {
$params=@{Uri="$base$route";SkipHttpErrorCheck=$true;TimeoutSec=5;NoProxy=$true}
if (!$anon) {$params.Headers=$headers}
if ($body) {$params.Method='POST'; $params.Body=$body; $params.ContentType='application/json'}
$res=Invoke-WebRequest @params
"$route $($res.StatusCode)"
if ($res.StatusCode -ne $expected) {throw "unexpected status $($res.Content)"}
}
Check-Route /health 200 -anon
Check-Route /feature/list 401 -anon
Check-Route /feature/list 200
Check-Route '/feature/disable?id=translate.selection' 200
Check-Route /input_translate 403
Check-Route /selection_translate 403
Check-Route /translate 403 '{}'
Check-Route '/feature/enable?id=translate.selection' 200
Check-Route /translate 400 '{}'
Check-Route '/theme/set?id=unknown' 400
Check-Route '/theme/set?id=default-light' 200
Check-Route /ui/mode 200 '{"mode":"strict"}'
$cfg=Get-Content $env:FUSIONDESK_CONFIG -Raw | ConvertFrom-Json
if ($cfg.memory_profile -ne 'strict' -or $cfg.theme_id -ne 'default-light') { throw 'persistence' }
Check-Route /record_status 200
foreach ($r in '/scroll','/barcode','/record_toggle','/pin_window','/ocr_recognize'){Check-Route $r 403}
Check-Route '/feature/preset?id=full' 200
Check-Route '/theme/set?id=pure-flat' 200
Check-Route /ui/command 200 '{"cmd":"vocab","original":"hello","text":"world"}'
if ((Get-Content "$test\vocabulary.tsv" -Raw).Trim() -ne "hello$([char]9)world"){throw 'vocabulary'}
$demo=Invoke-WebRequest -Uri "$base/translate" -Headers $headers -Method Post -Body '{"instance":"potext@local","text":"hi"}' -ContentType application/json -NoProxy -TimeoutSec 10
$demo.Content
if (!$demo.Content.Contains('hi!')) {throw 'plugin'}
Check-Route '/feature/disable?id=plugin.potext' 200
Check-Route /translate 403 '{"instance":"potext@local","text":"hi"}'
Check-Route '/feature/disable?id=ocr.local' 200
Check-Route /ocr_translate 403
Check-Route '/feature/preset?id=full' 200
Check-Route /config 200
Start-Sleep -Seconds 3
function Get-UiChild {Get-CimInstance Win32_Process -Filter "ParentProcessId=$($p.Id) AND Name='fusion-core.exe'" | Where-Object CommandLine -Match 'role=ui'}
$one=Get-UiChild
if (!$one) {throw 'UI missing'}
Check-Route /skin_editor 200
Start-Sleep -Milliseconds 500
Check-Route /input_translate 200
Start-Sleep -Seconds 1
$two=@(Get-UiChild)
if ($two.Count -ne 1 -or $one.ProcessId -ne $two[0].ProcessId) {throw 'reuse failed'}
$ui=Get-Process -Id $one.ProcessId
"reused UI PID $($ui.Id) title $($ui.MainWindowTitle)"
if (!$ui.CloseMainWindow() -or !$ui.WaitForExit(4000)) {throw 'strict exit failed'}
"strict exit passed"
foreach($mode in 'balanced','warm'){
 Check-Route /ui/mode 200 ('{"mode":"'+$mode+'"}')
 Check-Route /config 200
 Start-Sleep -Seconds 3
 $u=Get-Process -Id (Get-UiChild).ProcessId
 $timer=[Diagnostics.Stopwatch]::StartNew()
 if (!$u.CloseMainWindow()){throw 'popup close'}
 if($mode -eq 'balanced'){
 if (!$u.WaitForExit(51000)) {throw 'balanced retention'}
 "balanced exit ms $($timer.ElapsedMilliseconds)"
 if ($timer.ElapsedMilliseconds -lt 43000){throw 'exited early'}
 }else{
 if ($u.WaitForExit(48000)){throw 'warm exited early'}
 Check-Route /config 200
 Start-Sleep -Seconds 1
 if ((Get-UiChild).ProcessId -ne $u.Id){throw 'warm reuse failed'}
 "warm retained and reused"
 }
 $p.Refresh(); "$mode core bytes $($p.WorkingSet64)"
}

} finally {
if (!$p.HasExited) {Stop-Process -Id $p.Id; $p.WaitForExit()}
Get-Content (Join-Path $test 'err.log') -Tail 8
}
} finally {
 foreach ($key in $vars){[Environment]::SetEnvironmentVariable($key,$previous[$key],'Process')}
 Pop-Location
}
