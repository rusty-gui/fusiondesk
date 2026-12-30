# PowerShell 7. Run in a separate PowerShell process.
Push-Location (Join-Path $PSScriptRoot '..')
try {
$env:FUSIONDESK_RPC_PORT='61976'; $ErrorActionPreference='Stop'
if (Get-NetTCPConnection -State Listen -LocalPort 61976 -ErrorAction SilentlyContinue) {throw 'port in use'}
$test=New-Item -ItemType Directory ("$env:TEMP\fusiondesk-smoke-"+[guid]::NewGuid())
$env:FUSIONDESK_CONFIG=Join-Path $test 'features.json'
$env:WEBVIEW2_USER_DATA_FOLDER=Join-Path $test 'webview'
'{"schema_version":1,"features":{"ocr.local":{"enabled":false},"capture.basic":{"enabled":true},"translate.selection":{"enabled":true}}}' | Set-Content $env:FUSIONDESK_CONFIG
'{"id":"demo","display":"Demo","version":"1.0","plugin_type":"translate"}' | Set-Content "$test\info.json"
'async function translate(text,from,to){return text + "!" + to;}' | Set-Content "$test\main.js"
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
$base='http://127.0.0.1:61976'
$headers=@{'X-FusionDesk-Token'=(Get-Content (Join-Path $test 'rpc-token') -Raw)}
function Check-Route([string]$route,[int]$expected,[string]$body='', [switch]$anon) {
$params=@{Uri="$base$route";SkipHttpErrorCheck=$true;TimeoutSec=5;NoProxy=$true}
if (!$anon) {$params.Headers=$headers}
if ($body) {$params.Method='POST'; $params.Body=$body; $params.ContentType='application/json'}
$res=Invoke-WebRequest @params
"$route $($res.StatusCode)"
if ($res.StatusCode -ne $expected) {throw "unexpected status $($res.Content)"}
}

Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public class FloatCheck {
 [DllImport("user32.dll")]public static extern int GetWindowLong(IntPtr h,int index);
 [DllImport("user32.dll")]public static extern bool GetLayeredWindowAttributes(IntPtr h,out uint key,out byte alpha,out uint flags);
 [DllImport("user32.dll")]public static extern IntPtr FindWindowEx(IntPtr parent,IntPtr last,string cls,string title);
 [DllImport("user32.dll")]public static extern uint GetWindowThreadProcessId(IntPtr hwnd,out uint pid);
 [DllImport("user32.dll")]public static extern bool PostMessage(IntPtr hwnd,int msg,int wp,int lp);
}
'@
$bytes=[IO.File]::ReadAllBytes($exe.FullName)
$sub=[BitConverter]::ToUInt16($bytes,([BitConverter]::ToInt32($bytes,60)+92))
"subsystem $sub"
if($sub -ne 2){throw 'console'}
if(Get-CimInstance Win32_Process -Filter "ParentProcessId=$($p.Id) AND Name='fusion-core.exe'"){throw 'unexpected popup'}
Check-Route '/feature/preset?id=full' 200
Check-Route /ui/command 200 '{"cmd":"set_shortcut","id":"input","key":"Ctrl+Alt+Shift+F9"}'
$keys=(Invoke-RestMethod -Uri "$base/ui/command" -Headers $headers -Method Post -ContentType application/json -Body '{"cmd":"shortcuts"}' -NoProxy).enabled
$binding=0x1000
foreach($r in $keys){if($r.id -eq 'input'){if(!$r.registered){throw 'input not registered'};break};if($r.active -and $r.key){$binding++}}
$h=[IntPtr]::Zero
do{
 $h=[FloatCheck]::FindWindowEx(-3,$h,'FusionDeskCore','FusionDeskCore')
 if($h -eq [intptr]::Zero -or (++$tries) -gt 10){throw 'test instance not found'}
 [uint32]$procId=0
 [void][FloatCheck]::GetWindowThreadProcessId($h,[ref]$procId)
}while ($procId -ne $p.Id)
[void][FloatCheck]::PostMessage($h,0x312,$binding,0)
Start-Sleep -Seconds 3
$ui=Get-CimInstance Win32_Process -Filter "ParentProcessId=$($p.Id) AND Name='fusion-core.exe'"|Where-Object CommandLine -Match 'role=ui'
if(!$ui){throw 'no popup on hotkey'}
$hwnd=(Get-Process -Id $ui.ProcessId).MainWindowHandle
$w=[System.Windows.Automation.AutomationElement]::FromHandle($hwnd)
function Read-Float { $w.FindAll([System.Windows.Automation.TreeScope]::Descendants,[System.Windows.Automation.Condition]::TrueCondition) }
function Find-Float([string]$name){Read-Float | Where-Object {$_.Current.Name -eq $name} | Select-Object -First 1}
function Toggle-Pin { (Find-Float '置顶').GetCurrentPattern([System.Windows.Automation.TogglePattern]::Pattern).Toggle();Start-Sleep -Milliseconds 500 }
"size $($w.Current.BoundingRectangle)"
Read-Float | ForEach-Object {"$($_.Current.ControlType.ProgrammaticName) $($_.Current.Name)"} | Select-Object -First 28
Toggle-Pin
if(!([FloatCheck]::GetWindowLong($hwnd,-20) -band 8)){throw 'topmost failed'}
"pin passed"
$slide=Find-Float '不透明度'
$slide.GetCurrentPattern([System.Windows.Automation.RangeValuePattern]::Pattern).SetValue(75)
Start-Sleep -Milliseconds 500
[uint32]$key=0;[byte]$alpha=0;[uint32]$flags=0
[void][FloatCheck]::GetLayeredWindowAttributes($hwnd,[ref]$key,[ref]$alpha,[ref]$flags)
"alpha $alpha"
if($alpha -ne 191){throw 'opacity failed'}
Toggle-Pin
if([FloatCheck]::GetWindowLong($hwnd,-20) -band 8){throw 'unpin failed'}
$entry=Find-Float '输入要翻译的文字'
$entry.GetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern).SetValue('Desk')
foreach($option in 'English','本机插件'){
 $combo=@(Read-Float|Where-Object {$_.Current.ControlType.ProgrammaticName -eq 'ControlType.ComboBox'})[[int]($option -ne 'English')]
 $combo.GetCurrentPattern([System.Windows.Automation.ExpandCollapsePattern]::Pattern).Expand()
 Start-Sleep -Milliseconds 400
 $item=$null
 for($i=0;$i -lt 12 -and !$item;$i++){
   $item=Find-Float $option
   if(!$item){Start-Sleep -Milliseconds 160}
   if($i -eq 5 -and !$item){$combo.GetCurrentPattern([System.Windows.Automation.ExpandCollapsePattern]::Pattern).Expand()}
 }
 if(!$item){$item=$combo.FindFirst([System.Windows.Automation.TreeScope]::Descendants,[System.Windows.Automation.PropertyCondition]::new([System.Windows.Automation.AutomationElement]::NameProperty,$option))}
 if($item){$item.GetSupportedPatterns()|ForEach-Object {$_.ProgrammaticName}}
 if(!$item){throw "missing option $option"}
 $item.GetCurrentPattern([System.Windows.Automation.SelectionItemPattern]::Pattern).Select()
 Start-Sleep -Milliseconds 850
}
if(!(Find-Float 'auto → en · 仅使用本机插件')){Read-Float|ForEach-Object {$_.Current.Name};throw 'offline not selected'}
$submit=Read-Float|Where-Object {$_.Current.Name -eq '翻译' -and $_.Current.ControlType.ProgrammaticName -eq 'ControlType.Button'}|Select-Object -First 1
$submit.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern).Invoke()
Start-Sleep -Seconds 2
if(!(Find-Float 'Desk!en')){Read-Float | ForEach-Object {$_.Current.Name};throw 'translation failed'}
"local input passed"
Check-Route /config 200
Start-Sleep -Seconds 1
$settings=Get-CimInstance Win32_Process -Filter "ParentProcessId=$($p.Id) AND Name='fusion-core.exe'"|Where-Object CommandLine -Match 'preferences'
if(!$settings -or $settings.ProcessId -eq $ui.ProcessId){throw 'expected independent settings'}
$preferences=(Get-Process -Id $settings.ProcessId).MainWindowHandle
if([FloatCheck]::GetWindowLong($preferences,-20) -band 0x80008){throw 'settings inherited pin or opacity'}
if(!(Find-Float 'Desk!en')){throw 'lost translator when opening settings'}
"independent settings passed"
Check-Route /input_translate 200
Start-Sleep -Seconds 1
if(!(Find-Float '输入要翻译的文字')){throw 'reopen failed'}
"reopened"
}finally{if(!$p.HasExited){Stop-Process -Id $p.Id};Get-Content (Join-Path $test 'err.log') -Tail 6}
}finally{Pop-Location}
