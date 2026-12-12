using System.Diagnostics;
using System.IO;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Input;
using System.Windows.Media;
using System.Windows.Media.Imaging;
using DynamicIsland.Services;

namespace DynamicIsland;

/// <summary>Clipboard history and notes, plus the home page's quick entries.</summary>
public partial class MainWindow
{
    // ================================================================ clipboard history

    private sealed record ClipItem(string? Text, BitmapSource? Image, string[]? Files, DateTime At, string ImageFile = "");

    /// <summary>
    /// A picture as the island stores it: 32 bits, straight alpha, 96 dpi — whatever odd DIB a program put on the
    /// clipboard comes out as pixels every app shows and pastes at their true size.
    /// </summary>
    private static BitmapSource? NormalizeImage(BitmapSource? src)
    {
        if (src == null) return null;
        try
        {
            var conv = new System.Windows.Media.Imaging.FormatConvertedBitmap(src, System.Windows.Media.PixelFormats.Bgra32, null, 0);
            int w = conv.PixelWidth, h = conv.PixelHeight, stride = w * 4;
            var pixels = new byte[stride * h];
            conv.CopyPixels(pixels, stride, 0);
            var norm = System.Windows.Media.Imaging.BitmapSource.Create(w, h, 96, 96, System.Windows.Media.PixelFormats.Bgra32, null, pixels, stride);
            norm.Freeze();
            return ClipboardStore.EnsureVisible(norm);   // alpha 全 0 的剪贴板位图会存成全透明 PNG
        }
        catch (Exception ex) { Log.Write("clips: normalize: " + ex.GetType().Name + ": " + ex.Message); return src; }
    }

    /// <summary>The display copy of a picture: never wider than the history needs.</summary>
    private static BitmapSource Downscale(BitmapSource src, int maxWidth)
    {
        if (src.PixelWidth <= maxWidth) return src;
        double k = (double)maxWidth / src.PixelWidth;
        // A TransformedBitmap keeps the picture it was made from alive: a 480-wide thumbnail of a 2560-wide
        // screenshot held the whole 14 MB original in memory, and the history keeps 50 of them. Bake the
        // scaled pixels into a bitmap of their own so the original can be collected.
        var scaled = new System.Windows.Media.Imaging.TransformedBitmap(src, new System.Windows.Media.ScaleTransform(k, k));
        int w = Math.Max(1, scaled.PixelWidth), h = Math.Max(1, scaled.PixelHeight), stride = w * 4;
        var px = new byte[stride * h];
        scaled.CopyPixels(px, stride, 0);
        var baked = BitmapSource.Create(w, h, 96, 96, PixelFormats.Bgra32, null, px, stride);
        baked.Freeze();
        return baked;
    }

    // what this program itself last put on the clipboard: the update it triggers is not a new copy
    private string? _ownClipText;
    private string[]? _ownClipFiles;
    private int _ownClipWidth, _ownClipHeight;
    private DateTime _ownClipAt = DateTime.MinValue;

    private readonly List<ClipItem> _clips = [];
    private IntPtr _lastExternalWindow;

    /// <summary>The history from the previous run: Windows' own list cannot be read, so the island keeps its own.</summary>
    private void LoadClipHistory()
    {
        if (!_settings.ClipHistory) return;
        try
        {
            foreach (var entry in ClipboardStore.Load())
            {
                if (ToItem(entry) is { } item) _clips.Add(item);
                if (_clips.Count >= ClipboardStore.MaxItems) break;
            }
            if (_clips.Count > 0) Log.Write("clips: restored " + _clips.Count);
        }
        catch (Exception ex) { Log.Write("clips: restore: " + ex.GetType().Name + ": " + ex.Message); }
    }

    private static ClipItem? ToItem(ClipEntry e) => e.Kind switch
    {
        "image" => ClipboardStore.LoadImage(e.Image) is { } picture
            ? new ClipItem(null, Downscale(picture, 480), null, e.At, e.Image) : null,
        "files" => e.Files.Length > 0 ? new ClipItem(null, null, e.Files, e.At) : null,
        _ => string.IsNullOrWhiteSpace(e.Text) ? null : new ClipItem(e.Text, null, null, e.At),
    };

    private static ClipEntry ToEntry(ClipItem c) => new()
    {
        Kind = c.Image != null ? "image" : c.Files != null ? "files" : "text",
        Text = c.Text ?? "",
        Files = c.Files ?? [],
        Image = c.Image != null ? (c.ImageFile.Length > 0 ? c.ImageFile : ClipboardStore.SaveImage(c.Image)) : "",
        At = c.At,
    };

    /// <summary>The list changed: write it a moment later (copying quickly must not rewrite the file each time).</summary>
    private void SaveClipHistory()
    {
        if (!_settings.ClipHistory) return;
        try { ClipboardStore.SaveSoon(_clips.Take(ClipboardStore.MaxItems).Select(ToEntry).ToList()); }
        catch (Exception ex) { Log.Write("clips: save: " + ex.GetType().Name + ": " + ex.Message); }
    }

    private bool OwnsWindow(IntPtr h)
    {
        Native.GetWindowThreadProcessId(h, out uint pid);
        return pid == (uint)Environment.ProcessId;
    }

    /// <summary>
    /// Password managers (KeePass, Bitwarden, 1Password, Windows itself…) mark copied secrets as
    /// "not for clipboard history / monitors". Such copies never enter the island's history.
    /// </summary>
    private static bool IsPrivateClip()
    {
        try
        {
            if (Clipboard.ContainsData("ExcludeClipboardContentFromMonitorProcessing")) return true;
            if (Clipboard.ContainsData("Clipboard Viewer Ignore")) return true;
            foreach (var f in new[] { "CanIncludeInClipboardHistory", "CanUploadToCloudClipboard" })
            {
                if (!Clipboard.ContainsData(f)) continue;
                if (Clipboard.GetData(f) is System.IO.MemoryStream ms && ms.Length >= 4)
                {
                    var b = ms.ToArray();
                    if (BitConverter.ToInt32(b, 0) == 0) return true;
    }
}
        }
        catch { /* clipboard busy: the copy is read (or skipped) as usual */ }
        return false;
    }

    private async Task OnClipboardChanged()
    {
        UiStep("clipboard");
        if (IsPrivateClip()) return;
        // clicking a clip puts its content back on the clipboard: that update is this program's own doing,
        // not somebody copying something — without this, every click would add the same entry again
        if ((DateTime.Now - _ownClipAt).TotalSeconds < 10)
        {
            bool mine = false;
            try
            {
                if (_ownClipText != null) mine = Clipboard.ContainsText() && Clipboard.GetText() == _ownClipText;
                else if (_ownClipFiles != null) mine = Clipboard.ContainsFileDropList() &&
                    Clipboard.GetFileDropList().Cast<string>().SequenceEqual(_ownClipFiles);
                else if (_ownClipWidth > 0 && Clipboard.ContainsImage())
                {
                    var got = Clipboard.GetImage();
                    mine = got != null && got.PixelWidth == _ownClipWidth && got.PixelHeight == _ownClipHeight;
                }
            }
            catch { /* clipboard busy: decide next time */ }
            if (mine) return;
            _ownClipText = null; _ownClipFiles = null; _ownClipWidth = _ownClipHeight = 0;   // something else was copied
        }
        _copiedAt = DateTime.Now;   // the smart island opens on the clipboard right after you copy
        ClipItem? item = null;
        for (int attempt = 0; attempt < 3 && item == null; attempt++)
        {
            try
            {
                // WeChat and friends copy a picture as a picture plus a short text like "[图片]":
                // the picture is the copy, the text is a placeholder — it must not cover the image
                string text = Clipboard.ContainsText() ? Clipboard.GetText() : "";
                bool textIsPlaceholder = Clipboard.ContainsImage() && text.Trim().Length <= 30;
                if (Clipboard.ContainsImage() && (textIsPlaceholder || text.Length == 0))
                {
                    var full = NormalizeImage(Clipboard.GetImage());
                    if (full != null)
                    {
                        // the full picture goes to the store (clicking the clip puts it back whole);
                        // the list shows a preview so a wide screenshot does not eat the page
                        string file = _settings.ClipHistory ? ClipboardStore.SaveImage(full) : "";
                        item = new ClipItem(null, Downscale(full, 480), null, DateTime.Now, Path.GetFileName(file));
                    }
                }
                if (item == null && !string.IsNullOrWhiteSpace(text) && text.Length < 200_000)
                {
                    item = new ClipItem(text, null, null, DateTime.Now);
                }
                if (item == null && Clipboard.ContainsImage())
                {
                    var full = NormalizeImage(Clipboard.GetImage());
                    if (full != null)
                    {
                        string file = _settings.ClipHistory ? ClipboardStore.SaveImage(full) : "";
                        item = new ClipItem(null, Downscale(full, 480), null, DateTime.Now, Path.GetFileName(file));
                    }
                }
                if (item == null && Clipboard.ContainsFileDropList())
                {
                    var files = Clipboard.GetFileDropList().Cast<string>().ToArray();
                    if (files.Length > 0) item = new ClipItem(null, null, files, DateTime.Now);
                }
                break;
            }
            catch { await Task.Delay(60); } // clipboard busy
        }
        if (item == null) return;

        // copying again moves the entry up: by text, or for a picture by its stored file (same pixels, same file)
        if (item.Text != null) _clips.RemoveAll(c => c.Text == item.Text);
        else if (item.Image != null && item.ImageFile.Length > 0) _clips.RemoveAll(c => c.ImageFile == item.ImageFile);
        else if (item.Image != null) _clips.RemoveAll(c => c.Image != null && c.ImageFile.Length == 0 &&
            c.Image.PixelWidth == item.Image.PixelWidth && c.Image.PixelHeight == item.Image.PixelHeight);
        _clips.Insert(0, item);
        if (_clips.Count > ClipboardStore.MaxItems) _clips.RemoveRange(ClipboardStore.MaxItems, _clips.Count - ClipboardStore.MaxItems);
        SaveClipHistory();
        if (_mode == Mode.Expanded && TabClip.IsChecked == true) { ClipTitle.Text = V.T("最近复制的内容", "Recent clips"); RenderClipboard(); }
    }

    private void RenderClipboard()
    {
        ClipList.Children.Clear();
        if (_clips.Count == 0)
        {
            ClipList.Children.Add(new TextBlock { Text = L.T("Скопируйте что-нибудь (Ctrl+C) — оно появится здесь"), Style = (Style)FindResource("Muted"), Margin = new Thickness(4, 6, 0, 6) });
            Remeasure();
            return;
        }
        foreach (var c in _clips)
        {
            var row = new Grid();
            row.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
            row.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });

            FrameworkElement content = c.Image != null
                ? new Image { Source = c.Image, MaxHeight = 70, HorizontalAlignment = HorizontalAlignment.Left, Stretch = Stretch.Uniform }
                : new TextBlock
                {
                    Text = c.Text ?? string.Join(", ", c.Files!.Select(Path.GetFileName)),
                    TextWrapping = TextWrapping.Wrap, MaxHeight = 38, TextTrimming = TextTrimming.CharacterEllipsis, FontSize = 12.5,
                };
            row.Children.Add(content);
            var time = new TextBlock
            {
                Text = (c.Files != null ? L.T("файлы · ") : "") + c.At.ToString("HH:mm"),
                Style = (Style)FindResource("Muted"), FontSize = 10.5, Margin = new Thickness(10, 0, 0, 0), VerticalAlignment = VerticalAlignment.Top,
            };
            Grid.SetColumn(time, 1);
            row.Children.Add(time);

            var tile = new Border { Style = (Style)FindResource("Tile"), Padding = new Thickness(12, 9, 12, 9), Margin = new Thickness(0, 0, 0, 6), Cursor = Cursors.Hand, Child = row };
            tile.MouseEnter += (_, _) => tile.SetResourceReference(Border.BackgroundProperty, "TileBgHover");
            tile.MouseLeave += (_, _) => tile.SetResourceReference(Border.BackgroundProperty, "TileBg");
            var item = c;
            tile.MouseLeftButtonUp += async (_, _) => await PasteClipAsync(item);
            ClipList.Children.Add(tile);
        }
        Remeasure();
    }

    private async Task PasteClipAsync(ClipItem c)
    {
        try
        {
            if (c.Text != null)
            {
                Clipboard.SetText(c.Text);
                _ownClipText = c.Text; _ownClipFiles = null; _ownClipWidth = _ownClipHeight = 0;
            }
            else if (c.Image != null)
            {
                // the whole picture, not the preview the list shows
                var whole = c.ImageFile.Length > 0 ? ClipboardStore.LoadImage(c.ImageFile) ?? c.Image : c.Image;
                Clipboard.SetImage(whole);
                _ownClipText = null; _ownClipFiles = null; _ownClipWidth = whole.PixelWidth; _ownClipHeight = whole.PixelHeight;
            }
            else if (c.Files != null)
            {
                var list = new System.Collections.Specialized.StringCollection();
                list.AddRange(c.Files);
                Clipboard.SetFileDropList(list);
                _ownClipText = null; _ownClipFiles = c.Files; _ownClipWidth = _ownClipHeight = 0;
            }
        }
        catch { ShowToast("", L.T("Буфер обмена занят"), null); return; }
        _ownClipAt = DateTime.Now;

        // the click did its work: say so, whatever happens next (paste into the last window or not)
        ShowToast("", V.T("已复制", "Copied"), null, ms: 2200);
        SetMode(Mode.Compact);
        var target = _lastExternalWindow;
        if (target != IntPtr.Zero && Native.IsWindow(target))
        {
            Native.SetForegroundWindow(target);
            await Task.Delay(160);
            // Ctrl+V into the window the user was typing in
            Native.keybd_event(0x11, 0, 0, UIntPtr.Zero);
            Native.keybd_event(0x56, 0, 0, UIntPtr.Zero);
            Native.keybd_event(0x56, 0, 2, UIntPtr.Zero);
            Native.keybd_event(0x11, 0, 2, UIntPtr.Zero);
        }
        else ShowToast("", V.T("已复制", "Copied"), V.T("没有要粘贴的窗口，按 Ctrl+V 粘贴", "No window to paste into — press Ctrl+V"), ms: 3200);
    }

    // ================================================================ notes

    /// <summary>How many note files the page shows before "more" is asked for.</summary>
    private const int NotePage = 3;
    private int _noteShown = NotePage;

    /// <summary>One note file of the notes folder, as the list needs it: its name, its first lines, and the file.</summary>
    private sealed class NoteFileInfo(string path)
    {
        public string Path { get; } = path;
        public string Title { get; } = System.IO.Path.GetFileNameWithoutExtension(path);
        public DateTime When { get; } = System.IO.File.GetLastWriteTime(path);
        /// <summary>The day in the file's name (2026-10-16.md); a file named otherwise falls back to its write time.</summary>
        public DateTime Day { get; } = DateTime.TryParseExact(
            System.IO.Path.GetFileNameWithoutExtension(path), "yyyy-MM-dd",
            System.Globalization.CultureInfo.InvariantCulture, System.Globalization.DateTimeStyles.None, out var day)
            ? day : System.IO.File.GetLastWriteTime(path);
        public string[] Lines { get; } = System.IO.File.ReadAllLines(path);
        /// <summary>The first two lines with something in them: what the note is about.</summary>
        public string Preview
        {
            get
            {
                var lines = Lines.Where(l => l.Trim().Length > 0).Take(2)
                    .Select(l => l.TrimStart().StartsWith("- ") || l.TrimStart().StartsWith("* ") ? l.TrimStart()[2..] : l)
                    .ToArray();
                return lines.Length == 0 ? "" : string.Join("\n", lines).Trim();
            }
        }
        public bool Matches(string query) =>
            Title.Contains(query, StringComparison.CurrentCultureIgnoreCase) ||
            Lines.Any(l => l.Contains(query, StringComparison.CurrentCultureIgnoreCase));
    }

    private List<NoteFileInfo> NoteFiles()
    {
        try
        {
            string dir = VerjotFiles.NotesFolder;
            if (!Directory.Exists(dir)) return [];
            return Directory.EnumerateFiles(dir, "*.md")
                .Select(p => new NoteFileInfo(p))
                .OrderByDescending(f => f.Day)      // by the day the file is named after, not by when it was touched
                .ThenByDescending(f => f.When)
                .ToList();
        }
        catch (Exception ex)
        {
            Log.Write("notes: list: " + ex.GetType().Name + ": " + ex.Message);
            return [];
        }
    }

    private void NoteSearch_TextChanged(object sender, System.Windows.Controls.TextChangedEventArgs e)
    {
        _noteShown = NotePage;   // a new search starts from the top
        NoteSearchHint.Visibility = string.IsNullOrEmpty(NoteSearchBox.Text) ? Visibility.Visible : Visibility.Collapsed;
        if (_mode == Mode.Expanded && TabNotes.IsChecked == true) RenderNotes();
    }

    private void NoteMore_Click(object sender, RoutedEventArgs e)
    {
        _noteShown += NotePage;
        RenderNotes();
    }

    /// <summary>
    /// The notes tab: a search over the note files — by the file's name or by anything written in it — and the
    /// newest three, then three more for each "more". A row opens that file in the note window.
    /// </summary>
    private void RenderNotes()
    {
        NotesList.Children.Clear();
        string query = (NoteSearchBox.Text ?? "").Trim();
        var all = NoteFiles();
        var hits = query.Length == 0 ? all : all.Where(f => f.Matches(query)).ToList();
        foreach (var file in hits.Take(_noteShown))
        {
            var body = new StackPanel();
            body.Children.Add(new TextBlock
            {
                Text = file.Title, FontSize = 13.5, FontWeight = FontWeights.SemiBold,
                TextTrimming = TextTrimming.CharacterEllipsis,
            });
            var preview = file.Preview;
            body.Children.Add(new TextBlock
            {
                Text = preview.Length > 0 ? preview : V.T("（空文件）", "(empty file)"),
                Style = (Style)FindResource("Muted"), FontSize = 11.5, Margin = new Thickness(0, 3, 0, 0),
                TextWrapping = TextWrapping.Wrap, MaxHeight = 40, TextTrimming = TextTrimming.CharacterEllipsis,
            });
            var tile = new Border
            {
                Style = (Style)FindResource("Tile"), Padding = new Thickness(12, 9, 12, 9),
                Margin = new Thickness(0, 0, 0, 6), Cursor = Cursors.Hand, Child = body,
            };
            string path = file.Path;
            tile.MouseLeftButtonUp += (_, _) => OpenNoteFile(path);
            NotesList.Children.Add(tile);
        }
        if (hits.Count == 0)
        {
            NotesList.Children.Add(new TextBlock
            {
                Text = query.Length == 0 ? V.T("还没有速记文件", "No note files yet") : V.T("没有匹配的速记", "Nothing matches"),
                Style = (Style)FindResource("Muted"), Margin = new Thickness(4, 4, 0, 4),
            });
        }
        NoteMoreBtn.Visibility = hits.Count > _noteShown ? Visibility.Visible : Visibility.Collapsed;
        NoteMoreBtn.Content = V.F("更多（还有 {0} 篇）", "More ({0} left)", Math.Max(0, hits.Count - _noteShown));
        Remeasure();
    }

    // ================================================================ home page (Verjot)

    /// <summary>The home page's meeting card and quick note. Called when the page shows and from the tick.</summary>
/// <summary>The original Verjot sticky note: rich text, images, pinned window over today's folder.</summary>
    VerjotNotes.QuickNoteWindow? _sticky;

    internal void OpenStickyNote()
    {
        try
        {
            EnsureSticky();
            _sticky!.Toggle();
        }
        catch (Exception ex)
        {
            Log.Write("sticky: " + ex.GetType().Name + ": " + ex.Message);
            ShowToast("", V.T("便签打开失败", "Could not open the note"), ex.Message, ms: 5000);
        }
    }

    /// <summary>A note row was clicked: the sticky note opens right at that note.</summary>
    /// <summary>A note file was picked on the page: the note window opens that very file.</summary>
    private void OpenNoteFile(string path)
    {
        try
        {
            EnsureSticky();
            _sticky!.OpenFile(path);
        }
        catch (Exception ex)
        {
            Log.Write("sticky: " + ex.GetType().Name + ": " + ex.Message);
            ShowToast("", V.T("便签打开失败", "Could not open the note"), ex.Message, ms: 5000);
        }
    }

    private void EnsureSticky()
    {
        if (_sticky != null && !_sticky.IsDisposed) return;
        // drafts and window state live in the app data (the store refuses a recovery
        // folder inside the note library — a crash there must not eat the vault)
        string appData = Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData);
        string work = Path.Combine(appData, "Verjot", "work", "quick-note");

        // The note window must open whatever the settings say: a chosen folder on a drive that is not there, a
        // cloud folder the store refuses, a path Windows cannot resolve. Each place is tried in turn, and the
        // last one is always usable — a notice is useless if the window never appears.
        var tries = new List<(string Vault, string Folder, string Work)>();
        foreach (var notes in new[] { VerjotFiles.NotesFolder, Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.MyDocuments), "Verjot", "速记") })
        {
            string vault = Path.GetDirectoryName(notes) is { Length: > 0 } parent ? parent : VerjotFiles.Root;
            string folder = Path.GetFileName(notes.TrimEnd(Path.DirectorySeparatorChar, Path.AltDirectorySeparatorChar));
            if (folder.Length > 0) tries.Add((vault, folder, work));
        }
        string local = Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData);
        tries.Add((Path.Combine(local, "Verjot-notes"), "速记", Path.Combine(local, "Verjot-work", "quick-note")));
        tries.Add((Path.Combine(Path.GetTempPath(), "Verjot-notes"), "速记", Path.Combine(Path.GetTempPath(), "Verjot-work")));

        Exception? last = null;
        foreach (var (vault, folder, state) in tries)
        {
            try
            {
                Directory.CreateDirectory(vault);
                Directory.CreateDirectory(state);
                _sticky = new VerjotNotes.QuickNoteWindow(new VerjotNotes.QuickNoteStore(vault, folder, state), state);
                if (last != null) Log.Write($"sticky: opened at {Path.Combine(vault, folder)} instead");
                return;
            }
            catch (Exception ex)
            {
                last = ex;
                Log.Write($"sticky: {Path.Combine(vault, folder)}: {ex.GetType().Name}: {ex.Message}");
            }
        }
        throw last ?? new InvalidOperationException("no place for the notes");
    }

}
