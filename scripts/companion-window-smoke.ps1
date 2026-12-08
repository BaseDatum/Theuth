<#
Companion window smoke (task 01a24e17): launches Theuth.Companion.exe as a user would and fails when the companion puts a blank
surface on the desktop, stops answering, or does not close.
  BLANK : a block of >= 400 samples (8 px grid) that changed at launch to ONE colour and does not hit-test to the companion. This is
          2.42's white island ghost: a hidden window's never-painted DWM surface, uniform #FFFFFFFF, that cannot be clicked, moved or closed.
  FROZEN: a companion top-level window that does not answer WM_NULL within 2 s (SendMessageTimeout, SMTO_ABORTIFHUNG).
  FRAME : (01a250a3-e715) the rail's live HWNDs, read with GetWindowLongPtr(GWL_STYLE) and GetClientRect/GetWindowRect: the pills window 'theuth rail' and the one-strip
          window 'theuth rail strip' must exist, and so must the dot window (class TheuthRailDot) when -CoverDot is given (it writes railCollapsedShape=dot to settings.json for
          the run and puts the original bytes back). Each must have no WS_DLGFRAME / WS_THICKFRAME / WS_BORDER and a client rect the size of its window rect.
  CLOSE : WM_CLOSE to the host window (class TheuthCompanionRail, the shell's close target) must end the process within 15 s.
One summary line plus reasons on stdout (and in -Out); exit 0 = pass, 1 = fail. Needs the logged-on desktop session (package-windows.ps1
runs it through an Interactive scheduled task when it is in session 0). Kills only the process it started.
#>
param([Parameter(Mandatory = $true)][string]$Exe, [int]$Seconds = 7, [string]$Out = '', [switch]$CoverDot)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing, System.Windows.Forms
if (-not ('CP.N' -as [type])) {
Add-Type -TypeDefinition @"
using System; using System.Text; using System.Runtime.InteropServices; using System.Collections.Generic;
namespace CP { public static class N {
  public delegate bool EnumProc(IntPtr h, IntPtr l);
  [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc p, IntPtr l);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetClassName(IntPtr h, StringBuilder s, int n);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetWindowText(IntPtr h, StringBuilder s, int n);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
  [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr h, out RECT r);
  [DllImport("user32.dll", EntryPoint="GetWindowLongPtrW")] public static extern IntPtr GetWindowLongPtr(IntPtr h, int i);
  public static long Style(IntPtr h){ return GetWindowLongPtr(h,-16).ToInt64() & 0xFFFFFFFFL; } // GWL_STYLE
  [DllImport("user32.dll")] public static extern IntPtr SendMessageTimeout(IntPtr h, uint m, IntPtr w, IntPtr l, uint f, uint t, out IntPtr r);
  [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr h, uint m, IntPtr w, IntPtr l);
  [DllImport("user32.dll")] public static extern IntPtr WindowFromPoint(PT p);
  [DllImport("user32.dll")] public static extern IntPtr GetAncestor(IntPtr h, uint f);
  [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr a, int x, int y, int cx, int cy, uint f);
  [DllImport("user32.dll")] public static extern void keybd_event(byte vk, byte sc, uint f, UIntPtr e);
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int L,T,R,B; }
  [StructLayout(LayoutKind.Sequential)] public struct PT { public int X,Y; }
  public static List<IntPtr> Of(uint pid) { var l = new List<IntPtr>(); EnumWindows((h,x)=>{ uint p; GetWindowThreadProcessId(h,out p); if(p==pid) l.Add(h); return true;}, IntPtr.Zero); return l; }
  public static string Cls(IntPtr h){var s=new StringBuilder(256);GetClassName(h,s,256);return s.ToString();}
  public static string Txt(IntPtr h){var s=new StringBuilder(256);GetWindowText(h,s,256);return s.ToString();}
  public static bool Responds(IntPtr h){IntPtr r; return SendMessageTimeout(h,0,IntPtr.Zero,IntPtr.Zero,2,2000,out r)!=IntPtr.Zero;}
  public static uint PidAt(int x,int y){ var p=new PT{X=x,Y=y}; var h=GetAncestor(WindowFromPoint(p),2); uint pid; GetWindowThreadProcessId(h,out pid); return pid; }
}}
"@
}
$vb = [System.Windows.Forms.SystemInformation]::VirtualScreen
$SX = $vb.X; $SY = $vb.Y; $SW = $vb.Width; $SH = $vb.Height
function Grab { $b = New-Object System.Drawing.Bitmap $SW,$SH; $g=[System.Drawing.Graphics]::FromImage($b); $g.CopyFromScreen($SX,$SY,0,0,$b.Size); $g.Dispose(); $b }
$fail = @(); $p = $null; $frameInfo = @(); $settingsPath = Join-Path $env:LOCALAPPDATA 'theuth\companion\settings.json'; $settingsBak = $null
try {
  if ($CoverDot) {
    if (Test-Path $settingsPath) { $settingsBak = [System.IO.File]::ReadAllBytes($settingsPath); $cfg = [System.Text.Encoding]::UTF8.GetString($settingsBak) | ConvertFrom-Json } else { $cfg = [pscustomobject]@{} }
    $cfg | Add-Member -NotePropertyName railCollapsedShape -NotePropertyValue 'dot' -Force
    $cfg | Add-Member -NotePropertyName railPills -NotePropertyValue $true -Force
    $cfg | Add-Member -NotePropertyName railPresence -NotePropertyValue 'alwaysSliver' -Force
    [System.IO.File]::WriteAllText($settingsPath, ($cfg | ConvertTo-Json -Depth 5), (New-Object System.Text.UTF8Encoding($false)))
  }
  $A = Grab
  $p = Start-Process -FilePath $Exe -PassThru
  Start-Sleep -Seconds $Seconds
  if ($p.HasExited) { $fail += "exited early with $($p.ExitCode)" }
  else {
    $B = Grab
    $wins = [CP.N]::Of([uint32]$p.Id)
    foreach ($h in $wins) { if (-not [CP.N]::Responds($h)) { $fail += ("FROZEN: '{0}' did not answer WM_NULL in 2 s" -f [CP.N]::Txt($h)) } }
    $chg=@{}; $pts=@{}
    for($x=4;$x -lt $SW;$x+=8){ for($y=4;$y -lt $SH;$y+=8){ $c=$B.GetPixel($x,$y).ToArgb(); if($c -ne $A.GetPixel($x,$y).ToArgb()){ $chg[$c]=1+$chg[$c]; if(-not $pts[$c]){$pts[$c]=New-Object System.Collections.ArrayList}; [void]$pts[$c].Add(@($x,$y)) } } }
    if ($chg.Count -gt 0) {
      $mode = ($chg.GetEnumerator() | Sort-Object Value -Descending | Select-Object -First 1)
      if ($mode.Value -ge 400) {
        $xs = $pts[$mode.Key] | ForEach-Object { $_[0] }; $ys = $pts[$mode.Key] | ForEach-Object { $_[1] }
        $gx0=($xs|Measure-Object -Minimum).Minimum+$SX; $gx1=($xs|Measure-Object -Maximum).Maximum+$SX; $gy0=($ys|Measure-Object -Minimum).Minimum+$SY; $gy1=($ys|Measure-Object -Maximum).Maximum+$SY
        $owner=[CP.N]::PidAt([int](($gx0+$gx1)/2),[int](($gy0+$gy1)/2))
        if ($owner -ne [uint32]$p.Id) {
          $near = foreach ($h in $wins) { $r = New-Object CP.N+RECT; [void][CP.N]::GetWindowRect($h,[ref]$r); if ([math]::Abs($r.L-$gx0) -lt 30 -and [math]::Abs($r.T-$gy0) -lt 30) { "'{0}' visible={1}" -f [CP.N]::Txt($h),[CP.N]::IsWindowVisible($h) } }
          $fail += ("BLANK: uniform #{0:X8} block ({1},{2})-({3},{4}), ~{5}k px, appeared at launch and hit-tests to pid {6}, not the companion; at the rect of {7}" -f $mode.Key,$gx0,$gy0,$gx1,$gy1,[int]($mode.Value*64/1000),$owner,($(if ($near) { $near -join ', ' } else { 'no companion window' })))
        }
      }
    }
    $A.Dispose(); $B.Dispose()
    # FRAME (01a250a3-e715): the live style and the client-vs-window size of the rail's own windows
    $badStyle = @{ WS_DLGFRAME = 0x00400000L; WS_THICKFRAME = 0x00040000L; WS_BORDER = 0x00800000L }
    $want = @(@{ Name = 'pills'; Title = 'theuth rail'; Cls = $null; Required = $true }, @{ Name = 'strip'; Title = 'theuth rail strip'; Cls = $null; Required = $true }, @{ Name = 'dot'; Title = $null; Cls = 'TheuthRailDot'; Required = [bool]$CoverDot })
    foreach ($w in $want) {
      $hs = @($wins | Where-Object { if ($w.Cls) { [CP.N]::Cls($_) -eq $w.Cls } else { [CP.N]::Txt($_) -eq $w.Title } })
      if ($hs.Count -eq 0) { if ($w.Required) { $fail += ("FRAME: no live '{0}' window ({1}) in the companion" -f $w.Name, $(if ($w.Cls) { 'class ' + $w.Cls } else { "title '" + $w.Title + "'" })) } else { $frameInfo += ("{0}: not present (run with -CoverDot)" -f $w.Name) }; continue }
      foreach ($h in $hs) {
        $st = [CP.N]::Style($h); $wr = New-Object CP.N+RECT; $cr = New-Object CP.N+RECT
        [void][CP.N]::GetWindowRect($h, [ref]$wr); [void][CP.N]::GetClientRect($h, [ref]$cr)
        $ww = $wr.R - $wr.L; $wh = $wr.B - $wr.T; $cw = $cr.R - $cr.L; $ch = $cr.B - $cr.T
        $set = @($badStyle.GetEnumerator() | Where-Object { ($st -band $_.Value) -ne 0 } | Sort-Object Name | ForEach-Object { '{0}(0x{1:X8})' -f $_.Key, $_.Value })
        $label = if ($w.Cls) { "class $($w.Cls)" } else { "'$($w.Title)'" }
        if ($set.Count -gt 0) { $fail += ("FRAME: {0} window {1} hwnd 0x{2:X} style=0x{3:X8} has {4}" -f $w.Name, $label, [int64]$h, $st, ($set -join ' + ')) }
        if ($cw -ne $ww -or $ch -ne $wh) { $fail += ("FRAME: {0} window {1} hwnd 0x{2:X} client {3}x{4} != window {5}x{6} (a non-client frame is present)" -f $w.Name, $label, [int64]$h, $cw, $ch, $ww, $wh) }
        $frameInfo += ("{0} {1}: style=0x{2:X8} client {3}x{4} window {5}x{6}" -f $w.Name, $label, $st, $cw, $ch, $ww, $wh)
      }
    }
    $hostw = $wins | Where-Object { [CP.N]::Cls($_) -eq 'TheuthCompanionRail' } | Select-Object -First 1
    if (-not $hostw) { $fail += 'CLOSE: no TheuthCompanionRail host window' }
    else { [void][CP.N]::PostMessage($hostw,0x10,[IntPtr]::Zero,[IntPtr]::Zero); if (-not $p.WaitForExit(15000)) { $fail += 'CLOSE: still running 15 s after WM_CLOSE' } }
  }
} catch { $fail += "error: $($_.Exception.Message)" }
finally {
  if ($p -and -not $p.HasExited) { Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue }
  if ($CoverDot -and $settingsBak) { Start-Sleep -Milliseconds 300; [System.IO.File]::WriteAllBytes($settingsPath, $settingsBak) }
  elseif ($CoverDot -and (Test-Path $settingsPath)) { Remove-Item $settingsPath -Force -ErrorAction SilentlyContinue }
}
$summary = if ($fail.Count -eq 0) { "companion window smoke: PASS (${Exe}: no blank surface, every window answered WM_NULL, rail windows frame-less, closed on WM_CLOSE)`n  " + ($frameInfo -join "`n  ") } else { "companion window smoke: FAIL ($Exe)`n  " + ($fail -join "`n  ") }
if ($Out) { $summary | Set-Content -Path $Out -Encoding utf8 }
$summary
exit ([int]($fail.Count -ne 0))
