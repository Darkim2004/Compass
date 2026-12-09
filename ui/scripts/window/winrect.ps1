param([int]$ProcessId)
Add-Type @'
using System;
using System.Runtime.InteropServices;
public static class ExpWin {
    [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
    [StructLayout(LayoutKind.Sequential)] public struct POINT { public int X, Y; }
    public delegate bool EnumProc(IntPtr hwnd, IntPtr data);
    [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc proc, IntPtr data);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint pid);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr hwnd);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr hwnd, out RECT rect);
    [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr hwnd, out RECT rect);
    [DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr hwnd, ref POINT point);
    [DllImport("dwmapi.dll")] public static extern int DwmGetWindowAttribute(IntPtr hwnd, int attribute, out RECT value, int size);
    [DllImport("user32.dll")] public static extern int GetSystemMetrics(int index);
    public static IntPtr Find(uint pid) {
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
}
'@
$hwnd = [ExpWin]::Find([uint32]$ProcessId)
if ($hwnd -eq [IntPtr]::Zero) { throw "no visible window for process $ProcessId" }
$w = New-Object ExpWin+RECT; [void][ExpWin]::GetWindowRect($hwnd, [ref]$w)
$f = New-Object ExpWin+RECT; [void][ExpWin]::DwmGetWindowAttribute($hwnd, 9, [ref]$f, 16)
$c = New-Object ExpWin+RECT; [void][ExpWin]::GetClientRect($hwnd, [ref]$c)
$o = New-Object ExpWin+POINT; [void][ExpWin]::ClientToScreen($hwnd, [ref]$o)
[pscustomobject]@{
    hwnd = $hwnd.ToInt64()
    window = @{ left = $w.Left; top = $w.Top; right = $w.Right; bottom = $w.Bottom }
    frame = @{ left = $f.Left; top = $f.Top; right = $f.Right; bottom = $f.Bottom }
    client = @{ left = $o.X; top = $o.Y; width = $c.Right; height = $c.Bottom }
    screen = @{ left = 0; top = 0; right = [ExpWin]::GetSystemMetrics(0); bottom = [ExpWin]::GetSystemMetrics(1) }
} | ConvertTo-Json -Compress
