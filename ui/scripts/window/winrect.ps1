param([int]$ProcessId)
Add-Type @'
using System;
using System.Runtime.InteropServices;
public static class ExpWin {
    [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
    [StructLayout(LayoutKind.Sequential)] public struct POINT { public int X, Y; }
    public delegate bool EnumProc(IntPtr hwnd, IntPtr data);
    [DllImport("user32.dll")] static extern bool EnumWindows(EnumProc proc, IntPtr data);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint pid);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr hwnd);
    [DllImport("user32.dll")] static extern bool GetWindowRect(IntPtr hwnd, out RECT rect);
    [DllImport("user32.dll")] static extern bool GetClientRect(IntPtr hwnd, out RECT rect);
    [DllImport("user32.dll")] static extern bool ClientToScreen(IntPtr hwnd, ref POINT point);
    [DllImport("dwmapi.dll")] static extern int DwmGetWindowAttribute(IntPtr hwnd, int attribute, out RECT value, int size);
    [DllImport("user32.dll")] static extern int GetSystemMetrics(int index);
    [DllImport("user32.dll")] static extern uint GetDpiForWindow(IntPtr hwnd);
    [DllImport("user32.dll")] static extern IntPtr GetWindowDpiAwarenessContext(IntPtr hwnd);
    [DllImport("user32.dll")] static extern int GetAwarenessFromDpiAwarenessContext(IntPtr context);
    [DllImport("user32.dll")] static extern IntPtr SetThreadDpiAwarenessContext(IntPtr context);
    static readonly IntPtr PER_MONITOR_AWARE_V2 = new IntPtr(-4);

    public class Geometry {
        public long Hwnd;
        public uint Dpi;
        public int Awareness;
        public RECT Window, Frame, Client;
        public POINT Origin;
        public int ScreenWidth, ScreenHeight;
    }

    static IntPtr Find(uint pid) {
        IntPtr found = IntPtr.Zero; int best = 0;
        EnumWindows((h, d) => {
            uint owner; GetWindowThreadProcessId(h, out owner);
            RECT r;
            if (owner == pid && IsWindowVisible(h) && GetWindowRect(h, out r)) {
                int area = (r.Right - r.Left) * (r.Bottom - r.Top);
                if (area > best) { best = area; found = h; }
            }
            return true;
        }, IntPtr.Zero);
        return found;
    }

    // PowerShell is DPI-unaware, which would scale some of these values and not others: read them all in physical pixels.
    public static Geometry Read(uint pid) {
        IntPtr previous = SetThreadDpiAwarenessContext(PER_MONITOR_AWARE_V2);
        if (previous == IntPtr.Zero) throw new InvalidOperationException("cannot read window positions in physical pixels");
        try {
            IntPtr hwnd = Find(pid);
            if (hwnd == IntPtr.Zero) return null;
            var g = new Geometry {
                Hwnd = hwnd.ToInt64(),
                Dpi = GetDpiForWindow(hwnd),
                Awareness = GetAwarenessFromDpiAwarenessContext(GetWindowDpiAwarenessContext(hwnd)),
            };
            GetWindowRect(hwnd, out g.Window);
            DwmGetWindowAttribute(hwnd, 9, out g.Frame, 16);
            GetClientRect(hwnd, out g.Client);
            ClientToScreen(hwnd, ref g.Origin);
            g.ScreenWidth = GetSystemMetrics(0);
            g.ScreenHeight = GetSystemMetrics(1);
            return g;
        } finally {
            SetThreadDpiAwarenessContext(previous);
        }
    }
}
'@
$g = [ExpWin]::Read([uint32]$ProcessId)
if ($null -eq $g) { throw "no visible window for process $ProcessId" }
[pscustomobject]@{
    hwnd = $g.Hwnd
    dpi = $g.Dpi
    awareness = $g.Awareness
    window = @{ left = $g.Window.Left; top = $g.Window.Top; right = $g.Window.Right; bottom = $g.Window.Bottom }
    frame = @{ left = $g.Frame.Left; top = $g.Frame.Top; right = $g.Frame.Right; bottom = $g.Frame.Bottom }
    client = @{ left = $g.Origin.X; top = $g.Origin.Y; width = $g.Client.Right; height = $g.Client.Bottom }
    screen = @{ left = 0; top = 0; right = $g.ScreenWidth; bottom = $g.ScreenHeight }
} | ConvertTo-Json -Compress
