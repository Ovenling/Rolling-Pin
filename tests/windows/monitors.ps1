#Requires -Version 5.1
# Run on an unlocked, isolated Windows 11 desktop with two adjacent extended
# monitors at different scales. This uses the real pointer and keyboard.
# Supply a 320x200 opaque PNG with a solid orange left half and blue right half.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Bin,
    [Parameter(Mandatory)][string]$Image
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if ($env:OS -ne 'Windows_NT' -or ![Environment]::UserInteractive) {
    throw 'Run this test on an interactive Windows desktop.'
}
$exe = (Resolve-Path -LiteralPath (Join-Path $Bin 'rolling-pin.exe')).ProviderPath
$server = (Resolve-Path -LiteralPath (Join-Path $Bin 'rolling-pind.exe')).ProviderPath
$Image = (Resolve-Path -LiteralPath $Image).ProviderPath

if (-not ('PinScreens' -as [type])) {
    Add-Type -ReferencedAssemblies System.Drawing -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Drawing;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;

public static class PinScreens {
    [StructLayout(LayoutKind.Sequential)] public struct Rect { public int L,T,R,B; }
    [StructLayout(LayoutKind.Sequential, CharSet=CharSet.Unicode)]
    struct Info {
        public int size; public Rect bounds, work; public uint flags;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst=32)] public string name;
    }
    public class Screen {
        public string Name;
        public Rect Bounds;
        public int X,Y;
        public uint Dpi;
    }
    delegate bool MonitorVisitor(IntPtr monitor, IntPtr dc, IntPtr bounds, IntPtr param);
    delegate bool Visitor(IntPtr w, IntPtr param);
    [DllImport("user32")] public static extern IntPtr SetThreadDpiAwarenessContext(IntPtr context);
    [DllImport("user32")] static extern bool EnumDisplayMonitors(IntPtr dc, IntPtr clip, MonitorVisitor visit, IntPtr param);
    [DllImport("user32", CharSet=CharSet.Unicode)] static extern bool GetMonitorInfo(IntPtr monitor, ref Info info);
    [DllImport("user32", CharSet=CharSet.Unicode)] static extern IntPtr CreateWindowEx(
        int ex, string cls, string title, uint style, int x, int y, int w, int h,
        IntPtr owner, IntPtr menu, IntPtr instance, IntPtr param);
    [DllImport("user32")] static extern bool DestroyWindow(IntPtr w);
    [DllImport("user32")] public static extern uint GetDpiForWindow(IntPtr w);
    [DllImport("user32")] static extern bool EnumWindows(Visitor visit, IntPtr param);
    [DllImport("user32", CharSet=CharSet.Unicode)] static extern int GetClassName(IntPtr w, StringBuilder text, int size);
    [DllImport("user32")] static extern uint GetWindowThreadProcessId(IntPtr w, out uint process);
    [DllImport("user32")] static extern bool GetWindowRect(IntPtr w, out Rect bounds);
    [DllImport("user32")] static extern bool IsWindowVisible(IntPtr w);
    [DllImport("user32")] static extern bool PostMessageW(IntPtr w, uint msg, IntPtr wp, IntPtr lp);
    [DllImport("user32")] static extern IntPtr GetForegroundWindow();
    [DllImport("user32")] static extern IntPtr WindowFromPoint(Point point);
    [DllImport("user32")] static extern bool GetCursorPos(out Point pt);
    [DllImport("user32")] static extern bool SetCursorPos(int x, int y);
    [DllImport("user32")] static extern short GetAsyncKeyState(int key);
    [DllImport("user32")] static extern void mouse_event(uint flags, int x, int y, int data, UIntPtr extra);
    [DllImport("user32")] static extern void keybd_event(byte key, byte scan, uint flags, UIntPtr extra);
    [DllImport("dwmapi")] static extern int DwmFlush();
    [DllImport("user32")] static extern IntPtr GetDC(IntPtr w);
    [DllImport("user32")] static extern int ReleaseDC(IntPtr w, IntPtr dc);
    [DllImport("gdi32")] static extern bool BitBlt(IntPtr dst, int x, int y, int width, int height,
        IntPtr src, int left, int top, uint flags);

    public static Screen[] Displays() {
        List<Screen> screens = new List<Screen>();
        IntPtr zero = IntPtr.Zero;
        bool ok = EnumDisplayMonitors(zero, zero, delegate(IntPtr monitor, IntPtr dc, IntPtr bounds, IntPtr param) {
            Info info = new Info();
            info.size = Marshal.SizeOf(typeof(Info));
            if (!GetMonitorInfo(monitor, ref info)) return false;
            Rect b = info.bounds;
            int x = b.L + (b.R-b.L)/2, y = b.T + (b.B-b.T)/2;
            // Measure effective DPI independently of Rolling Pin. A hidden,
            // per-monitor-aware HWND avoids PowerShell's process DPI defaults.
            IntPtr probe = CreateWindowEx(0, "STATIC", "", 0x80000000u, x,y,8,8,zero,zero,zero,zero);
            if (probe == zero) return false;
            try {
                uint dpi = GetDpiForWindow(probe);
                if (dpi == 0) return false;
                screens.Add(new Screen {Name=info.name, Bounds=b, X=x, Y=y, Dpi=dpi});
            } finally { DestroyWindow(probe); }
            return true;
        }, zero);
        if (!ok || screens.Count != 2) throw new Exception("Expected two active extended monitors");
        return screens.ToArray();
    }
    public static IntPtr Find(uint pid, string cls) {
        IntPtr found = IntPtr.Zero;
        EnumWindows(delegate(IntPtr w, IntPtr ignored) {
            uint owner;
            GetWindowThreadProcessId(w, out owner);
            StringBuilder name = new StringBuilder(128);
            if (owner == pid && GetClassName(w,name,name.Capacity) > 0 && name.ToString() == cls) {
                found = w;
                return false;
            }
            return true;
        }, IntPtr.Zero);
        return found;
    }
    public static void CloseController(uint pid) {
        IntPtr w = Find(pid, "RollingPin.Control");
        if (w != IntPtr.Zero) PostMessageW(w,0x10,IntPtr.Zero,IntPtr.Zero);
    }
    public static Rect Bounds(IntPtr w) {
        Rect r;
        if (!IsWindowVisible(w) || !GetWindowRect(w,out r)) throw new Exception("Missing visible pin");
        return r;
    }
    public static Point Cursor() {
        Point p;
        if (!GetCursorPos(out p)) throw new Exception("Desktop is inaccessible");
        return p;
    }
    public static void Move(int x, int y) {
        if (!SetCursorPos(x,y)) throw new Exception("Cannot position cursor");
        Thread.Sleep(40);
        if (Cursor() != new Point(x,y)) throw new Exception("Pointer moved or clipped during test");
    }
    public static void Idle() {
        foreach (int key in new int[]{1,2,4,16,17,18,91,92})
            if (GetAsyncKeyState(key) < 0) throw new Exception("Release buttons and modifiers");
    }
    public static void Drag(IntPtr w, int x, int y) {
        Idle();
        Rect r = Bounds(w);
        int sx = (r.L+r.R)/2, sy = (r.T+r.B)/2;
        Move(sx,sy);
        if (WindowFromPoint(Cursor()) != w) throw new Exception("Another window covers the pin");
        mouse_event(2,0,0,0,UIntPtr.Zero);
        try {
            Thread.Sleep(80);
            for (int i=1; i<=12; i++) Move(sx + (x-sx)*i/12, sy + (y-sy)*i/12);
        } finally { mouse_event(4,0,0,0,UIntPtr.Zero); }
        Thread.Sleep(120);
    }
    public static void Input(IntPtr w, byte key, bool ctrl) {
        Idle();
        if (GetForegroundWindow() != w || WindowFromPoint(Cursor()) != w)
            throw new Exception("Input target is not the test pin");
        if (ctrl) keybd_event(17,0,0,UIntPtr.Zero);
        try {
            Thread.Sleep(40);
            if (key == 0) mouse_event(0x800,0,0,120,UIntPtr.Zero);
            else {
                keybd_event(key,0,0,UIntPtr.Zero);
                try { Thread.Sleep(40); }
                finally { keybd_event(key,0,2,UIntPtr.Zero); }
            }
            Thread.Sleep(80);
        } finally { if (ctrl) keybd_event(17,0,2,UIntPtr.Zero); }
    }

    // Read the composited desktop, including layered windows. Sample on both
    // sides of the seam before opening a menu or requesting another redraw.
    public static void Pixels(IntPtr w, string path) {
        Rect r = Bounds(w);
        if (DwmFlush() < 0) throw new Exception("Desktop composition is unavailable");
        using (Bitmap image = new Bitmap(path))
        using (Bitmap sample = new Bitmap(1,1,System.Drawing.Imaging.PixelFormat.Format24bppRgb))
        using (Graphics g = Graphics.FromImage(sample)) {
            if (image.Width != 320 || image.Height != 200 || image.GetPixel(80,100) == image.GetPixel(240,100))
                throw new Exception("Expected the 320x200 two-color fixture");
            IntPtr dc = GetDC(IntPtr.Zero);
            if (dc == IntPtr.Zero) throw new Exception("Cannot read the desktop");
            try {
                foreach (int i in new int[]{1,3}) foreach (int j in new int[]{1,3}) {
                    int x = r.L+(r.R-r.L)*i/4, y = r.T+(r.B-r.T)*j/4;
                    IntPtr target = g.GetHdc();
                    try {
                        // SRCCOPY | CAPTUREBLT
                        if (!BitBlt(target,0,0,1,1,dc,x,y,0x40cc0020))
                            throw new Exception("Cannot read a desktop pixel");
                    } finally { g.ReleaseHdc(target); }
                    Color expected = image.GetPixel(80*i,50*j), seen = sample.GetPixel(0,0);
                    if (expected.A != 255 || Math.Abs(expected.R-seen.R) > 16 ||
                        Math.Abs(expected.G-seen.G) > 16 || Math.Abs(expected.B-seen.B) > 16)
                        throw new Exception(String.Format("Pixel ({0},{1}) expected {2}, saw {3}", x,y,expected,seen));
                }
            } finally { ReleaseDC(IntPtr.Zero,dc); }
        }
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

function Read-View {
    $state = Invoke-Pin @('status')
    if (!$state.running -or $state.hidden -or $state.pin_count -ne 1 -or
        $state.pins[0] -ne $id -or $state.views[0].id -ne $id -or
        [PinScreens]::Find($daemon.Id, 'RollingPin.Image') -ne $window) {
        throw 'Unexpected session, pin ID or native window'
    }
    $state.views[0]
}

function Assert-Location($Screen, [int]$X, [int]$Y, [double]$Scale = 1.0) {
    $v = Read-View
    $r = [PinScreens]::Bounds($window)
    $dpi = [PinScreens]::GetDpiForWindow($window)
    if ($v.output -ne $Screen.Name -or $dpi -ne $Screen.Dpi -or
        [Math]::Abs($v.scale - $Scale) -gt 0.001 -or
        $v.pixel_width -ne 320 -or $v.pixel_height -ne 200 -or
        [Math]::Abs($v.width - 320*$Scale) -gt 0.01 -or [Math]::Abs($v.height - 200*$Scale) -gt 0.01 -or
        [Math]::Abs($v.x + $v.width/2 - $X) -gt 1 -or [Math]::Abs($v.y + $v.height/2 - $Y) -gt 1 -or
        [Math]::Abs($r.L - $v.x) -gt 0.51 -or [Math]::Abs($r.T - $v.y) -gt 0.51 -or
        $r.R - $r.L -ne [Math]::Round($v.width) -or $r.B - $r.T -ne [Math]::Round($v.height)) {
        throw "Expected $($Screen.Name) at $($Screen.Dpi) DPI centered ($X,$Y) scale $Scale. Got $dpi DPI, HWND ($($r.L),$($r.T))..($($r.R),$($r.B)), status $($v | ConvertTo-Json -Compress)"
    }
    [PinScreens]::Pixels($window, $Image)
}

function Test-Crossing($From, $To, [int]$Direction) {
    # Cross within the actual shared edge even for offset displays. Leave the
    # center 24 pixels inside the destination to avoid an even-area DPI tie.
    if ($horizontal) {
        $sx = $From.X
        $sy = $ty = $cy = $middle
        $cx = $edge + 24*$Direction
        $tx = $To.X
    } else {
        $sy = $From.Y
        $sx = $tx = $cx = $middle
        $cy = $edge + 24*$Direction
        $ty = $To.Y
    }
    [PinScreens]::Drag($window, $sx, $sy)
    Assert-Location $From $sx $sy
    # Continue dragging beyond the DPI transition in the same press.
    [PinScreens]::Drag($window, $tx, $ty)
    Assert-Location $To $tx $ty
    [PinScreens]::Drag($window, $cx, $cy)
    Assert-Location $To $cx $cy
    [PinScreens]::Drag($window, $tx, $ty)
    Assert-Location $To $tx $ty

    # Exercise Ctrl+wheel, Ctrl+0 and a single physical pixel nudge.
    [PinScreens]::Input($window, 0, $true)
    Assert-Location $To $tx $ty 1.1
    [PinScreens]::Input($window, 0x30, $true)
    Assert-Location $To $tx $ty
    $before = [PinScreens]::Bounds($window)
    $position = (Read-View).x
    [PinScreens]::Input($window, 0x27, $false)
    Assert-Location $To ($tx + 1) $ty
    if ([PinScreens]::Bounds($window).L -ne $before.L + 1 -or (Read-View).x -ne $position + 1) {
        throw 'Right arrow did not move the pin by one physical pixel'
    }
}

if ((Invoke-Pin @('status')).running) { throw 'An existing Rolling Pin session is running' }
[PinScreens]::Idle()
$previous = [PinScreens]::SetThreadDpiAwarenessContext([IntPtr]::new(-4))
if ($previous -eq [IntPtr]::Zero) { throw 'Per-monitor DPI awareness unavailable' }
$pointer = $daemon = $null
try {
    $screens = [PinScreens]::Displays()
    if ($screens[0].Dpi -eq $screens[1].Dpi) {
        throw "Both monitors use $($screens[0].Dpi) DPI. Configure different scales before testing."
    }
    $first, $second = $screens | Sort-Object X
    $horizontal = $first.Bounds.R -eq $second.Bounds.L
    if ($horizontal) {
        $edge = $first.Bounds.R
        $start = [Math]::Max($first.Bounds.T, $second.Bounds.T)
        $end = [Math]::Min($first.Bounds.B, $second.Bounds.B)
        $required = 240
    } else {
        $first, $second = $screens | Sort-Object Y
        if ($first.Bounds.B -ne $second.Bounds.T) { throw 'Monitors must be adjacent' }
        $edge = $first.Bounds.B
        $start = [Math]::Max($first.Bounds.L, $second.Bounds.L)
        $end = [Math]::Min($first.Bounds.R, $second.Bounds.R)
        $required = 380
    }
    if ($end - $start -lt $required) { throw 'Shared edge is too short for the fixture' }
    $middle = [int][Math]::Floor(($start + $end)/2)
    $pointer = [PinScreens]::Cursor()
    $info = [Diagnostics.ProcessStartInfo]::new($server, '--background')
    $info.UseShellExecute = $false
    $info.WorkingDirectory = Split-Path -Parent $server
    $daemon = [Diagnostics.Process]::Start($info)
    Wait-Until 'test daemon' {
        if ($daemon.HasExited) { throw 'The test daemon exited during startup' }
        [PinScreens]::Find($daemon.Id, 'RollingPin.Control') -ne [IntPtr]::Zero -and
            (Invoke-Pin @('status')).running
    }
    $state = Invoke-Pin @('status')
    if ($state.pin_count -ne 0 -or $state.outputs.Count -ne 2) { throw 'Expected an empty two-monitor session' }
    foreach ($screen in @($second, $first)) {
        if ($screen.Name -notin $state.outputs) { throw "Missing display $($screen.Name)" }
        $id = (Invoke-Pin @($Image, '--output', $screen.Name)).pin_id
        Wait-Until 'native image window' { [PinScreens]::Find($daemon.Id, 'RollingPin.Image') -ne [IntPtr]::Zero }
        $window = [PinScreens]::Find($daemon.Id, 'RollingPin.Image')
        Assert-Location $screen $screen.X $screen.Y
        if ($screen.Name -eq $second.Name) { $null = Invoke-Pin @('close', $id) }
    }
    Test-Crossing $first $second 1
    Test-Crossing $second $first -1
    $null = Invoke-Pin @('close', $id)
    if ((Invoke-Pin @('status')).pin_count -ne 0) { throw 'Failed to close the pin' }
} finally {
    try {
        if ($null -ne $daemon) {
            try {
                if (!$daemon.HasExited) {
                    # WM_CLOSE only the controller owned by our process.
                    [PinScreens]::CloseController($daemon.Id)
                    if (!$daemon.WaitForExit(6000)) { throw 'The test daemon did not quit' }
                }
                if ($daemon.ExitCode -ne 0) { throw "Daemon exited with $($daemon.ExitCode)" }
            } finally { $daemon.Dispose() }
        }
    } finally {
        try {
            if ($null -ne $pointer) { [PinScreens]::Move($pointer.X, $pointer.Y) }
        } finally { [void][PinScreens]::SetThreadDpiAwarenessContext($previous) }
    }
}
[pscustomobject]@{
    result = 'passed'; screens = $screens; crossings = 2; seam = $edge; pixels = 'passed'
} | ConvertTo-Json -Compress -Depth 4
