using System.Diagnostics;
using System.IO;
using System.Net.Http;
using System.Text.Json;

namespace DynamicIsland.Services;

/// <summary>
/// Updating without uninstalling anything.
///
/// The installer is a per-user Inno Setup file with one fixed AppId: running a newer one over an existing
/// install replaces the program in place, keeps every setting, note and meeting, and never asks for an
/// uninstall first. What used to be annoying was not the upgrade itself — it was having to find the new
/// file. This class finds it: GitHub's release list, the highest published version, and the setup asset.
///
/// Nothing is installed silently behind the user's back: a check only reports, and the download starts when
/// the button (or the toast) is clicked. The setup then runs with /SILENT /RELAUNCH=1, which is the same
/// in-place upgrade with its progress window showing, and the island comes back as the new version.
/// </summary>
internal static class Updater
{
    /// <summary>
    /// Two repos have shipped releases; the first one wins. Both are read because the project moved and old
    /// installs must still find a newer file wherever it happens to be published.
    /// </summary>
    private static readonly string[] Repos = ["Qjzn/dynamic-island-windows", "Qjzn/Verjot"];

    private static readonly HttpClient Http = CreateClient();

    private static HttpClient CreateClient()
    {
        // 不设全局超时：HttpClient.Timeout 覆盖整个请求（含读完响应体），55 MB 的安装包在慢网下
        // 必然超过 20 秒，之前就是这样被自己掐断的。每个调用各带一个合适的时限。
        var c = new HttpClient { Timeout = System.Threading.Timeout.InfiniteTimeSpan };
        // GitHub answers 403 without a user agent
        c.DefaultRequestHeaders.UserAgent.ParseAdd("Verjot-Updater/" + AppInfo.Version);
        c.DefaultRequestHeaders.Accept.ParseAdd("application/vnd.github+json");
        return c;
    }

    /// <summary>One call, one deadline; the caller's token can still cancel earlier.</summary>
    private static CancellationTokenSource Deadline(TimeSpan limit, CancellationToken ct)
    {
        var cts = CancellationTokenSource.CreateLinkedTokenSource(ct);
        cts.CancelAfter(limit);
        return cts;
    }

    /// <summary>One published release, reduced to what an updater needs.</summary>
    internal sealed record Release(string Version, string PageUrl, string Notes, string? AssetUrl, string? AssetName, long AssetSize)
    {
        public bool CanInstall => !string.IsNullOrEmpty(AssetUrl);
    }

    /// <summary>
    /// True when this copy came from the installer (it has an uninstaller next to it). A portable copy must
    /// not be "upgraded": running the setup would create a second installation somewhere else and leave the
    /// portable folder as stale as before, so that case gets the download page instead.
    /// </summary>
    internal static bool Installed
    {
        get
        {
            try
            {
                string? exe = Environment.ProcessPath;
                if (string.IsNullOrEmpty(exe)) return false;
                string? dir = Path.GetDirectoryName(exe);
                if (string.IsNullOrEmpty(dir)) return false;
                if (File.Exists(Path.Combine(dir, "unins000.exe"))) return true;
                string programs = Path.Combine(
                    Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "Programs", "Verjot");
                return string.Equals(Path.GetFullPath(dir).TrimEnd('\\'), Path.GetFullPath(programs).TrimEnd('\\'),
                                     StringComparison.OrdinalIgnoreCase);
            }
            catch { return false; }
        }
    }

    /// <summary>
    /// The newest published release, or null when the network (or GitHub) says nothing. Drafts and
    /// pre-releases are skipped: only what a user could actually download counts.
    /// </summary>
    internal static async Task<Release?> LatestAsync(CancellationToken ct = default)
    {
        foreach (string repo in Repos)
        {
            var fromApi = await FromApiAsync(repo, ct).ConfigureAwait(false);
            if (fromApi != null) return fromApi;
            // 60 anonymous API calls an hour per address: an office, a hotspot or a VPN shares one, so a
            // 403 is normal here. The Atom feed is not rate limited and carries the same tags.
            var fromFeed = await FromAtomAsync(repo, ct).ConfigureAwait(false);
            if (fromFeed != null) return fromFeed;
        }
        return null;
    }

    private static async Task<Release?> FromApiAsync(string repo, CancellationToken ct)
    {
        try
        {
            using var cts = Deadline(TimeSpan.FromSeconds(15), ct);
            string json = await Http.GetStringAsync(
                $"https://api.github.com/repos/{repo}/releases?per_page=30", cts.Token).ConfigureAwait(false);
            return PickNewest(json);
        }
        catch (HttpRequestException ex) when (ex.StatusCode == System.Net.HttpStatusCode.Forbidden)
        {
            Log.Write($"update: {repo} — the API is rate limited, asking the releases feed instead");
            return null;
        }
        catch (Exception ex)
        {
            Log.Write($"update: {repo} — {ex.GetType().Name}: {ex.Message}");
            return null;
        }
    }

    /// <summary>
    /// The releases feed (Atom). No rate limit, but no assets either: the tag is what it gives, and the
    /// setup's name is a fixed convention in this project, so the download address is built from the tag.
    /// Only used when the API refuses to answer.
    /// </summary>
    internal static async Task<Release?> FromAtomAsync(string repo, CancellationToken ct)
    {
        try
        {
            // github.com 比 api.github.com 慢得多（国内线路尤其），给这条退路多一倍时间
            using var cts = Deadline(TimeSpan.FromSeconds(30), ct);
            string xml = await Http.GetStringAsync($"https://github.com/{repo}/releases.atom", cts.Token).ConfigureAwait(false);
            var best = PickNewestFromFeed(xml, repo);
            if (best != null) Log.Write($"update: {repo} — from the releases feed: v{best.Version}");
            return best;
        }
        catch (Exception ex)
        {
            Log.Write($"update: {repo} feed — {ex.GetType().Name}: {ex.Message}");
            return null;
        }
    }

    /// <summary>
    /// The newest entry in a releases feed. Split out from the request so it can be checked against a
    /// saved feed instead of hoping the network is up when a test runs.
    /// </summary>
    internal static Release? PickNewestFromFeed(string xml, string repo)
    {
        var doc = System.Xml.Linq.XDocument.Parse(xml);
        System.Xml.Linq.XNamespace atom = "http://www.w3.org/2005/Atom";
        Release? best = null;
        Version? bestVersion = null;
        foreach (var entry in doc.Root?.Elements(atom + "entry") ?? [])
        {
            string href = entry.Elements(atom + "link")
                               .Select(l => (string?)l.Attribute("href"))
                               .FirstOrDefault(h => h != null && h.Contains("/releases/tag/")) ?? "";
            if (href.Length == 0) continue;
            string tag = href[(href.LastIndexOf('/') + 1)..];
            var v = ParseVersion(tag);
            if (v == null || (bestVersion != null && v <= bestVersion)) continue;
            string version = v.ToString(3);
            best = new Release(
                version,
                href,
                (string?)entry.Element(atom + "content") ?? "",
                // 资产地址是约定出来的：tag 决定版本号，文件名固定
                $"https://github.com/{repo}/releases/download/{tag}/Daoji-{version}-setup.exe",
                $"Daoji-{version}-setup.exe",
                0);
            bestVersion = v;
        }
        return best;
    }

    private static Release? PickNewest(string json)
    {
        using var doc = JsonDocument.Parse(json);
        if (doc.RootElement.ValueKind != JsonValueKind.Array) return null;
        Release? best = null;
        Version? bestV = null;
        foreach (var r in doc.RootElement.EnumerateArray())
        {
            if (r.TryGetProperty("draft", out var d) && d.ValueKind == JsonValueKind.True) continue;
            if (r.TryGetProperty("prerelease", out var p) && p.ValueKind == JsonValueKind.True) continue;
            string tag = r.TryGetProperty("tag_name", out var t) ? t.GetString() ?? "" : "";
            var v = ParseVersion(tag);
            if (v == null) continue;
            if (bestV != null && v <= bestV) continue;   // the list is not sorted by version: compare every entry

            string page = r.TryGetProperty("html_url", out var h) ? h.GetString() ?? "" : "";
            string notes = r.TryGetProperty("body", out var b) ? b.GetString() ?? "" : "";
            string? assetUrl = null, assetName = null;
            long size = 0;
            if (r.TryGetProperty("assets", out var assets) && assets.ValueKind == JsonValueKind.Array)
                foreach (var a in assets.EnumerateArray())
                {
                    string name = a.TryGetProperty("name", out var n) ? n.GetString() ?? "" : "";
                    if (!name.EndsWith("-setup.exe", StringComparison.OrdinalIgnoreCase)) continue;
                    assetName = name;
                    assetUrl = a.TryGetProperty("browser_download_url", out var u) ? u.GetString() : null;
                    if (a.TryGetProperty("size", out var s) && s.TryGetInt64(out long len)) size = len;
                    break;
                }
            best = new Release(v.ToString(3), page, notes, assetUrl, assetName, size);
            bestV = v;
        }
        return best;
    }

    /// <summary>"daoji-v2.0.4" / "v1.0" / "2.0.4" → 2.0.4</summary>
    private static Version? ParseVersion(string tag)
    {
        int i = 0;
        while (i < tag.Length && !char.IsDigit(tag[i])) i++;
        int start = i;
        while (i < tag.Length && (char.IsDigit(tag[i]) || tag[i] == '.')) i++;
        string digits = tag[start..i].TrimEnd('.');
        if (digits.Length == 0) return null;
        if (Version.TryParse(digits, out var v)) return v;
        return int.TryParse(digits, out int major) ? new Version(major, 0) : null;
    }

    /// <summary>True when <paramref name="candidate"/> is a later version than <paramref name="current"/>.</summary>
    internal static bool IsNewer(string candidate, string current)
    {
        var a = ParseVersion(candidate);
        var b = ParseVersion(current);
        if (a == null) return false;
        if (b == null) return true;
        return a > b;
    }

    /// <summary>
    /// Downloads the setup next to the temp folder and returns its path, or null when what arrived cannot be
    /// the installer (a truncated file, an error page, a proxy that answered instead of GitHub).
    /// </summary>
    internal static async Task<string?> DownloadAsync(Release release, IProgress<double>? progress, CancellationToken ct)
    {
        if (string.IsNullOrEmpty(release.AssetUrl)) return null;
        string dir = Path.Combine(Path.GetTempPath(), "Verjot-update");
        Directory.CreateDirectory(dir);
        string file = Path.Combine(dir, string.IsNullOrEmpty(release.AssetName)
            ? $"Daoji-{release.Version}-setup.exe"
            : release.AssetName!);
        try
        {
            // 55 MB 在 300 KB/s 的线路上要三分钟：给足十分钟，也允许用户自己取消
            using var cts = Deadline(TimeSpan.FromMinutes(10), ct);
            using var resp = await Http.GetAsync(release.AssetUrl, HttpCompletionOption.ResponseHeadersRead, cts.Token).ConfigureAwait(false);
            resp.EnsureSuccessStatusCode();
            long total = resp.Content.Headers.ContentLength ?? release.AssetSize;
            await using (var src = await resp.Content.ReadAsStreamAsync(cts.Token).ConfigureAwait(false))
            await using (var dst = File.Create(file))
            {
                var buffer = new byte[81920];
                long done = 0;
                int read;
                while ((read = await src.ReadAsync(buffer, cts.Token).ConfigureAwait(false)) > 0)
                {
                    await dst.WriteAsync(buffer.AsMemory(0, read), cts.Token).ConfigureAwait(false);
                    done += read;
                    if (total > 0) progress?.Report(Math.Min(1.0, (double)done / total));
                }
            }
            long length = new FileInfo(file).Length;
            // the setup is ~55 MB; anything smaller is an error message saved under its name
            if (length < 5_000_000)
            {
                Log.Write($"update: what came back is not the installer ({length} bytes)");
                TryDelete(file);
                return null;
            }
            return file;
        }
        catch (Exception ex)
        {
            Log.Write($"update: download failed — {ex.GetType().Name}: {ex.Message}");
            TryDelete(file);
            return null;
        }
    }

    private static void TryDelete(string file)
    {
        try { if (File.Exists(file)) File.Delete(file); } catch { }
    }

    /// <summary>
    /// Hands the setup to Windows with the flags the installer understands: /SILENT shows its progress
    /// window without a wizard, /RELAUNCH=1 starts the new version when it is done. Returns false when the
    /// file could not be started at all.
    /// </summary>
    internal static bool RunInstaller(string file)
    {
        try
        {
            var psi = new ProcessStartInfo(file)
            {
                Arguments = "/SILENT /RELAUNCH=1",
                UseShellExecute = true,     // no console window, and the setup may show its own UI
                WorkingDirectory = Path.GetDirectoryName(file) ?? Path.GetTempPath(),
            };
            return Process.Start(psi) != null;
        }
        catch (Exception ex)
        {
            Log.Write($"update: could not start the setup — {ex.GetType().Name}: {ex.Message}");
            return false;
        }
    }

    /// <summary>The release page in the browser: the portable copy's only honest upgrade path.</summary>
    internal static bool OpenPage(Release release) =>
        SafeShell.OpenUrl(string.IsNullOrEmpty(release.PageUrl)
            ? "https://github.com/Qjzn/dynamic-island-windows/releases"
            : release.PageUrl);
}
