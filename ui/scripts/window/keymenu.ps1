# For check-window.mjs (#44): posts WM_SYSCOMMAND with SC_KEYMENU, what a lone
# Alt press and release makes DefWindowProc send, to the shown launcher window
# that start.ps1 started, and prints one JSON line with its UI thread's
# GetGUIThreadInfo flags before and after. GUI_INMENUMODE (0x4) after it means
# the next key would be swallowed. A window message, not a keystroke: nothing
# is typed. WM_CANCELMODE then ends any menu mode it entered.
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path "$PSScriptRoot\..\..\..").Path
$launcherPid = [int](Get-Content -LiteralPath (Join-Path $root '.tools\ui-test\ui.pid'))
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
using System.Text;
public static class CompassKeyMenu {
    delegate bool EnumProc(IntPtr h, IntPtr l);
    [StructLayout(LayoutKind.Sequential)] struct RECT { public int l, t, r, b; }
    [StructLayout(LayoutKind.Sequential)] struct GUITHREADINFO {
        public int cbSize, flags; public IntPtr active, focus, capture, menuOwner, moveSize, caret; public RECT caretRect; }
    [DllImport("user32.dll")] static extern bool EnumWindows(EnumProc p, IntPtr l);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr h);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
    [DllImport("user32.dll")] static extern bool GetGUIThreadInfo(uint thread, ref GUITHREADINFO info);
    [DllImport("user32.dll")] static extern bool PostMessage(IntPtr h, uint message, IntPtr w, IntPtr l);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetClassName(IntPtr h, StringBuilder s, int n);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetWindowText(IntPtr h, StringBuilder s, int n);
    const uint WM_SYSCOMMAND = 0x0112, WM_CANCELMODE = 0x001F, SC_KEYMENU = 0xF100;
    static string Text(IntPtr h, bool title) {
        var s = new StringBuilder(256);
        if (title) GetWindowText(h, s, 256); else GetClassName(h, s, 256);
        return s.ToString();
    }
    static int Flags(IntPtr h) {
        uint pid;
        var info = new GUITHREADINFO();
        info.cbSize = Marshal.SizeOf(info);
        GetGUIThreadInfo(GetWindowThreadProcessId(h, out pid), ref info);
        return info.flags;
    }
    public static string Run(uint launcherPid) {
        IntPtr window = IntPtr.Zero;
        EnumWindows((h, l) => {
            uint pid;
            GetWindowThreadProcessId(h, out pid);
            if (pid == launcherPid && Text(h, false) == "Tauri Window" && Text(h, true) == "Compass") { window = h; return false; }
            return true;
        }, IntPtr.Zero);
        bool visible = window != IntPtr.Zero && IsWindowVisible(window);
        int before = -1, after = -1;
        if (visible) {
            before = Flags(window);
            PostMessage(window, WM_SYSCOMMAND, (IntPtr)SC_KEYMENU, IntPtr.Zero);
            System.Threading.Thread.Sleep(300);
            after = Flags(window);
            PostMessage(window, WM_CANCELMODE, IntPtr.Zero, IntPtr.Zero);
            System.Threading.Thread.Sleep(100);
        }
        return "{\"found\":" + (window != IntPtr.Zero ? "true" : "false") + ",\"visible\":" + (visible ? "true" : "false")
            + ",\"before\":" + before + ",\"after\":" + after + "}";
    }
}
'@
[CompassKeyMenu]::Run($launcherPid)
