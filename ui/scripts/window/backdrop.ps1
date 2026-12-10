param(
    [int]$X, [int]$Y, [int]$Width, [int]$Height, [int]$Margin,
    [long]$Launcher, [int]$LauncherPid, [int]$WindowLeft, [int]$WindowTop, [int]$WindowRight,
    [int]$Parent
)
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
Add-Type -ReferencedAssemblies System.Windows.Forms, System.Drawing @'
using System;
using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Text;
using System.Windows.Forms;
public class ExpBackdrop : Form {
    [StructLayout(LayoutKind.Sequential)] struct RECT { public int Left, Top, Right, Bottom; }
    [DllImport("user32.dll")] static extern bool SetWindowPos(IntPtr hwnd, IntPtr after, int x, int y, int cx, int cy, uint flags);
    [DllImport("user32.dll")] static extern IntPtr GetWindow(IntPtr hwnd, uint command);
    [DllImport("user32.dll")] static extern int GetWindowLongW(IntPtr hwnd, int index);
    [DllImport("user32.dll")] static extern bool IsWindow(IntPtr hwnd);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr hwnd);
    [DllImport("user32.dll")] static extern bool GetWindowRect(IntPtr hwnd, out RECT rect);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint pid);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetClassNameW(IntPtr hwnd, StringBuilder name, int size);
    [DllImport("dwmapi.dll")] static extern int DwmGetWindowAttribute(IntPtr hwnd, int attribute, out int value, int size);
    [DllImport("user32.dll")] static extern IntPtr SetThreadDpiAwarenessContext(IntPtr context);
    static readonly IntPtr PER_MONITOR_AWARE_V2 = new IntPtr(-4);
    const uint GW_HWNDPREV = 3;
    const uint SWP_NOSIZE = 0x1, SWP_NOMOVE = 0x2, SWP_NOACTIVATE = 0x10;
    const int GWL_EXSTYLE = -20, WS_EX_TOPMOST = 0x8, WS_EX_TOOLWINDOW = 0x80, WS_EX_NOACTIVATE = 0x08000000;
    const int DWMWA_CLOAKED = 14;

    readonly IntPtr launcherWindow;
    readonly uint launcherProcess;
    readonly RECT expected;
    readonly RECT region;
    readonly Process parentProcess;
    readonly Timer keeper = new Timer();
    volatile bool stopAsked;
    volatile string stopUnreadable;
    public bool HasFailed { get; private set; }

    // Positions are physical pixels: the window is created on a thread made per-monitor aware, which PowerShell is not.
    public static int Run(int x, int y, int width, int height, int margin, IntPtr launcher, uint launcherPid, int left, int top, int right, int parent) {
        if (SetThreadDpiAwarenessContext(PER_MONITOR_AWARE_V2) == IntPtr.Zero) {
            Console.WriteLine("error cannot place the backdrop in physical pixels");
            return 1;
        }
        Application.EnableVisualStyles();
        var form = new ExpBackdrop(x, y, width, height, launcher, launcherPid, left, top, right, parent);
        form.FormBorderStyle = FormBorderStyle.None;
        form.ShowInTaskbar = false;
        form.StartPosition = FormStartPosition.Manual;
        form.BackColor = System.Drawing.Color.FromArgb(0, 200, 0);
        // The margin keeps other windows away from the region. Kept on the region's screen: Windows cuts a window taller than it.
        var region = new System.Drawing.Rectangle(x, y, width, height);
        var bounds = new System.Drawing.Rectangle(x - margin, y - margin, width + 2 * margin, height + 2 * margin);
        bounds.Intersect(Screen.FromRectangle(region).Bounds);
        form.Bounds = bounds;
        // Placed while still hidden (Handle creates the window), so that it never shows over the launcher.
        form.PlaceUnderLauncher();
        Application.Run(form);
        return form.HasFailed ? 1 : 0;
    }

    ExpBackdrop(int x, int y, int width, int height, IntPtr launcher, uint launcherPid, int left, int top, int right, int parent) {
        region = new RECT { Left = x, Top = y, Right = x + width, Bottom = y + height };
        launcherWindow = launcher;
        launcherProcess = launcherPid;
        expected = new RECT { Left = left, Top = top, Right = right };
        parentProcess = Process.GetProcessById(parent);
        keeper.Interval = 100;
        keeper.Tick += (sender, e) => Keep();
        var stopReader = new System.Threading.Thread(() => {
            try { Console.In.ReadToEnd(); stopAsked = true; } catch (Exception e) { stopUnreadable = e.Message; }
        });
        stopReader.IsBackground = true;
        stopReader.Start();
    }

    protected override bool ShowWithoutActivation { get { return true; } }
    protected override CreateParams CreateParams {
        get { var p = base.CreateParams; p.ExStyle |= WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST; return p; }
    }

    public void PlaceUnderLauncher() {
        SetWindowPos(Handle, launcherWindow, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
    }

    protected override void OnShown(EventArgs e) {
        base.OnShown(e);
        string problem = PlaceProblem() ?? LauncherProblem() ?? OrderProblem();
        if (problem != null) { Fail(problem); return; }
        Console.WriteLine("ready");
        keeper.Start();
    }

    void Keep() {
        if (stopUnreadable != null) { Fail("cannot read the stop request: " + stopUnreadable); return; }
        if (stopAsked || parentProcess.HasExited) { keeper.Stop(); Close(); return; }
        string problem = LauncherProblem();
        if (problem != null) { Fail(problem); return; }
        string intruder = OrderProblem();
        if (intruder == null) return;
        PlaceUnderLauncher();
        Console.WriteLine("restacked " + intruder);
        string still = OrderProblem();
        if (still != null) Fail("cannot stay under the launcher: " + still);
    }

    void Fail(string reason) {
        Console.WriteLine("error " + reason);
        HasFailed = true;
        keeper.Stop();
        Close();
    }

    string PlaceProblem() {
        RECT now;
        GetWindowRect(Handle, out now);
        if (now.Left <= region.Left && now.Top <= region.Top && now.Right >= region.Right && now.Bottom >= region.Bottom) return null;
        return "placed at " + Span(now) + ", which does not cover the capture region " + Span(region);
    }

    static string Span(RECT r) { return r.Left + "," + r.Top + ".." + r.Right + "," + r.Bottom; }

    string LauncherProblem() {
        uint owner;
        if (!IsWindow(launcherWindow) || GetWindowThreadProcessId(launcherWindow, out owner) == 0 || owner != launcherProcess) return "launcher gone";
        RECT now;
        if (IsWindowVisible(launcherWindow) && GetWindowRect(launcherWindow, out now)
            && (now.Left != expected.Left || now.Top != expected.Top || now.Right != expected.Right)) {
            return "launcher moved from " + expected.Left + "," + expected.Top + ".." + expected.Right + " to " + now.Left + "," + now.Top + ".." + now.Right;
        }
        return null;
    }

    // Hidden windows may sit in between (the form's own IME window does): only one that shows over the backdrop counts.
    string OrderProblem() {
        if ((GetWindowLongW(Handle, GWL_EXSTYLE) & WS_EX_TOPMOST) == 0) return "backdrop not topmost";
        RECT own;
        GetWindowRect(Handle, out own);
        for (IntPtr h = GetWindow(Handle, GW_HWNDPREV); h != IntPtr.Zero; h = GetWindow(h, GW_HWNDPREV)) {
            if (h == launcherWindow) return null;
            if (Covers(h, own)) return Describe(h);
        }
        return "launcher not above";
    }

    static bool Covers(IntPtr h, RECT own) {
        int cloaked;
        RECT r;
        if (!IsWindowVisible(h) || !GetWindowRect(h, out r)) return false;
        if (DwmGetWindowAttribute(h, DWMWA_CLOAKED, out cloaked, 4) == 0 && cloaked != 0) return false;
        return r.Left < own.Right && own.Left < r.Right && r.Top < own.Bottom && own.Top < r.Bottom;
    }

    static string Describe(IntPtr h) {
        var name = new StringBuilder(128);
        GetClassNameW(h, name, name.Capacity);
        uint pid;
        GetWindowThreadProcessId(h, out pid);
        return name + " (process " + pid + ")";
    }
}
'@
exit [ExpBackdrop]::Run($X, $Y, $Width, $Height, $Margin, [IntPtr]$Launcher, [uint32]$LauncherPid, $WindowLeft, $WindowTop, $WindowRight, $Parent)
