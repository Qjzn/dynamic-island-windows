using System.Diagnostics;
using System.IO;
using System.Runtime.InteropServices;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Input;
using System.Windows.Media;
using System.Windows.Media.Animation;
using System.Windows.Threading;
using DynamicIsland.Services;

namespace DynamicIsland;

/// <summary>
/// Verjot, the Alerts page: every notification of the computer in one list — Windows' own toasts with their text,
/// and WeChat and WeCom, which blink in the taskbar instead of sending toasts. A new one folds the pill out into a
/// notice (queued: each gets its moment); the ones not looked at yet are counted in the pill.
/// </summary>
public partial class MainWindow
{
    private readonly ToastReader _toasts = new();
    private readonly NotificationHub _alerts = new();
    private NoticeSource? _alertFilter;
    private bool _alertsBusy;
    private long _alertIds;
    private (string? Process, string? ExePath, DateTime At)? _broughtUp;
    private readonly Dictionary<string, DateTime> _blinkAt = [];

    // the notice the toast is showing right now, and the window that has been in front since when
    private Notice? _toastNotice;
    private IntPtr _frontWindow;
    private DateTime _frontSince;

    // notices waiting for the folded pill
    private readonly Queue<Notice> _alertQueue = new();
    private DateTime _alertShownAt;

    private static readonly Color WeChatTint = Color.FromRgb(0x07, 0xC1, 0x60);
    private static readonly Color WeComTint = Color.FromRgb(0x2E, 0x6B, 0xEF);
    private static readonly Color SystemTint = Color.FromRgb(0x5A, 0x60, 0x6C);
    private static readonly Color OtherTint = Color.FromRgb(0x3A, 0x7B, 0xE8);

    private static Brush Tint(NoticeSource source) => new SolidColorBrush(source switch
    {
        NoticeSource.WeChat => WeChatTint,
        NoticeSource.WeCom => WeComTint,
        NoticeSource.System => SystemTint,
        _ => OtherTint,
    });

    private static string SourceName(NoticeSource source) => source switch
    {
        NoticeSource.WeChat => V.T("微信", "WeChat"),
        NoticeSource.WeCom => V.T("企业微信", "WeCom"),
        NoticeSource.System => V.T("系统", "System"),
        _ => "",
    };

    private void InitAlerts()
    {
        TabNotify.Content = V.T("通知", "Alerts");
        NotifyFilterAll.Content = V.T("全部", "All");
        NotifyFilterWeChat.Content = V.T("微信", "WeChat");
        NotifyFilterWeCom.Content = V.T("企业微信", "WeCom");
        NotifyFilterSystem.Content = V.T("系统", "System");
        NotifyFilterOther.Content = V.T("其他", "Other");
        NotifyClear.Content = V.T("一键已读清除", "Read & clear");
        NotifyFootnote.Text = V.T("微信和企业微信不弹系统通知，岛体只提示有新消息。", "WeChat and WeCom blink instead: the island says so.");
        // 点一条：打开它，并且把它从记录里拿掉——卡片本来就飞走了，记录再留着，切页签时它又会回来，
        // "共 N 条"也和页上看到的行数对不上。Toast 那边一直是这么做的。
        NotifyList.Open += n => { BringUp(n); _alerts.Remove(n); };
        // 鼠标在通知列表里活动时，标签栏的悬停不许换页：点完一条、卡片飞走，光标正好落在标签栏上，
        // 之前会把页面切到剪贴板，目标通知随之消失
        NotifyList.PreviewMouseMove += (_, _) => _tabHoverBlockUntil = DateTime.Now.AddMilliseconds(800);
        NotifyList.Dismissed += n => _alerts.Remove(n);
        NotifyList.Resized += () => Remeasure();   // the cards unfold: the island grows with them
        _alerts.Added += n => Dispatcher.BeginInvoke(() => OnAlertAdded(n));
        _alerts.Changed += () => Dispatcher.BeginInvoke(OnAlertsChanged);
        try { _ = InitAlertReaderAsync(); }
        catch (Exception ex) { Log.Error("alerts: start", ex); }
    }

    private async Task InitAlertReaderAsync()
    {
        await _toasts.InitAsync();
        await _toasts.PollAsync();   // what is already there is not news
        RefreshAlertStatus();
        if (_mode == Mode.Expanded && TabNotify.IsChecked == true) RenderAlerts();
    }

    // ---------------------------------------------------------------- reading, once a second

    private async Task PollAlertsAsync()
    {
        if (!_settings.MirrorNotifications || _alertsBusy) return;   // reading is off: nothing to do every second
        _alertsBusy = true;
        try
        {
            var fresh = await Task.Run(() => _toasts.PollAsync());
            foreach (var toast in fresh)
            {
                var sender = await Task.Run(() => SenderResolver.Resolve(toast.App, toast.Aumid, toast.Id, toast.Logo));
                if (IsOwnNotice(sender)) continue;   // the island does not report its own notices back to itself
                var lines = toast.Lines.Where(l => l.Trim().Length > 0).ToList();
                var notice = new Notice { Id = Interlocked.Increment(ref _alertIds), Sender = sender, At = toast.At.LocalDateTime };
                // a toast usually starts with the program's own name: the text of the message is what follows
                int first = lines.Count > 0 && Same(lines[0], sender.Name) ? 1 : 0;
                notice.Title = lines.Count > first ? lines[first] : sender.Name;
                notice.Body = lines.Skip(first + 1).Any() ? string.Join("\n", lines.Skip(first + 1)) : "";
                _alerts.Add(notice);
            }
        }
        catch (Exception ex) { Log.Error("alerts: poll", ex); }
        finally { _alertsBusy = false; }
    }

    private static bool Same(string a, string b) => a.Trim().Equals(b.Trim(), StringComparison.OrdinalIgnoreCase);

    /// <summary>
    /// A notice of this program itself (its exe, its name, an id that carries its path): the island already said
    /// it — reading it back from Windows would only repeat it and keep the pill from resting.
    /// </summary>
    private static bool IsOwnNotice(Sender s)
    {
        string own = Environment.ProcessPath ?? "";
        if (s.ExePath is { Length: > 0 } exe && exe.Equals(own, StringComparison.OrdinalIgnoreCase)) return true;
        if (s.Process is { Length: > 0 } proc && proc.Equals("Verjot", StringComparison.OrdinalIgnoreCase)) return true;
        if (s.Aumid is { Length: > 0 } id && id.Contains("Verjot", StringComparison.OrdinalIgnoreCase)) return true;
        return s.Name is "岛记" or "Verjot";
    }

    /// <summary>
    /// A taskbar button started to blink. WeChat and WeCom say "new messages" only this way; true when the blink
    /// became an alert (Atoll's own way with a blinking messenger is not needed then).
    /// </summary>
    private bool OnTaskbarBlink(IntPtr window)
    {
        if (!_settings.MirrorNotifications || window == Native.GetForegroundWindow()) return false;   // you are looking at it
        Native.GetWindowThreadProcessId(window, out uint pid);
        string name;
        try { using var p = Process.GetProcessById((int)pid); name = p.ProcessName; } catch { return false; }
        var source = name is "Weixin" or "WeChat" ? NoticeSource.WeChat : name is "WXWork" or "WXWorkWeb" ? NoticeSource.WeCom : (NoticeSource?)null;
        bool foreign = source == null && FlashFallback && MessengerProcesses.Any(m => name.Contains(m, StringComparison.OrdinalIgnoreCase));
        if (source == null && !foreign) return false;

        var now = DateTime.Now;
        if (_blinkAt.TryGetValue(name, out var at) && now - at < TimeSpan.FromSeconds(8)) return true;   // one blink series = one notice
        _blinkAt[name] = now;
        // a system toast of the same app said it a moment ago (a share, a call): not again
        if (source != null && _alerts.Items.Any(a => a.HasBody && a.Sender.Source == source && now - a.At < TimeSpan.FromSeconds(12))) return true;
        Log.Write("taskbar blink: " + name);
        AddBlinkNotice(name, window, source, source == null ? ProgressWatcher.Friendly(name) : SourceName(source.Value));
        return true;
    }

    private void AddBlinkNotice(string process, IntPtr window, NoticeSource? source, string name)
    {
        Native.GetWindowThreadProcessId(window, out uint pid);
        string? exe = Native.ProcessPath(pid);
        _alerts.Add(new Notice
        {
            Id = Interlocked.Increment(ref _alertIds),
            Sender = new Sender
            {
                Name = name, Process = process, Source = source ?? NoticeSource.Other, ExePath = exe,
                Logo = exe is { Length: > 0 } ? Services.SenderResolver.IconOf(exe) : null,   // 真实应用图标，而不是字形兜底
            },
            HasBody = false, Window = window, At = DateTime.Now,
        });
    }

    // ---------------------------------------------------------------- the page

    private bool MatchesFilter(Notice n) => _alertFilter == null || n.Sender.Source == _alertFilter;

    /// <summary>The page is shown: the list as it is now.</summary>
    private void OpenAlertsPage()
    {
        RenderAlerts();
        RefreshAlertStatus();
    }

    private void RenderAlerts()
    {
        var items = _alerts.Items.Where(MatchesFilter).ToList();
        NotifyList.Show(items);          // 这一行曾在加计数时被我误删：页上有计数、列表却是空的
        UpdateNotifyCount(items);
    }

    /// <summary>
    /// The count line and the empty-state text. Called on every change — clicking a notice marks it read and
    /// the card leaves the list, and the numbers must follow at once, not when the tab is switched.
    /// </summary>
    private void UpdateNotifyCount(List<Notice>? shown = null)
    {
        if (NotifyCount == null) return;
        var items = shown ?? _alerts.Items.Where(MatchesFilter).ToList();
        int unreadShown = items.Count(n => !n.Read);
        // 计数只说"这一页上有什么"：筛选器开着时，全库数会把空列表说成"有 N 条"
        NotifyCount.Text = _alertFilter == null
            ? V.T($"未读 {unreadShown} · 共 {items.Count} 条", $"{unreadShown} unread · {items.Count} total")
            : V.T($"未读 {unreadShown} · 共 {items.Count} 条（筛选中，全库 {_alerts.Items.Count} 条）",
                  $"{unreadShown} unread · {items.Count} shown ({_alerts.Items.Count} in all)");
        NotifyEmpty.Visibility = items.Count == 0 ? Visibility.Visible : Visibility.Collapsed;
        NotifyEmpty.Text = items.Count == 0 && _alerts.Items.Count > 0
            ? V.T($"这个筛选下没有通知（全库共 {_alerts.Items.Count} 条）", $"Nothing under this filter ({_alerts.Items.Count} in all)")
            : _toasts.Available ? V.T("还没有通知", "No notifications yet")
            : V.T("还没有通知 — 通知读取没有开启，见上面的提示", "No notifications yet — reading is off, see above");
    }

    private void OnAlertsChanged()
    {
        NotifyList.Refresh();
        _unread = _alerts.Unread;
        UpdateNotifyCount();   // 实时：点掉一条、划走一条，数字立刻跟着变
    }

    private void OnAlertAdded(Notice n)
    {
        Log.Write($"alert: {n.Sender.Name} / {(n.HasBody ? n.Title : V.T("有新消息", "New message"))}");
#if DEBUG
        MemProbe("alert in");
#endif
        _unread = _alerts.Unread;
        if (_resting) ExitRest();   // a notice: the island comes back and stays while it is unread
        RestartRestWait();          // a timed choice counts its minutes from the newest notice
#if DEBUG
        MemProbe("after exit/restwait");
#endif
        if (_mode == Mode.Expanded && TabNotify.IsChecked == true && MatchesFilter(n))
        {
            if (!NotifyList.Shows(n)) NotifyList.Insert(n);   // seen right as it comes: on the page
            NotifyEmpty.Visibility = Visibility.Collapsed;
            return;
        }
        if (_mode is Mode.Expanded or Mode.Claude or Mode.Drop or Mode.Command)
        {
            ShowAlertToast(n);   // beside the open island; the island itself is not folded
            return;
        }
        if (_alertQueue.Count >= 6) _alertQueue.Dequeue();   // the oldest gives way
        _alertQueue.Enqueue(n);
        PumpAlerts();
#if DEBUG
        MemProbe("after pump");
#endif
    }

    /// <summary>Every 250 ms: the unread counter, the next notice of the queue, and what has been seen.</summary>
    private void UpdateAlerts()
    {
        _unread = _alerts.Unread;
        PumpAlerts();
        // the page has been open for a moment: its notices have been seen
        UpdateMeetingLive();
    }

    /// <summary>
    /// The user opened the program a notice came from — by hand, not through the island. After its window
    /// has been in front for a moment (an Alt+Tab on the way somewhere else must not wipe anything), that
    /// program's notices are done: they leave the list and the unread count, exactly as if the notice in the
    /// island had been clicked. The toast that is showing one of them folds away at the same time.
    /// </summary>
    private void WatchNoticeSources()
    {
        if (_alerts.Unread == 0) { _frontWindow = IntPtr.Zero; return; }
        IntPtr fg = Native.GetForegroundWindow();
        if (fg == IntPtr.Zero || fg == _hwnd || OwnsWindow(fg)) { _frontWindow = IntPtr.Zero; return; }
        if (fg != _frontWindow) { _frontWindow = fg; _frontSince = DateTime.Now; return; }
        if (DateTime.Now - _frontSince < TimeSpan.FromMilliseconds(1200)) return;

        Native.GetWindowThreadProcessId(fg, out uint pid);
        if (pid == 0) return;
        string? process = null;
        try { using var p = Process.GetProcessById((int)pid); process = p.ProcessName; } catch { /* gone already */ }
        string? exe = Native.ProcessPath(pid);

        // the island itself opened this program a moment ago: the user is reading the ONE notice they
        // clicked, not the whole pile. A 6-second grace keeps the rest; if the window stays in front
        // after that, they really are reading in the app, and the rest may go.
        if (_broughtUp is { } up && DateTime.Now - up.At < TimeSpan.FromSeconds(6)
            && (up.Process != null && up.Process == process || up.ExePath != null && up.ExePath == exe))
            return;

        var hit = _alerts.RemoveFromProgram(process, exe);
        if (hit.Count == 0) return;
        // the toast was saying one of them: it has been read in the program itself
        if (_mode == Mode.Toast && _toastNotice is { } shown && hit.Contains(shown))
        {
            _toastTimer.Stop();
            _toastNotice = null;
            SetMode(Mode.Compact);
        }
        if (_mode == Mode.Expanded && TabNotify.IsChecked == true) RenderAlerts();
        Log.Write($"alert read: {hit[0].Sender.Name} ({hit.Count}) — its window came to the front");
    }

    private void PumpAlerts()
    {
        if (_alertQueue.Count == 0) return;
        if (_mode is Mode.Claude or Mode.Drop or Mode.Command or Mode.Expanded) return;   // the user is in there: fold nothing
        if (_mode == Mode.Toast && DateTime.Now - _alertShownAt < TimeSpan.FromMilliseconds(2400)) return;   // the one on screen had its moment
        ShowAlertToast(_alertQueue.Dequeue());
    }

    private void ShowAlertToast(Notice n)
    {
        var source = n.Sender.Source;
        // its icon, or the mark of its kind on the kind's colour
        string glyph = n.Sender.Logo == null ? Views.NoticeList.GlyphOf(source) : "";
        Brush badge = n.Sender.Logo is { } logo ? new ImageBrush(logo) { Stretch = Stretch.UniformToFill } : Tint(source);
        string title, text;
        if (!n.HasBody) { title = V.T("有新消息", "New message"); text = (n.Repeat > 1 ? "×" + n.Repeat + " · " : "") + V.T("点击前往查看", "click to open the app"); }
        else if (n.Title.Length == 0 || Same(n.Title, n.Sender.Name)) { title = n.Sender.Name; text = n.Body; }
        else { title = n.Title; text = n.Body; }

        _alertShownAt = DateTime.Now;
        // 设置里的停留时长：5/10/30/60/300 秒；0 = 始终（keep，直到用户处理）
        int seconds = Math.Clamp(_settings.NoticeToastSeconds, 0, 300);
        bool hold = seconds == 0;
        int ms = hold ? 300000 : seconds * 1000;
        // a click on the preview does what a click on the card does: the program comes up and the notice leaves
        ShowToast(glyph, title, text.Length == 0 ? null : text, () => { BringUp(n); _alerts.Remove(n); }, badge, ms: ms, keep: hold);
        _toastNotice = n;
#if DEBUG
        MemProbe("after ShowToast");
#endif

        // who sent it (the tag says which kind, when the name alone doesn't)
        ToastAppRow.Visibility = Visibility.Visible;
        ToastApp.Text = n.Sender.Name;
        string kind = SourceName(source);
        bool tagged = kind.Length > 0 && !Same(kind, n.Sender.Name);
        ToastTag.Visibility = tagged ? Visibility.Visible : Visibility.Collapsed;
        if (tagged) { ToastTagText.Text = kind; ToastTag.Background = Tint(source); }
        // the thin line under the notice empties while it is up
        ToastLife.Visibility = Visibility.Visible;
        ToastLifeFill.Background = Tint(source);
        ToastLifeScale.BeginAnimation(ScaleTransform.ScaleXProperty, null);
        ToastLifeScale.ScaleX = 1;
        ToastLifeScale.BeginAnimation(ScaleTransform.ScaleXProperty,
            new DoubleAnimation(1, 0, TimeSpan.FromMilliseconds(Motion.Reduced ? 1 : ms)) { FillBehavior = FillBehavior.HoldEnd });
    }

    /// <summary>Another kind of notice goes into the toast island: nothing of an alert stays on it.</summary>
    private void ToastExtrasReset()
    {
        _toastNotice = null;
        ToastAppRow.Visibility = Visibility.Collapsed;
        ToastTag.Visibility = Visibility.Collapsed;
        ToastLifeScale.BeginAnimation(ScaleTransform.ScaleXProperty, null);
        ToastLife.Visibility = Visibility.Collapsed;
    }

    private void RefreshAlertStatus()
    {
        string? problem = null;
        if (!_settings.MirrorNotifications) problem = V.T("通知读取在设置里是关闭的。", "Reading notifications is off in the settings.");
        else if (ToastReader.CenterDisabled()) problem = V.T("Windows 的通知中心被关闭了（常是“优化”软件设置的），所以读不到系统通知。", "The Windows notification centre is switched off (often by \"tweak\" tools), so no system toasts can be read.");
        else if (!_toasts.Available) problem = V.T("还没有通知访问权限。点这里打开 Windows 设置，允许访问通知。", "No access to notifications yet. Click here to open the Windows settings and allow it.");
        NotifyStatus.Visibility = problem == null ? Visibility.Collapsed : Visibility.Visible;
        if (problem != null) NotifyStatusText.Text = problem;
    }

    // ---------------------------------------------------------------- what a click does

    /// <summary>
    /// What a click on a notice does, as it does for Windows' own toasts: the program it came from comes up, and the
    /// notice counts as read. The island never takes the focus, so the window is brought up in the ways Windows
    /// allows; a program that cannot be opened says so instead of vanishing.
    /// </summary>
    private void BringUp(Notice n)
    {
        _alerts.MarkRead(n);          // 只读这一条：整摞清掉不是用户要的
        _tabHoverBlockUntil = DateTime.Now.AddSeconds(1.5);
        _broughtUp = (n.Sender.Process, n.Sender.ExePath, DateTime.Now);
        string? how = null;
        try
        {
            IntPtr window = n.Window;
            if (window == IntPtr.Zero || !Native.IsWindow(window)) window = MainWindowOf(n.Sender.Process);
            if (window != IntPtr.Zero && WindowsFocus.Activate(window))
            {
                how = "window";
                // a program that was busy a moment ago can take the foreground straight back: once more, shortly after
                IntPtr target = window;
                _ = Dispatcher.InvokeAsync(async () =>
                {
                    await Task.Delay(450);
                    if (Native.GetForegroundWindow() != target && WindowsFocus.Activate(target)) Log.Write("alert: in front, second try");
                }, DispatcherPriority.Background);
            }

            // 2. a chat client that lives in its tray: its own link opens it (and shows the main window)
            if (how == null && LinkOf(n.Sender.Source) is { } link && TryStart(link))
            {
                how = "link";
                // it shows its window by itself; a moment later the window is pulled to the front, because a program
                // started from the background is not always allowed to take the foreground on its own
                string? process = n.Sender.Process;
                _ = Dispatcher.InvokeAsync(async () =>
                {
                    for (int attempt = 0; attempt < 6; attempt++)
                    {
                        await Task.Delay(650);
                        IntPtr window = MainWindowOf(process);
                        if (window == IntPtr.Zero) continue;
                        if (WindowsFocus.Activate(window)) { Log.Write($"alert: {n.Sender.Name} in front (attempt {attempt + 1})"); return; }
                    }
                    Log.Write($"alert: {n.Sender.Name} shown but not in front");
                }, DispatcherPriority.Background);
            }

            // 3. a packaged program: Windows' own way, the one a toast's click uses
            if (how == null && WindowsFocus.ActivateApp(n.Sender.Aumid)) how = "package";

            // 4. the program itself. Even when it IS running, starting it again is safe for every
            // single-instance app (WeChat, WeCom, Telegram): the second start just brings the window up —
            // and that beats a dead end when the tray window could not be found by name.
            if (how == null && n.Sender.ExePath is { Length: > 0 } exe && File.Exists(exe) && TryStart(exe)) how = "exe";

            if (how == null) ShowToast("\uE7BA", V.T("没能打开", "Could not open"), n.Sender.Name, ms: 3200);
            else if (_mode is Mode.Compact or Mode.Toast) ShowToast("\uE720", V.T("已打开", "Opened"), n.Sender.Name, ms: 1500);
        }
        catch (Exception ex) { Log.Write("alerts: open: " + ex.GetType().Name + ": " + ex.Message); }
        Log.Write($"alert open: {n.Sender.Name} -> {how ?? "nothing"}");
    }

    /// <summary>The program's own main window, or a visible top-level window of it.</summary>
    private static IntPtr MainWindowOf(string? process)
    {
        if (string.IsNullOrEmpty(process)) return IntPtr.Zero;
        try
        {
            foreach (var p in Process.GetProcessesByName(process))
            {
                using (p)
                {
                    if (p.MainWindowHandle != IntPtr.Zero) return p.MainWindowHandle;
                    IntPtr found = IntPtr.Zero;
                    EnumWindows((h, _) =>
                    {
                        Native.GetWindowThreadProcessId(h, out uint pid);
                        if ((int)pid == p.Id && VisibleOf(h) && Native.GetWindowText(h, new System.Text.StringBuilder(8), 8) > 0)
                        {
                            found = h;
                            return false;
                        }
                        return true;
                    }, IntPtr.Zero);
                    if (found != IntPtr.Zero) return found;
                }
            }
        }
        catch (Exception ex) { Log.Write("alerts: windows: " + ex.GetType().Name); }
        return IntPtr.Zero;
    }

    private static string? LinkOf(NoticeSource source) => source switch
    {
        NoticeSource.WeChat => "weixin://",
        NoticeSource.WeCom => "wxwork://",
        _ => null,
    };

    private static bool IsRunning(string? process)
    {
        if (string.IsNullOrEmpty(process)) return false;
        try
        {
            var all = Process.GetProcessesByName(process);
            foreach (var p in all) p.Dispose();
            return all.Length > 0;
        }
        catch { return false; }
    }

    private static bool TryStart(string target)
    {
        try { Process.Start(new ProcessStartInfo(target) { UseShellExecute = true }); return true; }
        catch (Exception ex) { Log.Write("alerts: start " + target + ": " + ex.GetType().Name + ": " + ex.Message); return false; }
    }



    // ---------------------------------------------------------------- the page's buttons

    private void NotifyFilter_Checked(object sender, RoutedEventArgs e)
    {
        if (NotifyList == null) return;   // while the XAML loads
        _alertFilter = ReferenceEquals(sender, NotifyFilterWeChat) ? NoticeSource.WeChat
            : ReferenceEquals(sender, NotifyFilterWeCom) ? NoticeSource.WeCom
            : ReferenceEquals(sender, NotifyFilterSystem) ? NoticeSource.System
            : ReferenceEquals(sender, NotifyFilterOther) ? NoticeSource.Other : null;
        if (_mode == Mode.Expanded && TabNotify.IsChecked == true) RenderAlerts();
    }


    private void NotifyClear_Click(object sender, RoutedEventArgs e)
    {
        var removed = _alerts.Clear(_alertFilter);
        if (_mode == Mode.Expanded && TabNotify.IsChecked == true) RenderAlerts();
        if (removed.Count == 0) return;
        // five seconds to take it back: the notices return to their places by time, unread as before
        ShowToast("", V.F("已清除 {0} 条通知", "Cleared {0} notifications", removed.Count),
            V.T("点这里撤销", "Click to undo"), () =>
            {
                _alerts.Restore(removed);
                if (_mode == Mode.Expanded && TabNotify.IsChecked == true) RenderAlerts();
            }, ms: 5000);
    }

    /// <summary>The unread badge in the pill: open the Alerts page.</summary>
    private void UnreadBadge_Click(object sender, MouseButtonEventArgs e)
    {
        e.Handled = true;
        // the badge counts everything: a filter left on another kind would open an empty page while the
        // badge still says there is something to read
        if (NotifyFilterAll.IsChecked != true)
        {
            NotifyFilterAll.IsChecked = true;
            _alertFilter = null;
        }
        OpenTab(TabNotify);
    }

    private void NotifyStatus_Click(object sender, MouseButtonEventArgs e) =>
        Process.Start(new ProcessStartInfo("ms-settings:privacy-notifications") { UseShellExecute = true });

    [DllImport("user32.dll", EntryPoint = "IsWindowVisible")] private static extern bool VisibleOf(IntPtr h);
}
