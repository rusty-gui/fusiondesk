# PowerShell 7. Run in a separate PowerShell process.
Push-Location (Join-Path $PSScriptRoot '..')
try {
$ErrorActionPreference='Stop'
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public class PinProbe{
 [DllImport("user32.dll")] public static extern IntPtr SendMessage(IntPtr h, uint m, IntPtr w, IntPtr l);
 [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h,out System.Drawing.Rectangle rect);
 [DllImport("user32.dll")] public static extern IntPtr GetDC(IntPtr h);
 [DllImport("user32.dll")] public static extern int ReleaseDC(IntPtr h,IntPtr dc);
 [DllImport("gdi32.dll")] public static extern uint GetPixel(IntPtr dc,int x,int y);
 [DllImport("user32.dll")] public static extern IntPtr FindWindow(string name,string title);
 [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h,out uint id);
 [DllImport("user32.dll")] public static extern IntPtr SetThreadDpiAwarenessContext(IntPtr ctx);
}
'@
[void][PinProbe]::SetThreadDpiAwarenessContext(-4)
$exe=Get-ChildItem .\target\debug\build\fusion-capture\*\out\fusion_capture-*.exe,.\target\debug\deps\fusion_capture-*.exe -ErrorAction SilentlyContinue | Sort-Object LastWriteTime -Descending | Select-Object -First 1
if(!$exe){throw 'no test binary'}
if([PinProbe]::FindWindow('FusionDeskPin','FusionDeskPin') -ne 0){throw 'other pin present'}
$p=Start-Process -WindowStyle Hidden -FilePath $exe.FullName -ArgumentList '--ignored','preview_generated_pin','--nocapture' -PassThru -RedirectStandardOutput (Join-Path $env:TEMP ("FusionDeskPin-"+[guid]::NewGuid()+".log"))
try{
Start-Sleep -Milliseconds 1350
$h=[PinProbe]::FindWindow('FusionDeskPin','FusionDeskPin')
[uint32]$owner=0
[void][PinProbe]::GetWindowThreadProcessId($h,[ref]$owner)
if($owner -ne $p.Id){throw "test window absent $owner"}
function Read-PinRect {
$r=New-Object System.Drawing.Rectangle
[void][PinProbe]::GetWindowRect($h,[ref]$r)
@($r.X,$r.Y,($r.Width-$r.X),($r.Height-$r.Y))
}
$rect=Read-PinRect
"pin geometry $rect"
if(($rect -join ',') -ne '138,138,360,180'){throw 'incorrect frame'}
$dc=[PinProbe]::GetDC($h)
try{
$colors=foreach($x in 0,1,2,357,358,359){[PinProbe]::GetPixel($dc,$x,60)}
"edge and content $colors"
if ($colors[0] -eq $colors[2] -or $colors[0] -ne $colors[5] -or $colors[2] -ne $colors[3]){throw 'pixel border'}
}finally{[void][PinProbe]::ReleaseDC($h,$dc)}
foreach($k in 39,187,48){
 [void][PinProbe]::SendMessage($h,256,$k,0)
 $rect=Read-PinRect
 "key $k geometry $rect"
 if(($k -eq 39 -and $rect[0] -ne 139) -or ($k -eq 187 -and $rect[2] -le 360) -or ($k -eq 48 -and $rect[2] -ne 360)){throw 'shortcut error'}
}
[void][PinProbe]::SendMessage($h,256,27,0)
if(!$p.WaitForExit(3000)){throw 'Esc failed'}
"pin exit $($p.ExitCode)"
}finally{if(!$p.HasExited){Stop-Process -Id $p.Id}}
} finally { Pop-Location }
