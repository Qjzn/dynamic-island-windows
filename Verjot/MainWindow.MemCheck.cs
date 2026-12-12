#if DEBUG
using System.Diagnostics;
using System.IO;
using System.Runtime.InteropServices;
using System.Windows;
using DynamicIsland.Services;

namespace DynamicIsland;

/// <summary>
/// <c>--run memcheck &lt;dir&gt; [seconds]</c>：把内存**按来源拆开**，而不是只看任务管理器那一个数字。
///
/// 任务管理器的"内存"是工作集（working set）：Windows 按需裁剪和补回，所以它天生来回跳；真正要看的
/// 是私有字节与托管堆，以及它们会不会随时间往上爬。这条命令把两者都记下来，并额外数 GDI/USER 句柄、
/// 通知与剪贴板条目、每条的图标是否各自解码了一份——内存问题几乎都在这几个地方。
/// </summary>
public partial class MainWindow
{
    [DllImport("user32.dll")] private static extern uint GetGuiResources(IntPtr hProcess, uint uiFlags);

    private async Task MemCheckAsync(string dir, int seconds)
    {
        Directory.CreateDirectory(dir);
        var log = new List<string>();
        var me = Process.GetCurrentProcess();
        log.Add($"verjot {AppInfo.Version} · {Environment.OSVersion.Version} · uptime {DateTime.Now - me.StartTime:hh\\:mm\\:ss}");
        log.Add($"light graphics {Lite} · glass {_settings.Glass} · waves {_settings.LiquidWaves} · dark {_settings.DarkTheme} · theme {_settings.ThemeId}");
        log.Add("");

        var samples = new List<string>();
        for (int i = 0; i <= seconds / 5; i++)
        {
            me.Refresh();
            var info = GC.GetGCMemoryInfo();
            long managed = GC.GetTotalMemory(false);
            samples.Add(string.Format(
                "{0,8}  ws={1,6:0.0}MB  private={2,6:0.0}MB  managed={3,6:0.0}MB  committed={4,6:0.0}MB  handles={5,5}  threads={6,3}  gdi={7,4}  user={8,4}",
                i * 5 + "s",
                me.WorkingSet64 / 1048576.0, me.PrivateMemorySize64 / 1048576.0, managed / 1048576.0,
                info.TotalCommittedBytes / 1048576.0, me.HandleCount, me.Threads.Count,
                GetGuiResources(me.Handle, 0), GetGuiResources(me.Handle, 1)));
            if (i < seconds / 5) await Task.Delay(5000);
        }
        log.Add("-- over time --");
        log.AddRange(samples);

        // who keeps what: the lists the app grows, and whether each notice carries its own copy of an icon
        var notices = _alerts.Items;
        var logos = new List<System.Windows.Media.ImageSource>();
        foreach (var n in notices)
        {
            var logo = n.Sender.Logo;
            if (logo == null || logos.Any(x => ReferenceEquals(x, logo))) continue;
            logos.Add(logo);
        }
        int distinctLogos = logos.Count;
        int withLogo = notices.Count(n => n.Sender.Logo != null);
        long logoPixels = logos.Sum(l => (long)(l as System.Windows.Media.Imaging.BitmapSource)!.PixelWidth * ((System.Windows.Media.Imaging.BitmapSource)l).PixelHeight * 4);
        log.Add("");
        log.Add($"notices: {notices.Count} (max {NotificationHub.MaxItems}) · unread {_alerts.Unread} · with icon {withLogo} · distinct icon bitmaps {distinctLogos} · icon pixels {(logoPixels / 1048576.0):0.0} MB if all kept");
        log.Add($"clips: {_clips.Count} · pictures {_clips.Count(c => c.Image != null)} · decoded picture bytes {_clips.Where(c => c.Image != null).Sum(c => (long)c.Image!.PixelWidth * c.Image.PixelHeight * 4) / 1048576.0:0.0} MB");
        // 预览必须是"自己的一份像素"：如果是 TransformedBitmap，它会把整张原图钉在内存里
        foreach (var c in _clips.Where(c => c.Image != null).Take(5))
        {
            var img = c.Image!;
            bool wrapped = img is System.Windows.Media.Imaging.TransformedBitmap;
            log.Add($"  picture {img.PixelWidth}x{img.PixelHeight} · {img.GetType().Name} · keeps original alive: {wrapped}");
        }
        log.Add($"windows: {Application.Current.Windows.Count}");
        int children = Process.GetProcesses().Count(p => p.ProcessName.Contains("msedgewebview2", StringComparison.OrdinalIgnoreCase));
        log.Add($"webview2 processes on this machine: {children} (the music tab loads one only when opened)");

        long before = GC.GetTotalMemory(false);
        GC.Collect(2, GCCollectionMode.Forced, true, true);
        GC.WaitForPendingFinalizers();
        GC.Collect(2, GCCollectionMode.Forced, true, true);
        long after = GC.GetTotalMemory(true);
        me.Refresh();
        log.Add("");
        log.Add($"forced GC: managed {before / 1048576.0:0.0} MB -> {after / 1048576.0:0.0} MB (that difference is garbage, not a leak)");
        log.Add($"after GC: private {me.PrivateMemorySize64 / 1048576.0:0.0} MB · ws {me.WorkingSet64 / 1048576.0:0.0} MB");
        // 「复制诊断」里那一行必须真的能出来（不是靠单元测试猜的）
        log.Add("");
        log.Add(MemorySummary());

        File.WriteAllLines(Path.Combine(dir, "memcheck.txt"), log);
        await Task.Delay(100);
    }
}
#endif
