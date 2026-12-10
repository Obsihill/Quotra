// Synthetic host for the original EdgeWatcher.cs; no real Windows APIs are used.
using System;
using System.Reflection;

namespace Microsoft.UI.Dispatching
{
    internal sealed class DispatcherQueue
    {
        public static DispatcherQueue GetForCurrentThread() => new();
        public DispatcherQueueTimer CreateTimer() => new();
    }
    internal sealed class DispatcherQueueTimer
    {
        public TimeSpan Interval { get; set; }
        public bool IsRepeating { get; set; }
        public event EventHandler<object>? Tick;
        public void Start() { }
        public void Stop() { }
    }
}
namespace Quotra.WinUI.Interop
{
    internal static class TestClock
    {
        public static DateTimeOffset Now { get; set; }
    }
    internal static class Log { public static void Write(string _) { } }
    internal static class CursorProbe
    {
        public static bool TryGet(out Native.POINT point) { point = default; return false; }
    }
    internal readonly record struct Rect(int Top);
    internal sealed record MonitorInfo(Rect Monitor);
    internal static class ScreenInfo
    {
        public static int Top;
        public static MonitorInfo? FromPoint(int x, int y) => new MonitorInfo(new Rect(Top));
        public static string Describe(MonitorInfo monitor) => "synthetic";
    }
    internal static class Native
    {
        public delegate IntPtr LowLevelMouseProc(int code, IntPtr wParam, IntPtr lParam);
        public const int WH_MOUSE_LL = 14, WM_MOUSEMOVE = 0x200;
        public struct POINT { public int X, Y; }
        public struct MSLLHOOKSTRUCT { public POINT pt; }
        public static IntPtr GetModuleHandleW(string? _) => throw new InvalidOperationException("unexpected OS call");
        public static IntPtr SetWindowsHookExW(int _, LowLevelMouseProc __, IntPtr ___, int ____) => throw new InvalidOperationException("unexpected OS call");
        public static IntPtr CallNextHookEx(IntPtr _, int __, IntPtr ___, IntPtr ____) => throw new InvalidOperationException("unexpected OS call");
        public static bool UnhookWindowsHookEx(IntPtr _) => throw new InvalidOperationException("unexpected OS call");
    }
    internal static class Program
    {
        private static void Main()
        {
            var watcher = new EdgeWatcher();
            var consider = typeof(EdgeWatcher).GetMethod("Consider", BindingFlags.NonPublic | BindingFlags.Instance)!;
            bool fired = false;
            watcher.Triggered += (_, _) => fired = true;
            string? line;
            while ((line = Console.ReadLine()) != null)
            {
                if (line == "R") { watcher.Rearm(); Console.WriteLine("R"); continue; }
                var fields = line.Split(' ');
                int x = int.Parse(fields[0]), y = int.Parse(fields[1]), top = int.Parse(fields[2]);
                long millis = long.Parse(fields[3]);
                TestClock.Now = DateTimeOffset.UnixEpoch.AddMilliseconds(millis);
                ScreenInfo.Top = top;
                fired = false;
                consider.Invoke(watcher, new object[] { x, y });
                Console.WriteLine(fired ? "1" : "0");
            }
        }
    }
}
