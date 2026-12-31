# Run on an unlocked, isolated Windows desktop with no existing Rolling Pin
# session. The PNG fixture should be opaque, wider than tall, and have
# different colors on its left and right sides. This test moves the pointer.
# An occupied clipboard is left alone. Start with it empty to test Copy.
#Requires -Version 5.1
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Bin,
    [Parameter(Mandatory)][string]$Image,
    [Parameter(Mandatory)][string]$Jpeg
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if ($env:OS -ne 'Windows_NT' -or ![Environment]::UserInteractive) {
    throw 'Run this test in an interactive Windows session.'
}
$exe = (Resolve-Path -LiteralPath (Join-Path $Bin 'rolling-pin.exe')).ProviderPath
$Image = (Resolve-Path -LiteralPath $Image).ProviderPath
$Jpeg = (Resolve-Path -LiteralPath $Jpeg).ProviderPath

if (-not ('PinProbe' -as [type])) {
    Add-Type -ReferencedAssemblies System.Drawing -TypeDefinition @'
using System;
using System.Drawing;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;

public static class PinProbe {
    [StructLayout(LayoutKind.Sequential)] public struct Point { public int X,Y; }
    [StructLayout(LayoutKind.Sequential)] public struct Rect { public int Left,Top,Right,Bottom; }
    delegate bool Visitor(IntPtr window, IntPtr param);
    [DllImport("user32")] static extern bool EnumWindows(Visitor callback, IntPtr param);
    [DllImport("user32", CharSet=CharSet.Unicode)] static extern int GetClassName(IntPtr w, StringBuilder text, int count);
    [DllImport("user32")] static extern uint GetWindowThreadProcessId(IntPtr w, out uint process);
    [DllImport("user32")] static extern bool GetWindowRect(IntPtr w, out Rect rect);
    [DllImport("user32")] static extern int GetWindowLongW(IntPtr w, int index);
    [DllImport("user32")] static extern IntPtr GetForegroundWindow();
    [DllImport("user32")] static extern IntPtr WindowFromPoint(Point point);
    [DllImport("user32")] static extern bool GetCursorPos(out Point point);
    [DllImport("user32")] static extern bool SetCursorPos(int x, int y);
    [DllImport("user32")] static extern void mouse_event(uint flags, int x, int y, int data, UIntPtr extra);
    [DllImport("user32")] static extern void keybd_event(byte key, byte scan, uint flags, UIntPtr extra);
    [DllImport("user32")] static extern short GetAsyncKeyState(int key);
    [DllImport("user32")] public static extern bool IsWindowVisible(IntPtr w);
    [DllImport("user32")] public static extern int GetSystemMetrics(int index);
    [DllImport("user32")] public static extern IntPtr SetThreadDpiAwarenessContext(IntPtr context);
    [DllImport("user32")] static extern bool OpenClipboard(IntPtr owner);
    [DllImport("user32")] static extern bool CloseClipboard();
    [DllImport("user32")] static extern bool EmptyClipboard();
    [DllImport("user32")] static extern int CountClipboardFormats();
    [DllImport("user32")] static extern IntPtr GetClipboardOwner();
    [DllImport("user32")] static extern uint GetClipboardSequenceNumber();
    [DllImport("user32", CharSet=CharSet.Unicode)] static extern uint RegisterClipboardFormat(string format);
    [DllImport("user32")] static extern IntPtr GetClipboardData(uint format);
    [DllImport("user32")] static extern bool IsClipboardFormatAvailable(uint format);
    [DllImport("kernel32")] static extern UIntPtr GlobalSize(IntPtr memory);
    [DllImport("kernel32")] static extern IntPtr GlobalLock(IntPtr memory);
    [DllImport("kernel32")] static extern bool GlobalUnlock(IntPtr memory);

    public static Point Cursor() {
        Point p;
        if (!GetCursorPos(out p)) throw new Exception("Desktop is not accessible");
        return p;
    }
    public static void Move(int x, int y) {
        if (!SetCursorPos(x, y)) throw new Exception("Cannot move pointer");
        Thread.Sleep(70);
    }
    public static void CheckInput() {
        foreach (int key in new int[]{1,2,4,16,17,18,91,92}) {
            if (GetAsyncKeyState(key) < 0) throw new Exception("Release mouse buttons and modifiers before testing");
        }
    }
    public static IntPtr Find(int x, int y) {
        IntPtr found = IntPtr.Zero;
        EnumWindows(delegate(IntPtr w, IntPtr ignored) {
            StringBuilder name = new StringBuilder(128);
            Rect r;
            if (IsWindowVisible(w) && GetClassName(w,name,name.Capacity) > 0 &&
                name.ToString() == "RollingPin.Image" && GetWindowRect(w,out r) &&
                x >= r.Left && x < r.Right && y >= r.Top && y < r.Bottom) {
                found = w;
                return false;
            }
            return true;
        },IntPtr.Zero);
        return found;
    }
    public static bool Topmost(IntPtr w) { return (GetWindowLongW(w,-20) & 8) != 0; }
    public static Rect Bounds(IntPtr w) {
        Rect r;
        if (!GetWindowRect(w, out r)) throw new Exception("Cannot read pin window bounds");
        return r;
    }
    static void RequireTarget(IntPtr w) {
        if (w == IntPtr.Zero || WindowFromPoint(Cursor()) != w)
            throw new Exception("Test pointer is not over the pin");
    }
    public static void Drag(IntPtr w, int x, int y, int dx, int dy) {
        Move(x,y);
        RequireTarget(w);
        mouse_event(2,0,0,0,UIntPtr.Zero);
        try {
            Thread.Sleep(80);
            for (int i=1; i<=5; i++) Move(x+i*dx/5,y+i*dy/5);
        } finally { mouse_event(4,0,0,0,UIntPtr.Zero); }
        Thread.Sleep(100);
    }
    public static void FastDrag(IntPtr w, int x, int y, int jump) {
        Move(x,y);
        RequireTarget(w);
        Rect start = Bounds(w);
        if (x+jump < start.Right || x+jump >= GetSystemMetrics(0))
            throw new Exception("Fast drag must jump outside the pin on the primary monitor");
        mouse_event(2,0,0,0,UIntPtr.Zero);
        try {
            Thread.Sleep(80);
            // A single jump, then reverse before button-up. Verify the HWND
            // follows while held, not just when the final release arrives.
            foreach (int dx in new int[]{jump, 0}) {
                Move(x+dx,y);
                for (int i=0; i<100; i++) {
                    Rect r = Bounds(w);
                    if (Math.Abs(r.Left-start.Left-dx)<=1 && Math.Abs(r.Top-start.Top)<=1) break;
                    if (i==99) throw new Exception("Pin lost its grab point during fast drag");
                    Thread.Sleep(10);
                }
            }
        } finally { mouse_event(4,0,0,0,UIntPtr.Zero); }
        Thread.Sleep(100);
        Move(x+12,y);
        if (Math.Abs(Bounds(w).Left-start.Left)>1)
            throw new Exception("Pin kept dragging after button-up");
        Move(x,y);
    }
    public static void Input(IntPtr w, byte key, int wheel, bool ctrl) {
        if (wheel != 0) RequireTarget(w);
        if (w == IntPtr.Zero || GetForegroundWindow() != w)
            throw new Exception("The pin does not have keyboard focus");
        if (ctrl) keybd_event(17,0,0,UIntPtr.Zero);
        try {
            Thread.Sleep(40);
            if (wheel != 0) mouse_event(0x800,0,0,wheel,UIntPtr.Zero);
            else {
                keybd_event(key,0,0,UIntPtr.Zero);
                try { Thread.Sleep(45); }
                finally { keybd_event(key,0,2,UIntPtr.Zero); }
            }
            Thread.Sleep(60);
        } finally { if (ctrl) keybd_event(17,0,2,UIntPtr.Zero); }
        Thread.Sleep(80);
    }

    // Only clear an image that this test copied to an initially empty
    // clipboard. Recheck the sequence and owner under the clipboard lock.
    static uint sourceProcess, copiedSequence;
    public static bool CanCopy(IntPtr window) {
        copiedSequence = 0;
        GetWindowThreadProcessId(window,out sourceProcess);
        if (sourceProcess == 0 || !OpenClipboard(IntPtr.Zero)) return false;
        try { return CountClipboardFormats() == 0; }
        finally { CloseClipboard(); }
    }
    static bool OwnsClipboard() {
        uint owner;
        GetWindowThreadProcessId(GetClipboardOwner(),out owner);
        return owner != 0 && owner == sourceProcess;
    }
    public static bool Copied() {
        if (!OwnsClipboard()) return false;
        copiedSequence = GetClipboardSequenceNumber();
        return IsClipboardFormatAvailable(RegisterClipboardFormat("PNG"));
    }
    public static void CheckPng(string path) {
        byte[] bytes;
        if (!OpenClipboard(IntPtr.Zero)) throw new Exception("Clipboard busy");
        try {
            if (!OwnsClipboard() || GetClipboardSequenceNumber() != copiedSequence)
                throw new Exception("Clipboard changed during test");
            if (!IsClipboardFormatAvailable(17)) throw new Exception("Missing DIB V5");
            IntPtr memory = GetClipboardData(RegisterClipboardFormat("PNG"));
            ulong size = GlobalSize(memory).ToUInt64();
            if (size == 0 || size > 16777216) throw new Exception("Unexpected clipboard PNG size");
            bytes = new byte[(int)size];
            IntPtr data = GlobalLock(memory);
            if (data == IntPtr.Zero) throw new Exception("Cannot lock PNG");
            try { Marshal.Copy(data,bytes,0,bytes.Length); }
            finally { GlobalUnlock(memory); }
        } finally { CloseClipboard(); }
        using (Bitmap expected = new Bitmap(path))
        using (MemoryStream stream = new MemoryStream(bytes))
        using (Bitmap copied = new Bitmap(stream)) {
            if (expected.Size != copied.Size) throw new Exception("Copy changed original dimensions");
            foreach (int x in new int[]{expected.Width/4,3*expected.Width/4}) {
                int y = expected.Height/2;
                if (expected.GetPixel(x,y) != copied.GetPixel(x,y))
                    throw new Exception("Copy changed the original image");
            }
        }
    }
    public static void RestoreClipboard() {
        if (copiedSequence == 0) return;
        for (int i=0; i<20; ++i) {
            if (OpenClipboard(IntPtr.Zero)) {
                try {
                    if (OwnsClipboard() && GetClipboardSequenceNumber() == copiedSequence &&
                        !EmptyClipboard()) throw new Exception("Cannot restore empty clipboard");
                    copiedSequence = 0;
                    return;
                } finally { CloseClipboard(); }
            }
            Thread.Sleep(50);
        }
        throw new Exception("Clipboard stayed busy during cleanup");
    }
}
'@
}

function Invoke-Pin([string[]]$Arguments) {
    # In Windows PowerShell an interactive GUI binary may return before
    # stdout is ready. Use redirected streams and a bounded process wait.
    $quoted = foreach ($arg in $Arguments) {
        if ($arg.Contains('"') -or $arg.EndsWith('\')) { throw 'Unsupported argument' }
        '"' + $arg + '"'
    }
    $info = [Diagnostics.ProcessStartInfo]::new($exe, (($quoted -join ' ') + ' --json'))
    $info.WorkingDirectory = Split-Path -Parent $exe
    $info.UseShellExecute = $false
    $info.CreateNoWindow = $true
    $info.RedirectStandardOutput = $true
    $info.RedirectStandardError = $true
    $process = [Diagnostics.Process]::Start($info)
    try {
        $output = $process.StandardOutput.ReadToEndAsync()
        $errors = $process.StandardError.ReadToEndAsync()
        if (!$process.WaitForExit(15000)) { throw "Timed out running $Arguments" }
        if (!$output.Wait(3000) -or !$errors.Wait(3000)) { throw "Open CLI streams after $Arguments" }
        if ($process.ExitCode -ne 0) { throw "Failed $Arguments $($errors.Result) $($output.Result)" }
        if (!$output.Result.Trim()) { throw "No JSON from $Arguments" }
        $output.Result | ConvertFrom-Json
    } finally { $process.Dispose() }
}

function Wait-Until([string]$Message, [scriptblock]$Condition) {
    $deadline = [DateTime]::UtcNow.AddSeconds(6)
    do {
        if (& $Condition) { return }
        Start-Sleep -Milliseconds 80
    } while ([DateTime]::UtcNow -lt $deadline)
    throw "Timed out waiting for $Message"
}

function Get-PinView([string]$Id) {
    $state = Invoke-Pin @('status')
    $matchesById = @($state.views | Where-Object { $_.id -eq $Id })
    if (!$state.running -or $Id -notin $state.pins -or $matchesById.Count -ne 1) {
        throw "No unique view for pin $Id"
    }
    $matchesById[0]
}

function Assert-Bounds([IntPtr]$Window, $View) {
    $bounds = [PinProbe]::Bounds($Window)
    if ([Math]::Abs($bounds.Left - $View.x) -gt 1 -or
        [Math]::Abs($bounds.Top - $View.y) -gt 1 -or
        [Math]::Abs($bounds.Right - $bounds.Left - $View.width) -gt 1 -or
        [Math]::Abs($bounds.Bottom - $bounds.Top - $View.height) -gt 1) {
        throw "Physical window bounds disagree with status for $($View.id)"
    }
}

if ((Invoke-Pin @('status')).running) { throw 'A Rolling Pin session is already running' }
[PinProbe]::CheckInput()
$previousDpi = [PinProbe]::SetThreadDpiAwarenessContext([IntPtr]::new(-4))
if ($previousDpi -eq [IntPtr]::Zero) { throw 'Per-monitor DPI awareness is unavailable' }
$started = $false
$pointer = $null
$clipboardResult = 'skipped'
try {
    $pointer = [PinProbe]::Cursor()
    $screenWidth = [PinProbe]::GetSystemMetrics(0)
    $screenHeight = [PinProbe]::GetSystemMetrics(1)
    $left = [int]($screenWidth / 5)
    $top = [int]($screenHeight / 5)
    $started = $true
    $id = (Invoke-Pin @($Image, '--width', '240', '--x', "$left", '--y', "$top")).pin_id
    [void][Guid]::Parse($id)
    $initial = Get-PinView $id
    if ($initial.x -ne $left -or $initial.y -ne $top -or $initial.width -ne 240 -or
        $initial.width -le $initial.height -or $initial.click_through) {
        throw 'Unexpected initial placement or input mode'
    }
    $cx = [int]($left + $initial.width/2)
    $cy = [int]($top + $initial.height/2)
    Wait-Until 'visible pin' { [PinProbe]::Find($cx, $cy) -ne [IntPtr]::Zero }
    $window = [PinProbe]::Find($cx, $cy)
    if (![PinProbe]::Topmost($window)) { throw 'Pin lacks WS_EX_TOPMOST' }
    Assert-Bounds $window $initial

    [PinProbe]::Drag($window, $cx, $cy, 40, 30)
    Wait-Until 'drag motion' {
        $p = Get-PinView $id
        [Math]::Abs($p.x - $left - 40) -le 1 -and [Math]::Abs($p.y - $top - 30) -le 1
    }
    $moved = Get-PinView $id
    Assert-Bounds $window $moved
    [PinProbe]::FastDrag($window, $cx+40, $cy+30, [int]($screenWidth/3))
    Assert-Bounds $window (Get-PinView $id)
    [PinProbe]::Input($window, 0x27, 0, $false)
    Wait-Until 'one pixel nudge' { (Get-PinView $id).x -eq ($moved.x + 1) }

    [PinProbe]::Input($window, 0, -120, $false)
    Wait-Until 'opacity decrease' { [Math]::Abs((Get-PinView $id).opacity - 0.9) -lt 0.001 }
    [PinProbe]::Input($window, 0, 120, $false)
    Wait-Until 'opacity increase' { (Get-PinView $id).opacity -eq 1 }
    [PinProbe]::Input($window, 0, -120, $false)
    [PinProbe]::Input($window, 0x30, 0, $false)
    Wait-Until 'opacity reset' { (Get-PinView $id).opacity -eq 1 }
    [PinProbe]::Input($window, 0, 120, $true)
    Wait-Until 'Ctrl+wheel zoom' {
        $p = Get-PinView $id
        $p.scale -gt $initial.scale -and $p.width -gt $initial.width -and $p.height -gt $initial.height
    }
    Assert-Bounds $window (Get-PinView $id)
    [PinProbe]::Input($window, 0x30, 0, $true)
    Wait-Until 'Ctrl+0 reset' { (Get-PinView $id).width -eq $initial.width }

    [PinProbe]::Input($window, 0x52, 0, $false)
    Wait-Until 'rotation' {
        $p = Get-PinView $id
        $p.width -eq $initial.height -and $p.height -eq $initial.width
    }
    [PinProbe]::Input($window, 0x46, 0, $false)
    Wait-Until 'flip' { (Get-PinView $id).flipped }
    $beforeCrop = Get-PinView $id
    [PinProbe]::Input($window, 0x43, 0, $false)
    [PinProbe]::Drag($window, [int]($beforeCrop.x + $beforeCrop.width/4),
        [int]($beforeCrop.y + $beforeCrop.height/4), [int]($beforeCrop.width/2), [int]($beforeCrop.height/2))
    Wait-Until 'crop' {
        $p = Get-PinView $id
        $p.cropped -and $p.width -lt $beforeCrop.width -and $p.height -lt $beforeCrop.height
    }
    Assert-Bounds $window (Get-PinView $id)

    if ([PinProbe]::CanCopy($window)) {
        try {
            [PinProbe]::Input($window, 0x43, 0, $true)
            Wait-Until 'clipboard PNG' { [PinProbe]::Copied() }
            [PinProbe]::CheckPng($Image)
            $copyId = (Invoke-Pin @('--clipboard')).pin_id
            $copy = Get-PinView $copyId
            if ($copy.pixel_width -ne $initial.pixel_width -or $copy.pixel_height -ne $initial.pixel_height -or
                $copy.flipped -or $copy.cropped) { throw 'Clipboard import did not preserve original pixels' }
            $null = Invoke-Pin @('close', $copyId)
            $clipboardResult = 'passed'
        } finally { [PinProbe]::RestoreClipboard() }
    } else { Write-Warning 'Existing or busy clipboard left untouched. Clipboard tests skipped.' }

    # A clipboard import can transfer focus. Re-focus this pin explicitly.
    $cropped = Get-PinView $id
    [PinProbe]::Drag($window, [int]($cropped.x + $cropped.width/2), [int]($cropped.y + $cropped.height/2), 0, 0)
    [PinProbe]::Input($window, 0x1b, 0, $false)
    Wait-Until 'Escape closes pin' { (Invoke-Pin @('status')).pin_count -eq 0 }
    $jpegId = (Invoke-Pin @($Jpeg, '--width', '200', '--x', "$left", '--y', "$top")).pin_id
    $jpegView = Get-PinView $jpegId
    $jpegWindow = [PinProbe]::Find(($left + 50), ($top + 30))
    Assert-Bounds $jpegWindow $jpegView
    $second = (Invoke-Pin @($Image)).pin_id
    if ($second -eq $jpegId -or (Invoke-Pin @('status')).pin_count -ne 2) { throw 'Expected two independent pins' }
    $null = Invoke-Pin @('hide')
    Wait-Until 'hidden windows' { (Invoke-Pin @('status')).hidden -and ![PinProbe]::IsWindowVisible($jpegWindow) }
    $null = Invoke-Pin @('show')
    Wait-Until 'visible windows' { !(Invoke-Pin @('status')).hidden -and [PinProbe]::IsWindowVisible($jpegWindow) }
    $null = Invoke-Pin @('close-all')
    Wait-Until 'all pins closed' {
        $state = Invoke-Pin @('status')
        $state.pin_count -eq 0 -and ![PinProbe]::IsWindowVisible($jpegWindow)
    }
} finally {
    try {
        if ($started -and (Invoke-Pin @('status')).running) {
            $null = Invoke-Pin @('quit')
            Wait-Until 'daemon exit' { !(Invoke-Pin @('status')).running }
        }
    } finally {
        if ($null -ne $pointer) { [PinProbe]::Move($pointer.X, $pointer.Y) }
        [void][PinProbe]::SetThreadDpiAwarenessContext($previousDpi)
    }
}
[pscustomobject]@{ result = 'passed'; clipboard = $clipboardResult; display = "$screenWidth x $screenHeight" } | ConvertTo-Json -Compress
