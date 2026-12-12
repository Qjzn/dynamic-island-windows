#if DEBUG
using System.IO;
using System.Windows;
using System.Windows.Controls;
using DynamicIsland.Services;

namespace DynamicIsland;

/// <summary>
/// <c>--run updatecheck &lt;dir&gt;</c>：验证更新链路——版本比较、GitHub 上的最新版与安装包地址、
/// 以及设置页那张卡片在"已是最新""发现新版""便携版"三种状态下的样子。
/// 不下载、不安装：这条命令只问、只看。
/// </summary>
public partial class MainWindow
{
    private async Task UpdateCheckAsync(string dir)
    {
        Directory.CreateDirectory(dir);
        _snapDir = dir;
        var log = new List<string> { $"current           : v{AppInfo.Version}" };
        log.Add($"installed         : {Updater.Installed}   (setup has an uninstaller next to it)");
        log.Add($"process           : {Environment.ProcessPath}");

        var release = await Updater.LatestAsync();
        if (release == null)
            log.Add("latest            : NULL — GitHub not reachable (the card must say so, not crash)");
        else
        {
            log.Add($"latest            : v{release.Version}");
            log.Add($"asset             : {release.AssetName} · {release.AssetSize / 1048576.0:0.0} MB");
            log.Add($"asset url         : {release.AssetUrl}");
            log.Add($"page              : {release.PageUrl}");
            log.Add($"notes chars       : {(release.Notes ?? "").Length}");
            log.Add($"newer than us     : {Updater.IsNewer(release.Version, AppInfo.Version)}");
        }

        // 接口每小时只给 60 次匿名调用，撞上限时必须还能从 releases.atom 拿到版本号。
        // 线上那条会被网络（或代理）掐掉，所以另有一份真实格式的 feed 做离线断言。
        foreach (string repo in new[] { "Qjzn/dynamic-island-windows", "Qjzn/Verjot" })
        {
            var feed = await Updater.FromAtomAsync(repo, default);
            log.Add(feed == null
                ? $"feed {repo,-30}: NULL"
                : $"feed {repo,-30}: v{feed.Version} · {feed.AssetUrl}");
        }
        const string sample = """
            <feed xmlns="http://www.w3.org/2005/Atom">
              <entry><link rel="alternate" href="https://github.com/Qjzn/dynamic-island-windows/releases/tag/daoji-v2.0.4"/><content>old</content></entry>
              <entry><link rel="alternate" href="https://github.com/Qjzn/dynamic-island-windows/releases/tag/nightly"/><content>no version</content></entry>
              <entry><link rel="alternate" type="text/html" href="https://github.com/Qjzn/dynamic-island-windows/releases/tag/daoji-v2.0.10"/><content>newest</content></entry>
              <entry><link rel="alternate" href="https://github.com/Qjzn/dynamic-island-windows/releases/tag/daoji-v2.0.9"/><content>older</content></entry>
            </feed>
            """;
        var picked = Updater.PickNewestFromFeed(sample, "Qjzn/dynamic-island-windows");
        log.Add($"feed parse sample : {(picked == null ? "NULL want v2.0.10  FAIL" : $"v{picked.Version} want v2.0.10  {(picked.Version == "2.0.10" ? "PASS" : "FAIL")}  · {picked.AssetUrl}")}");

        // 版本比较：一行一个预期值，对不上就是解析出了问题
        (string A, string B, bool Want)[] cases =
        [
            ("2.0.6", "2.0.5", true), ("2.0.5", "2.0.5", false), ("2.0.4", "2.0.5", false),
            ("1.0", "2.0.5", false), ("2.0.10", "2.0.9", true), ("daoji-v2.1.0", "2.0.5", true),
        ];
        foreach (var (a, b, want) in cases)
            log.Add($"compare {a,-14} vs {b,-6} -> {Updater.IsNewer(a, b),-5} want {want}  {(Updater.IsNewer(a, b) == want ? "PASS" : "FAIL")}");

        // 升级后第一句：该说话时说，不该说时闭嘴（同版、空戳、降级都不许出声）
        (string Seen, string Current, bool Want)[] greetings =
        [
            ("2.0.6", "2.0.7", true), ("2.0.7", "2.0.7", false), ("", "2.0.7", false), ("2.0.9", "2.0.7", false),
        ];
        foreach (var (seen, current, want) in greetings)
        {
            string? line = VersionChangeGreeting(seen, current);
            bool ok = (line != null) == want;
            log.Add($"greeting {seen,-6} -> {current,-6} : {(line ?? "null"),-18} {(ok ? "PASS" : "FAIL")}");
        }
        log.Add($"last checked text : '{LastCheckedText()}'");

        // ---- the card itself
        if (_hidden) ShowIsland();
        SetMode(Mode.Expanded);
        TabSettings.IsChecked = true;
        await Task.Delay(700);
        var behaviour = SettingsNavRow.Children.OfType<RadioButton>().FirstOrDefault(c => (c.Content as string) == "行为");
        if (behaviour != null) behaviour.IsChecked = true;
        await Task.Delay(900);
        SettingsScroll.ScrollToEnd();
        await Task.Delay(600);
        log.Add($"card idle         : '{UpdateLine.Text}'");
        log.Add($"button idle       : '{UpdateBtn.Content}'");
        Save("update-1-idle.png");

        // 发现新版：真的用线上那个版本，没有就编一个 9.9.9，卡片的样子必须一样
        var fake = release is { } r && Updater.IsNewer(r.Version, AppInfo.Version)
            ? r
            : new Updater.Release("9.9.9", "https://github.com/Qjzn/dynamic-island-windows/releases",
                                  "## 占位\n- 这一条只是为了画出卡片", "https://example.com/x-setup.exe", "Daoji-9.9.9-setup.exe", 0);
        Announce(fake, manual: false);
        await Task.Delay(900);
        log.Add($"card found        : '{UpdateLine.Text}'");
        log.Add($"button found      : '{UpdateBtn.Content}'  notes {(UpdateNotesBtn.Visibility == Visibility.Visible ? "shown" : "hidden")}");
        Save("update-2-found.png");

        // 没有新版：说明文字必须明确说"已是最新"，并且按钮退回"检查更新"
        _updateFound = null;
        if (UpdateLine != null) UpdateLine.Text = V.T($"已是最新版 v{AppInfo.Version}。", $"You are up to date on v{AppInfo.Version}.");
        UpdateBtnLabel();
        await Task.Delay(600);
        log.Add($"card up-to-date   : '{UpdateLine.Text}'  | button '{UpdateBtn.Content}'");
        Save("update-3-current.png");

        File.WriteAllLines(Path.Combine(dir, "update.txt"), log);
        await Task.Delay(150);
    }
}
#endif
