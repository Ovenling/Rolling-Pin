#Requires -Version 5.1
# Run with Windows PowerShell -STA on an unlocked, isolated Windows desktop.
# This drives native input. Use a small opaque PNG such as a 320x200 test pattern.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Bin,
    [Parameter(Mandatory)][string]$Image
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if ($env:OS -ne 'Windows_NT' -or ![Environment]::UserInteractive -or
    [Threading.Thread]::CurrentThread.GetApartmentState() -ne 'STA') {
    throw 'Use powershell.exe -STA in an interactive Windows session.'
}
$cli = (Resolve-Path -LiteralPath (Join-Path $Bin 'rolling-pin.exe')).ProviderPath
$server = (Resolve-Path -LiteralPath (Join-Path $Bin 'rolling-pind.exe')).ProviderPath
$Image = (Resolve-Path -LiteralPath $Image).ProviderPath

if (-not ('PinDialogs' -as [type])) {
    Add-Type -ReferencedAssemblies System.Drawing,System.Windows.Forms -TypeDefinition @'
using System;
using System.Drawing;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;
using System.Windows.Forms;

public static class PinDialogs {
    [StructLayout(LayoutKind.Sequential)] struct Rect { public int L,T,R,B; }
    [StructLayout(LayoutKind.Sequential)] struct MenuInfo {
        public int size; public Rect bounds; public IntPtr menu, window; public uint flags;
    }
    delegate bool Visitor(IntPtr w, IntPtr arg);
    [DllImport("user32")] static extern bool EnumWindows(Visitor callback, IntPtr arg);
    [DllImport("user32")] static extern bool EnumChildWindows(IntPtr parent, Visitor callback, IntPtr arg);
    [DllImport("user32")] static extern uint GetWindowThreadProcessId(IntPtr w, out int process);
    [DllImport("user32", CharSet=CharSet.Unicode)] static extern int GetClassName(IntPtr w, StringBuilder text, int max);
    [DllImport("user32", CharSet=CharSet.Unicode)] static extern int GetWindowText(IntPtr w, StringBuilder text, int max);
    [DllImport("user32")] static extern bool IsWindowVisible(IntPtr w);
    [DllImport("user32")] static extern bool GetWindowRect(IntPtr w, out Rect rect);
    [DllImport("user32")] static extern int GetWindowLongW(IntPtr w, int index);
    [DllImport("user32")] static extern IntPtr GetForegroundWindow();
    [DllImport("user32")] static extern IntPtr WindowFromPoint(Point pt);
    [DllImport("user32")] static extern bool GetCursorPos(out Point pt);
    [DllImport("user32")] static extern bool SetCursorPos(int x, int y);
    [DllImport("user32")] static extern void mouse_event(uint flags, int x, int y, int data, UIntPtr extra);
    [DllImport("user32")] static extern void keybd_event(byte key, byte scan, uint flags, UIntPtr extra);
    [DllImport("user32")] static extern short GetAsyncKeyState(int key);
    [DllImport("user32")] public static extern IntPtr SetThreadDpiAwarenessContext(IntPtr context);
    [DllImport("user32")] static extern int GetDlgCtrlID(IntPtr w);
    [DllImport("user32")] static extern IntPtr GetParent(IntPtr w);
    [DllImport("user32")] static extern bool PostMessageW(IntPtr w, uint msg, IntPtr wp, IntPtr lp);
    [DllImport("user32",CharSet=CharSet.Unicode)] static extern IntPtr SendMessageTimeout(
        IntPtr w, uint msg, IntPtr wp, StringBuilder text, uint flags, uint timeout, out IntPtr result);
    [DllImport("user32")] static extern bool GetMenuBarInfo(IntPtr w, int obj, int item, ref MenuInfo info);
    [DllImport("user32")] static extern int GetMenuItemCount(IntPtr menu);
    [DllImport("user32",CharSet=CharSet.Unicode)] static extern int GetMenuString(
        IntPtr menu, int index, StringBuilder text, int max, uint flags);
    [DllImport("user32")] static extern bool GetMenuItemRect(IntPtr w, IntPtr menu, int index, out Rect rect);

    static string Class(IntPtr w) {
        StringBuilder name = new StringBuilder(128);
        GetClassName(w,name,name.Capacity);
        return name.ToString();
    }
    static bool Matches(IntPtr w, int pid, string cls, string title) {
        int owner;
        if (!IsWindowVisible(w) || GetWindowThreadProcessId(w,out owner)==0 || owner!=pid || Class(w)!=cls)
            return false;
        if (title==null) return true;
        StringBuilder name = new StringBuilder(256);
        GetWindowText(w,name,name.Capacity);
        return name.ToString()==title;
    }
    public static IntPtr Find(int pid, string cls, string title) {
        IntPtr found = IntPtr.Zero;
        EnumWindows(delegate(IntPtr w, IntPtr arg) {
            if (!Matches(w,pid,cls,title)) return true;
            found = w;
            return false;
        },IntPtr.Zero);
        return found;
    }
    public static void Dismiss(int pid, string title) {
        IntPtr w=Find(pid,"#32770",title);
        if (w!=IntPtr.Zero) PostMessageW(w,0x10,IntPtr.Zero,IntPtr.Zero); // WM_CLOSE
    }
    public static bool Submit(int pid, string title, string file) {
        IntPtr dialog=Find(pid,"#32770",title);
        if (dialog==IntPtr.Zero) return false;
        IntPtr edit=IntPtr.Zero, ok=IntPtr.Zero;
        EnumChildWindows(dialog,delegate(IntPtr w, IntPtr arg) {
            if (Matches(w,pid,"Button",null) && GetDlgCtrlID(w)==1) ok=w;
            if (Matches(w,pid,"Edit",null)) {
                // Explorer-style Save dialogs expose the filename as control 1001
                // inside a ComboBox. Check its ancestor to exclude the address bar.
                if (GetDlgCtrlID(w)==1001 && Class(GetParent(w))=="ComboBox" &&
                    Class(GetParent(GetParent(w)))=="FloatNotifySink") edit=w;
                // Match the standard filename edit (edt1), or its containing cmb13.
                // Never send a path to an Explorer search or address field.
                for (IntPtr p=w; p!=IntPtr.Zero && p!=dialog; p=GetParent(p)) {
                    int id=GetDlgCtrlID(p);
                    if (id==0x480 || id==0x47c) { edit=w; break; }
                }
            }
            return true;
        },IntPtr.Zero);
        if (edit==IntPtr.Zero || ok==IntPtr.Zero) return false;
        Thread.Sleep(250);
        if (!Matches(dialog,pid,"#32770",title) || !Matches(edit,pid,"Edit",null)) return false;
        IntPtr result;
        var text=new StringBuilder(file,32768);
        if (SendMessageTimeout(edit,12,IntPtr.Zero,text,2,2000,out result)==IntPtr.Zero)
            throw new Exception("Cannot set filename");
        Thread.Sleep(100);
        text.Clear();
        if (SendMessageTimeout(edit,13,(IntPtr)text.Capacity,text,2,2000,out result)==IntPtr.Zero ||
            text.ToString()!=file) throw new Exception("Filename readback failed");
        if (!Matches(dialog,pid,"#32770",title) || !Matches(ok,pid,"Button",null) ||
            !PostMessageW(ok,0xf5,IntPtr.Zero,IntPtr.Zero)) throw new Exception("Cannot confirm dialog");
        return true;
    }

    public static Point Cursor() {
        Point pt;
        if (!GetCursorPos(out pt)) throw new Exception("Desktop is not accessible");
        return pt;
    }
    public static void Move(Point point) {
        if (!SetCursorPos(point.X,point.Y)) throw new Exception("Cannot move cursor");
        Thread.Sleep(70);
    }
    static void Click(IntPtr w,bool right) {
        if (w==IntPtr.Zero || WindowFromPoint(Cursor())!=w) throw new Exception("Unexpected mouse target");
        mouse_event(right ? 8u : 2u,0,0,0,UIntPtr.Zero);
        try { Thread.Sleep(60); }
        finally { mouse_event(right ? 16u : 4u,0,0,0,UIntPtr.Zero); }
        Thread.Sleep(100);
    }
    static Point Center(IntPtr w,int pid) {
        Rect r;
        if (!Matches(w,pid,"RollingPin.Image","Rolling Pin") || !GetWindowRect(w,out r))
            throw new Exception("Wrong pin window");
        return new Point((r.L+r.R)/2,(r.T+r.B)/2);
    }
    public static void CheckIdle() {
        foreach (int key in new int[]{1,2,4,16,17,18,91,92})
            if (GetAsyncKeyState(key)<0) throw new Exception("Release all mouse buttons and modifiers");
    }
    public static void Save(IntPtr pin,int pid) {
        CheckIdle();
        Move(Center(pin,pid));
        Click(pin,false);
        if (GetForegroundWindow()!=pin) throw new Exception("Pin did not take focus");
        keybd_event(17,0,0,UIntPtr.Zero);
        try {
            Thread.Sleep(60);
            if (GetForegroundWindow()!=pin) throw new Exception("Focus changed before Ctrl+S");
            keybd_event(0x53,0,0,UIntPtr.Zero);
            try { Thread.Sleep(60); }
            finally { keybd_event(0x53,0,2,UIntPtr.Zero); }
        } finally { keybd_event(17,0,2,UIntPtr.Zero); }
    }
    public static void RestorePin(int pid) {
        IntPtr button=Find(pid,"RollingPin.Restore","Rolling Pin");
        Rect r;
        if(button==IntPtr.Zero || !GetWindowRect(button,out r))
            throw new Exception("Missing lock on click-through pin");
        Move(new Point((r.L+r.R)/2,(r.T+r.B)/2));
        Click(button,false);
    }
    [DllImport("user32")] static extern IntPtr GetSubMenu(IntPtr menu,int index);
    static Point Item(IntPtr menu,string label,out int index) {
        for (index=0; index<GetMenuItemCount(menu); ++index) {
            StringBuilder text=new StringBuilder(128);
            GetMenuString(menu,index,text,text.Capacity,0x400); // MF_BYPOSITION
            if (text.ToString()!=label) continue;
            Rect r;
            if (GetMenuItemRect(IntPtr.Zero,menu,index,out r))
                return new Point((r.L+r.R)/2,(r.T+r.B)/2);
        }
        throw new Exception("Cannot locate menu item " + label);
    }
    public static void Menu(IntPtr pin,int pid,string label,string step) {
        CheckIdle();
        Move(Center(pin,pid));
        Click(pin,true);
        try {
            for (int attempt=0; attempt<40; ++attempt) {
                Thread.Sleep(75);
                IntPtr popup=Find(pid,"#32768",null);
                if (popup==IntPtr.Zero) continue;
                MenuInfo info=new MenuInfo();
                info.size=Marshal.SizeOf(typeof(MenuInfo));
                if (!GetMenuBarInfo(popup,-4,0,ref info)) continue; // OBJID_CLIENT
                int index;
                Move(Item(info.menu,label,out index));
                if (!Matches(popup,pid,"#32768",null)) throw new Exception("Popup changed");
                Click(popup,false);
                if (String.IsNullOrEmpty(step)) return;
                IntPtr child=GetSubMenu(info.menu,index);
                Move(Item(child,step,out index));
                IntPtr submenu=WindowFromPoint(Cursor());
                if (!Matches(submenu,pid,"#32768",null) || submenu==popup)
                    throw new Exception("Missing submenu for " + label);
                for (int n=0; n<2; ++n) {
                    Click(submenu,false);
                    if (!Matches(submenu,pid,"#32768",null) || WindowFromPoint(Cursor())!=submenu)
                        throw new Exception(step + " closed or moved the submenu");
                }
                return;
            }
            throw new Exception("Cannot find the native pin menu");
        } finally {
            if (Find(pid,"#32768",null)!=IntPtr.Zero && Matches(pin,pid,"RollingPin.Image","Rolling Pin"))
                PostMessageW(pin,0x1f,IntPtr.Zero,IntPtr.Zero); // WM_CANCELMODE
        }
    }
    public static void Crop(IntPtr pin,int pid) {
        Menu(pin,pid,"Crop view",null);
        Point center=Center(pin,pid);
        Move(center);
        if (WindowFromPoint(Cursor())!=pin) throw new Exception("Missing crop target");
        mouse_event(2,0,0,0,UIntPtr.Zero);
        try { Move(new Point(center.X+32,center.Y+24)); }
        finally { mouse_event(4,0,0,0,UIntPtr.Zero); }
    }
    public static bool Transparent(IntPtr pin,int pid) {
        Center(pin,pid);
        return (GetWindowLongW(pin,-20)&0x20)!=0; // WS_EX_TRANSPARENT
    }
    public static void Compare(string image,string exported) {
        using (var original=new Bitmap(image))
        using (var result=new Bitmap(exported)) {
            if (original.Size!=result.Size || result.RawFormat.Guid!=System.Drawing.Imaging.ImageFormat.Png.Guid)
                throw new Exception("Expected a PNG at the original dimensions");
            for (int y=0; y<original.Height; ++y)
                for (int x=0; x<original.Width; ++x)
                    if (original.GetPixel(x,y)!=result.GetPixel(x,y)) throw new Exception("PNG pixel mismatch");
        }
    }

    // Pump this STA's OLE messages while dragging into a temporary, empty
    // receiver. Accept one file and allow only a copy operation.
    static void Pump(int milliseconds) {
        for (int i=0; i<milliseconds; i+=20) { Application.DoEvents(); Thread.Sleep(20); }
    }
    public static string DragOut(IntPtr pin,int pid) {
        CheckIdle();
        Point start=Center(pin,pid);
        Rectangle area=Screen.FromHandle(pin).WorkingArea;
        Point destination=new Point(area.Left+80,area.Top+80);
        using (var target=new Form()) {
            target.Text="Rolling Pin test receiver";
            target.StartPosition=FormStartPosition.Manual;
            target.FormBorderStyle=FormBorderStyle.None;
            target.Bounds=new Rectangle(destination.X-65,destination.Y-50,130,100);
            target.TopMost=true;
            target.ShowInTaskbar=false;
            target.AllowDrop=true;
            string[] received=null;
            bool accepting=false;
            DragEventHandler accept=delegate(object sender,DragEventArgs e) {
                accepting=e.Data.GetDataPresent(DataFormats.FileDrop) &&
                    (e.AllowedEffect & DragDropEffects.Copy)!=0;
                e.Effect=accepting ? DragDropEffects.Copy : DragDropEffects.None;
            };
            target.DragEnter+=accept;
            target.DragOver+=accept;
            target.DragLeave+=delegate { accepting=false; };
            target.DragDrop+=delegate(object sender,DragEventArgs e) {
                if (!accepting) return;
                received=e.Data.GetData(DataFormats.FileDrop) as string[];
                e.Effect=DragDropEffects.Copy;
            };
            target.Show();
            Pump(300);
            if (WindowFromPoint(destination)!=target.Handle || WindowFromPoint(start)!=pin)
                throw new Exception("Test receiver or source is obscured");
            Move(start);
            Click(pin,false);
            if (GetForegroundWindow()!=pin || WindowFromPoint(destination)!=target.Handle)
                throw new Exception("Lost drag source or receiver");
            keybd_event(17,0,0,UIntPtr.Zero);
            try {
                Pump(80);
                if (WindowFromPoint(Cursor())!=pin) throw new Exception("Drag source changed");
                mouse_event(2,0,0,0,UIntPtr.Zero);
                try {
                    Pump(350);
                    Move(destination);
                    for (int i=0; i<40 && !accepting; ++i) Pump(80);
                    if (!accepting) throw new Exception("Receiver did not get a copyable file");
                } finally {
                    // Cancel rather than releasing on any unrelated window.
                    if (!accepting || WindowFromPoint(Cursor())!=target.Handle) {
                        if (GetForegroundWindow()==pin || GetForegroundWindow()==target.Handle) {
                            keybd_event(27,0,0,UIntPtr.Zero);
                            Pump(40);
                            keybd_event(27,0,2,UIntPtr.Zero);
                        }
                    }
                    mouse_event(4,0,0,0,UIntPtr.Zero);
                }
                for (int i=0; i<40 && received==null; ++i) Pump(80);
            } finally { keybd_event(17,0,2,UIntPtr.Zero); }
            if (received==null || received.Length!=1) throw new Exception("Expected a single dropped PNG");
            return received[0];
        }
    }
}
'@
}

function Wait-For([string]$Message, [scriptblock]$Condition) {
    $until = [DateTime]::UtcNow.AddSeconds(12)
    do {
        if (& $Condition) { return }
        Start-Sleep -Milliseconds 100
    } while ([DateTime]::UtcNow -lt $until)
    throw "Timed out waiting for $Message"
}

function Invoke-Control([string]$Command) {
    $info = [Diagnostics.ProcessStartInfo]::new($cli, "$Command --json")
    $info.WorkingDirectory = Split-Path -Parent $cli
    $info.UseShellExecute = $false
    $info.CreateNoWindow = $true
    $info.RedirectStandardOutput = $true
    $info.RedirectStandardError = $true
    $process = [Diagnostics.Process]::Start($info)
    try {
        $output = $process.StandardOutput.ReadToEndAsync()
        $errors = $process.StandardError.ReadToEndAsync()
        if (!$process.WaitForExit(12000) -or !$output.Wait(2000) -or !$errors.Wait(2000)) {
            throw "Timed out running $Command"
        }
        if ($process.ExitCode -ne 0) { throw "Failed $Command $($errors.Result) $($output.Result)" }
        $output.Result | ConvertFrom-Json
    } finally { $process.Dispose() }
}

function Start-Server([string]$Option) {
    $info = [Diagnostics.ProcessStartInfo]::new($server, $Option)
    $info.WorkingDirectory = Split-Path -Parent $server
    $info.UseShellExecute = $false
    [Diagnostics.Process]::Start($info)
}

if ((Invoke-Control 'status').running) { throw 'An existing Rolling Pin session is running' }
[PinDialogs]::CheckIdle()
$oldDpi = [PinDialogs]::SetThreadDpiAwarenessContext([IntPtr]::new(-4))
if ($oldDpi -eq [IntPtr]::Zero) { throw 'Cannot use per-monitor DPI coordinates' }
$pointer = $daemon = $opener = $scratch = $saved = $null
try {
    $pointer = [PinDialogs]::Cursor()
    $folder = Join-Path ([IO.Path]::GetTempPath()) ("Rolling Pin test " + [Guid]::NewGuid().ToString('N'))
    $scratch = New-Item -ItemType Directory -Path $folder
    $saved = Join-Path $scratch.FullName 'Saved pin.png'

    # Start the server ourselves so both owning PIDs are known in advance.
    $daemon = Start-Server '--background'
    Wait-For 'new daemon' {
        if ($daemon.HasExited) { throw 'Test daemon exited during startup' }
        (Invoke-Control 'status').running
    }
    $opener = Start-Server '--open'
    Wait-For 'Pin an image filename field' {
        [PinDialogs]::Submit($opener.Id, 'Pin an image', $Image)
    }
    if (!$opener.WaitForExit(12000) -or $opener.ExitCode -ne 0) { throw 'Open dialog did not pin the image' }
    Wait-For 'pin owned by test daemon' {
        [PinDialogs]::Find($daemon.Id, 'RollingPin.Image', 'Rolling Pin') -ne [IntPtr]::Zero
    }
    $pin = [PinDialogs]::Find($daemon.Id, 'RollingPin.Image', 'Rolling Pin')
    $state = Invoke-Control 'status'
    if ($state.pin_count -ne 1 -or $state.views[0].click_through) { throw 'Expected one interactive pin' }
    $id = $state.views[0].id

    [PinDialogs]::Save($pin, $daemon.Id)
    Wait-For 'Save pin as PNG filename field' {
        [PinDialogs]::Submit($daemon.Id, 'Save pin as PNG', $saved)
    }
    Wait-For 'PNG save completion' {
        [IO.File]::Exists($saved) -and
            [PinDialogs]::Find($daemon.Id, '#32770', 'Save pin as PNG') -eq [IntPtr]::Zero
    }
    # The daemon processes this request only after writing the PNG.
    $null = Invoke-Control 'status'
    [PinDialogs]::Compare($Image, $saved)

    [PinDialogs]::Menu($pin, $daemon.Id, 'Opacity', 'Decrease opacity')
    $adjusted = (Invoke-Control 'status').views[0]
    if ([Math]::Abs($adjusted.opacity - ($state.views[0].opacity - 0.2)) -gt 0.001) {
        throw 'Expected two opacity steps'
    }
    [PinDialogs]::Menu($pin, $daemon.Id, 'Size', 'Increase size')
    if ((Invoke-Control 'status').views[0].width -le $state.views[0].width) { throw 'Expected zoom' }
    [PinDialogs]::Crop($pin, $daemon.Id)
    Wait-For 'crop drag after menu dismissal' { (Invoke-Control 'status').views[0].cropped }
    [PinDialogs]::Menu($pin, $daemon.Id, 'Reset view', $null)
    Wait-For 'reset crop' { !(Invoke-Control 'status').views[0].cropped }

    [PinDialogs]::Menu($pin, $daemon.Id, 'Click through', $null)
    Wait-For 'native click-through style' { [PinDialogs]::Transparent($pin, $daemon.Id) }
    if (!(Invoke-Control 'status').views[0].click_through) { throw 'Click through missing from status' }
    [PinDialogs]::RestorePin($daemon.Id)
    Wait-For 'per-pin interaction restored' {
        ![PinDialogs]::Transparent($pin, $daemon.Id) -and
        [PinDialogs]::Find($daemon.Id, 'RollingPin.Restore', 'Rolling Pin') -eq [IntPtr]::Zero
    }
    [PinDialogs]::Menu($pin, $daemon.Id, 'Click through', $null)
    Wait-For 'second click through' { [PinDialogs]::Transparent($pin, $daemon.Id) }
    if ((Invoke-Control 'pins interactive').restored -ne 1) { throw 'Expected one pin restored' }
    if ([PinDialogs]::Transparent($pin, $daemon.Id) -or (Invoke-Control 'status').views[0].click_through) {
        throw 'Pin still passes input through after restore'
    }

    $drop = [PinDialogs]::DragOut($pin, $daemon.Id)
    if ([IO.Path]::GetFileName($drop) -notlike 'rolling-pin-pin-*.png' -or $drop -eq $Image -or $drop -eq $saved) {
        throw 'Expected a dedicated temporary PNG'
    }
    [PinDialogs]::Compare($Image, $drop)
    $null = Invoke-Control "close $id"
    Wait-For 'drag PNG cleanup' { ![IO.File]::Exists($drop) }
    if ((Invoke-Control 'status').pin_count -ne 0) { throw 'Pin did not close' }
} finally {
    try {
        if ($null -ne $opener) {
            if (!$opener.HasExited) {
                [PinDialogs]::Dismiss($opener.Id, 'Pin an image')
                [void]$opener.WaitForExit(2500)
            }
            $opener.Dispose()
        }
        if ($null -ne $daemon) {
            if (!$daemon.HasExited) {
                [PinDialogs]::Dismiss($daemon.Id, 'Save pin as PNG')
                $null = Invoke-Control 'quit'
                if (!$daemon.WaitForExit(5000)) { throw 'Test daemon did not quit' }
            }
            $daemon.Dispose()
        }
    } finally {
        if ($null -ne $pointer) { [PinDialogs]::Move($pointer) }
        [void][PinDialogs]::SetThreadDpiAwarenessContext($oldDpi)
        # Only remove our own output. Never delete a path supplied by a drop.
        if ($null -ne $saved) { [IO.File]::Delete($saved) }
        if ($null -ne $scratch) { [IO.Directory]::Delete($scratch.FullName) }
    }
}
[pscustomobject]@{ open = 'passed'; save = 'passed'; click_through = 'passed'; drag_out = 'passed' } | ConvertTo-Json -Compress
