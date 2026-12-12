#if DEBUG
using System.Diagnostics;
using System.IO;
using System.Runtime.InteropServices;
using System.Windows;
using System.Windows.Interop;
using System.Windows.Media;
using System.Windows.Media.Imaging;
using DynamicIsland.Services;

namespace DynamicIsland;

/// <summary>
/// <c>--run memalert &lt;dir&gt; &lt;count&gt;</c>：连发 N 条通知，每条之后量一次句柄与私有内存。
///
/// 长采样里看到两个台阶：第一条通知到 GDI +38，第二条又 +10，之后一直不回落。句柄是有限资源
/// （每进程一万个），只涨不还的句柄比内存更能让界面"不稳定"——卡住、画白、点不动。
/// 这条命令专门把这件事量化：一条通知到底留下多少东西。
/// </summary>
public partial class MainWindow
{
    /// <summary>DEBUG：把这一刻的私有内存写进日志，用来定位"哪一步吃掉了几十 MB"。</summary>
    private static void MemProbe(string tag)
    {
        try
        {
            using var me = Process.GetCurrentProcess();
            Log.Write($"memprobe {tag,-26} private={me.PrivateMemorySize64 / 1048576.0,6:0.0}MB  ws={me.WorkingSet64 / 1048576.0,6:0.0}MB");
        }
        catch { }
    }

    private async Task MemAlertAsync(string dir, int count, bool noGlass = false, string mode = "notice")
    {
        Directory.CreateDirectory(dir);
        Settings.ReadOnly = true;
        var log = new List<string>();
        var me = Process.GetCurrentProcess();
        void Say(string line) { log.Add(line); try { File.WriteAllLines(Path.Combine(dir, "memalert.txt"), log); } catch { } }

        string Snap(string tag)
        {
            me.Refresh();
            return $"{tag,-18} gdi={GetGuiResources(me.Handle, 0),4}  user={GetGuiResources(me.Handle, 1),4}  " +
                   $"handles={me.HandleCount,5}  threads={me.Threads.Count,3}  private={me.PrivateMemorySize64 / 1048576.0,6:0.0}MB  " +
                   $"managed={GC.GetTotalMemory(false) / 1048576.0,5:0.0}MB  notices={_alerts.Items.Count}  " +
                   $"window={ActualWidth:0}x{ActualHeight:0} island={Island.ActualWidth:0}x{Island.ActualHeight:0}";
        }

        Say($"verjot {AppInfo.Version} · mode {_mode} · count {count} · glass {_settings.Glass} · lite {Lite}");
        Say($"render tier {RenderCapability.Tier >> 16} · process mode {System.Windows.Media.RenderOptions.ProcessRenderMode} · " +
            $"gc heap committed {GC.GetGCMemoryInfo().TotalCommittedBytes / 1048576.0:0} MB");

        // 玻璃（每帧抓屏 + 着色器）是不是那 80 MB 的来源？关掉它再来一遍就看得出来
        if (noGlass)
        {
            _settings.Glass = false;
            ApplyGlass();
            await Task.Delay(600);
        }
        Say(Snap("before"));

        // 「打开一次岛」本身要不要那 80 MB？不靠通知，直接把岛展开一次
        if (mode is "expand" or "small")
        {
            if (mode == "small")
            {
                // 窗口一直是 600×480 DIP（给最大展开态留的位置），折叠时也只有 200×36 的岛在里面。
                // 把窗口收到岛的大小，再看那 80 MB 还在不在：在 = 离屏表面跟着窗口面积涨。
                Width = Island.ActualWidth + 24;
                Height = Island.ActualHeight + 24;
                await Task.Delay(800);
                Say(Snap("after shrink"));
            }
            SetMode(Mode.Expanded);
            await Task.Delay(1200);
            Say(Snap("after expand"));
            SetMode(Mode.Compact);
            await Task.Delay(1200);
            Say(Snap("after collapse"));
            SetMode(Mode.Expanded);
            await Task.Delay(1200);
            Say(Snap("after 2nd expand"));
            GC.Collect(2, GCCollectionMode.Forced, true, true);
            await Task.Delay(400);
            Say(Snap("after gc"));
            File.WriteAllLines(Path.Combine(dir, "memalert.txt"), log);
            await Task.Delay(150);
            return;
        }

        // 一个 64×64 的图标：真实通知都带一个，句柄问题往往就出在图标转换上
        static ImageSource Icon(byte rgb)
        {
            const int s = 64, stride = s * 4;
            var px = new byte[stride * s];
            for (int i = 0; i < px.Length; i += 4) { px[i] = rgb; px[i + 1] = (byte)(rgb * 2); px[i + 2] = 200; px[i + 3] = 255; }
            var bmp = BitmapSource.Create(s, s, 96, 96, PixelFormats.Bgra32, null, px, stride);
            bmp.Freeze();
            return bmp;
        }

        for (int i = 1; i <= count; i++)
        {
            var notice = new Notice
            {
                Sender = new Sender
                {
                    Name = $"测试程序 {i}",
                    Process = "notepad",
                    Source = NoticeSource.Other,
                    Logo = Icon((byte)(i * 37 % 255)),
                },
                Title = $"第 {i} 条通知",
                Body = "这一条只为量句柄",
                At = DateTime.Now,
            };
            _alerts.Add(notice);
            await Task.Delay(700);          // 让 toast 出现、动画跑完，而不是量到一半的中间态
            Say(Snap($"after #{i}"));

            // 每 10 条给一次机会回收：GC 之后还留着，才是真的留下
            if (i % 10 == 0)
            {
                GC.Collect(2, GCCollectionMode.Forced, true, true);
                GC.WaitForPendingFinalizers();
                await Task.Delay(300);
                Say(Snap($"gc after #{i}"));
            }
        }

        GC.Collect(2, GCCollectionMode.Forced, true, true);
        GC.WaitForPendingFinalizers();
        await Task.Delay(500);
        Say(Snap("final (after gc)"));

        // 关掉窗口再量一次：窗口没销毁的话，句柄会跟着窗口一起留着
        foreach (Window w in Application.Current.Windows) if (w != this) { try { w.Close(); } catch { } }
        await Task.Delay(800);
        Say(Snap("windows closed"));

        File.WriteAllLines(Path.Combine(dir, "memalert.txt"), log);
        await Task.Delay(150);
    }
}
#endif
