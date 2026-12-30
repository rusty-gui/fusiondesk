# PowerShell 7. Run in a separate PowerShell process.
Push-Location (Join-Path $PSScriptRoot '..')
try {
$env:FUSIONDESK_RPC_PORT='61975'; $ErrorActionPreference='Stop'
if (Get-NetTCPConnection -State Listen -LocalPort 61975 -ErrorAction SilentlyContinue) {throw 'port in use'}
$test=New-Item -ItemType Directory ("$env:TEMP\fusiondesk-smoke-"+[guid]::NewGuid())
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
$base='http://127.0.0.1:61975'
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
Check-Route /ui/command 400 '{"cmd":"set_shortcut","id":"config","key":"X"}'
Check-Route /ui/command 200 '{"cmd":"set_shortcut","id":"config","key":"Ctrl+Alt+Shift+F7"}'

Check-Route /ui/command 400 '{"cmd":"set_shortcut","id":"config","key":"Ctrl+Alt+Shift+R"}'
function Get-KeyRows { (Invoke-RestMethod -Uri "$base/ui/command" -Headers $headers -Method Post -ContentType application/json -Body '{"cmd":"shortcuts"}' -NoProxy).enabled }
Check-Route /ui/command 200 '{"cmd":"set_shortcut","id":"capture.basic","key":"Ctrl+Alt+Shift+F8"}'
$rows=Get-KeyRows
if ($rows.Count -ne 16 -or !($rows|Where-Object {$_.id -eq 'capture.basic' -and $_.registered -and $_.key -eq 'Ctrl+Alt+Shift+F8'})){throw 'registration failed'}
Check-Route /ui/command 400 '{"cmd":"set_shortcut","id":"input","key":"SHIFT+Ctrl+Alt+F8"}'
Check-Route '/feature/disable?id=capture.basic' 200
if(($null -ne ((Get-KeyRows)|Where-Object {$_.id -eq 'capture.basic' -and $_.registered}))){throw 'disabled binding'}
Check-Route '/feature/preset?id=full' 200
if(!((Get-KeyRows)|Where-Object {$_.id -eq 'capture.basic' -and $_.registered -and $_.key -eq 'Ctrl+Alt+Shift+F8'})){throw 'lost binding'}
Check-Route /ui/command 200 '{"cmd":"set_shortcut","id":"capture.basic","key":""}'
if(((Get-KeyRows)|Where-Object {$_.id -eq 'capture.basic' -and $_.registered})){throw 'clear failed'}
"shortcut tests passed"
Check-Route /config 200
Start-Sleep -Seconds 3
function Get-UiChild {Get-CimInstance Win32_Process -Filter "ParentProcessId=$($p.Id) AND Name='fusion-core.exe'" | Where-Object CommandLine -Match 'role=ui'}
$one=Get-UiChild
if (!$one) {throw 'UI missing'}
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
$win=[System.Windows.Automation.AutomationElement]::FromHandle((Get-Process -Id $one.ProcessId).MainWindowHandle)
function Read-Panel { $win.FindAll([System.Windows.Automation.TreeScope]::Descendants,[System.Windows.Automation.Condition]::TrueCondition) }
function Open-PanelTab([string]$title){
 $btn=Read-Panel|Where-Object {$_.Current.Name -eq $title -and $_.Current.ControlType.ProgrammaticName -eq 'ControlType.Button'}|Select-Object -First 1
 if(!$btn){Read-Panel|ForEach-Object {$_.Current.Name}|Select-Object -First 20; throw "missing $title"}
 $patternNames=$btn.GetSupportedPatterns() | ForEach-Object {$_.ProgrammaticName}
 "patterns $patternNames"
 if('TogglePatternIdentifiers.Pattern' -in $patternNames){$btn.GetCurrentPattern([System.Windows.Automation.TogglePattern]::Pattern).Toggle()}else{$btn.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern).Invoke()}
 Start-Sleep -Milliseconds 950
}
Open-PanelTab '快捷键'
$names=Read-Panel|ForEach-Object {$_.Current.Name}
$names|Where-Object {$_}|Select-Object -First 16
if('全局快捷键' -notin $names -or '区域录屏' -notin $names){throw 'missing keys'}
Open-PanelTab '功能'
if(!((Read-Panel)|Where-Object {$_.Current.ControlType.ProgrammaticName -eq 'ControlType.CheckBox'})){throw 'missing checkboxes'}
Open-PanelTab '截图'
if('保存截图设置' -notin (Read-Panel|ForEach-Object {$_.Current.Name})){throw 'missing capture preferences'}
"settings tabs verified"
Open-PanelTab '常规'
if('完整按需' -notin (Read-Panel|ForEach-Object {$_.Current.Name})){throw 'preset missing'}
Check-Route /skin_editor 200
Start-Sleep -Milliseconds 500
Check-Route /input_translate 200
Start-Sleep -Seconds 1
$two=@(Get-UiChild)
if ($two.Count -ne 2 -or $one.ProcessId -notin $two.ProcessId) {throw 'independent windows failed'}
$ui=Get-Process -Id $one.ProcessId
"reused UI PID $($ui.Id) title $($ui.MainWindowTitle)"
if (!$ui.CloseMainWindow() -or !$ui.WaitForExit(4000)) {throw 'strict exit failed'}
"strict exit passed"
} finally {if (!$p.HasExited){Stop-Process -Id $p.Id};Get-Content (Join-Path $test 'err.log') -Tail 8}
} finally { Pop-Location }
