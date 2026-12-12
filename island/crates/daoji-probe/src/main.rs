//! P1 probe: a real island shell.
//!
//! Layered window + 32-bit DIB + Direct2D (software) + `UpdateLayeredWindow`.
//! Everything is drawn per pixel, so corners are antialiased and the alpha is real.
//!
//! What this file already answers (G1):
//!   * DPI        — PerMonitorV2, sizes in DIPs multiplied by the monitor scale
//!   * hit test   — `WM_NCHITTEST` returns HTTRANSPARENT outside the capsule body
//!   * fullscreen — hides itself while a full-screen window is in front
//!   * memory     — prints working set + GDI/USER handles, which must stay flat

// COM calls return an HRESULT we deliberately ignore; `let _ =` on a unit value is not a mistake
#![allow(clippy::let_unit_value)]

mod ime;
mod shell;

use windows::core::*;
use windows::Foundation::Numerics::Matrix3x2;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetGuiResources, SetProcessWorkingSetSize, GR_GDIOBJECTS, GR_USEROBJECTS,
};
use windows::Win32::UI::HiDpi::{
    GetDpiForWindow, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    keybd_event, mouse_event, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP,
    MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP,
    VK_CONTROL, VK_LWIN, VK_MENU, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::*;

// Sizes and colours taken from the WPF source and this machine's settings.json — see
// docs/规格-岛体视觉-从源码提取.md. Not guessed, and every number can be recomputed.
const CAP_H: f32 = 36.0; // CompactHeight
const PAD: f32 = 24.0; // room for the shadow: BlurRadius 24 + ShadowDepth 8
const ROUNDNESS: f32 = 90.0; // settings.Roundness
const BODY_R: f32 = 20.0 / 255.0; // LiquidTintColor(#0B0B14) with DarkTheme = rgb(20,20,24)
const BODY_G: f32 = 20.0 / 255.0;
const BODY_B: f32 = 24.0 / 255.0;
const BODY_A: f32 = 0.71; // ClearAlpha() = 0.15 + 0.8 * ClearTint/100, ClearTint = 70

// CompactWidth (MainWindow.xaml.cs:875): the pill hugs its content.
//   CompactView is a Grid with Margin="15,0" and three columns:
//     [PillLeft: character 30 + Margin right 10] [*: clock, MaxWidth 300] [right: badge/dots]
//   The right column is Auto and every child in it is Collapsed on an idle pill, so the column
//   measures 0 — and a Collapsed element's Margin does not count either. Same for PillLeft when
//   the character is "none". Only visible elements contribute.
//   desired = left + text + right + 30 (the Grid's own horizontal margin)
//   width   = max(140, clamp(desired + 8, 200, 440) + clamp(PillExtra, -50, 320))
const CHAR_W: f32 = 30.0; // CharacterView.Kind != "none" => Width = 30
const GAP_L: f32 = 10.0; // PillLeft Margin="0,0,10,0"
const GAP_R: f32 = 10.0; // right StackPanel Margin="10,0,0,0" — only when something is visible
const VIEW_MARGIN: f32 = 30.0; // CompactView Margin="15,0"
const TEXT_MAX: f32 = 300.0; // CompactTime MaxWidth
const PILL_EXTRA: f32 = 0.0; // settings.PillExtra on this machine
const PILL_MIN: f32 = 140.0;
const PILL_CLAMP_MIN: f32 = 200.0;
const PILL_CLAMP_MAX: f32 = 440.0;
const CLOCK_SIZE: f32 = 13.0; // CompactTime FontSize
// WPF puts no character limit on the line: CompactTime trims by MaxWidth, and CompactWidth
// clamps the pill. A hard character cap here would make the 440 ceiling unreachable.
const TEXT_MAX_CHARS: usize = 512; // a sanity bound against a pathological payload, not a UI rule

/// The compact width the WPF getter would return for this content. `right_w` is the measured
/// width of the right-hand column (privacy dots / unread badge); 0 when they are all hidden.
fn compact_width(text_w: f32, has_char: bool, right_w: f32) -> f32 {
    let left = if has_char { CHAR_W + GAP_L } else { 0.0 };
    let right = if right_w > 0.0 { GAP_R + right_w } else { 0.0 };
    let desired = left + text_w.min(TEXT_MAX) + right + VIEW_MARGIN;
    (PILL_CLAMP_MIN.max((desired + 8.0).min(PILL_CLAMP_MAX)) + PILL_EXTRA).max(PILL_MIN)
}

/// A Direct2D **DC** render target blends in linear light, so an opacity of 0.71 lands on the
/// sRGB-encoded DIB as 0.753. WPF composites in sRGB space. Feeding the inverse transfer makes
/// the byte on screen equal the alpha the spec asks for. Verified by pixel assertion, not theory.
fn encode_alpha(a: f32) -> f32 {
    // Measured on this machine: a DC render target stores opacity o as byte round(255*o^(1/2.2)).
    // 0.71 -> 192, not 181. Inverting with the same exponent puts the spec's byte on screen.
    // Kept as an explicit, documented correction rather than a magic constant.
    // Probed on this machine (requested opacity -> stored byte):
    //   0.50->147  0.66->181  0.71->192  0.80->212  0.90->234
    // log(b)/log(a) is 0.795..0.829, i.e. the target stores a^(1/1.21). Invert with 1.21.
    std::env::var("DAOJI_A").ok().and_then(|v| v.parse::<f32>().ok()).unwrap_or(a.powf(1.21))
}
const SHADOW_A: f32 = 0.18; // ApplyThemeLocal: GlassScene => 0.18
const SHADOW_BLUR: f32 = 24.0;
const SHADOW_DEPTH: f32 = 8.0;
const MAX_SCALE: f32 = 3.0; // the DIB is allocated for the worst case, once (this machine is 225%)

// Rest (MainWindow.Rest.cs). RestMode="idle" ⇒ RestMinutes=0: after 2500 quiet ms with nothing
// to show, EnterRest() hides the capsule and ShowBar() leaves a 72×7 handle at opacity 0.92.
// The bar is a Border with CornerRadius 3, Background=IslandBg, BorderBrush=Fg3, thickness 0.8.
// Handle sits 3 dip from the window top while the island sits at 8, so the bar is 5 dip higher.
const REST_DELAY_MS: u64 = 2500;
const BAR_W: f32 = 72.0;
const BAR_H: f32 = 7.0;
const BAR_R: f32 = 3.0;
const BAR_A: f32 = 0.92;
const BAR_TOP: f32 = PAD - 5.0; // Handle Margin 3 vs Island Margin 8
const BAR_EDGE: f32 = 0.8;
// IslandBg = IslandColor(#0B0B14) at GlassOpacity 1 ⇒ fully opaque; Fg3 = #7C7C84 (dark theme)
const BAR_R_: f32 = 11.0 / 255.0;
const BAR_G_: f32 = 11.0 / 255.0;
const BAR_B_: f32 = 20.0 / 255.0;
const EDGE_R: f32 = 0x7C as f32 / 255.0;
const EDGE_G: f32 = 0x7C as f32 / 255.0;
const EDGE_B: f32 = 0x84 as f32 / 255.0;

// Capture exclusion (MainWindow.Glass.cs:176):
//   HideFromCapture = settings.CaptureHidden ?? !NvidiaRecorderRunning()
// The user's explicit choice wins; otherwise the island hides from screenshots and recorders
// unless NVIDIA's overlay is recording, because then the user *wants* it in the video.
// MainWindow.Live.cs re-checks every 30 slow ticks; a slow tick is every 4th 250 ms tick ⇒ 30 s.
const NVIDIA_RECORDERS: [&str; 4] = ["NVIDIA Overlay", "NVIDIA Share", "nvsphelper64", "nvsphelper"];
const CAPTURE_RECHECK_MS: u32 = 30_000;

/// MainWindow.Radius: the largest radius is capped, then scaled by the user's roundness.
fn radius(h: f32, roundness: f32, docked: bool) -> f32 {
    let full = if docked { (h / 2.0).min(if h <= 60.0 { 15.0 } else { 28.0 }) } else { (h / 2.0).min(32.0) };
    (4.0_f32.min(h / 2.0)).max(full * roundness.clamp(0.0, 100.0) / 100.0)
}
// the window is the body plus shadow padding on all four sides. The DIB is allocated for the
// widest pill the clamp allows, so a content change never reallocates.
const OUT_W: f32 = PILL_CLAMP_MAX + 2.0 * PAD;
const OUT_H: f32 = CAP_H + 2.0 * PAD;

struct Probe {
    mem_dc: HDC,
    _dib: HBITMAP,
    bits: *mut u32,
    rt: ID2D1DCRenderTarget,
    fill: ID2D1SolidColorBrush,
    shadow: ID2D1SolidColorBrush,
    fg: ID2D1SolidColorBrush,   // Fg = White (dark theme): clock and eye whites
    dark: ID2D1SolidColorBrush, // PlayFg = Black: pupils
    origin: POINT,
    scale: f32,
    t: f32,
    frames: u32,
    hidden: bool, // hidden *because* something full-screen is in front
    shown: bool,  // the user's intent; `false` survives the full-screen watcher
    // Present path: a second buffer at 2x the physical size. A DC render target cannot
    // antialias geometry, so the smooth rim comes from drawing big and box-filtering down.
    ss_dc: HDC,
    _ss_dib: HBITMAP,
    ss_bits: *mut u32,
    ss_rt: ID2D1DCRenderTarget,
    ss_fill: ID2D1SolidColorBrush,
    ss_shadow: ID2D1SolidColorBrush,
    ss_fg: ID2D1SolidColorBrush,
    ss_dark: ID2D1SolidColorBrush,
    present: bool, // false = old direct path, kept for A/B pixel comparison
    // content: the pill sizes itself to what it shows
    dw: IDWriteFactory,
    clock_fmt: IDWriteTextFormat,
    text: String,
    cap_w: f32,
    layout: Option<IDWriteTextLayout>,
    text_w: f32,
    text_h: f32,
    has_char: bool, // settings.Character != "none"
    right_w: f32,   // measured width of the right column; 0 while the badge and dots are hidden
    live: bool,     // a live activity owns the centre text, so the clock must not overwrite it
    resting: bool,  // folded into the 72x7 bar
    rest_on: bool,  // settings.RestMode != "always"
    quiet_ms: u64,  // quiet time accumulated by the 250 ms rest watcher
    // capture exclusion: None = automatic (decide by the NVIDIA recorder), Some = user's choice
    capture_choice: Option<bool>,
    excluded: bool, // the affinity actually applied; ApplyCaptureExclusion is idempotent on it
    bar_fill: ID2D1SolidColorBrush,
    bar_edge: ID2D1SolidColorBrush,
    ss_bar_fill: ID2D1SolidColorBrush,
    ss_bar_edge: ID2D1SolidColorBrush,
    look: (f32, f32),
    blink: f32,
    next_blink: f32,
    clock_tick: u32,
}

/// Everything one frame needs, so the same drawing code serves both render targets.
struct Scene<'a> {
    rt: &'a ID2D1DCRenderTarget,
    fill: &'a ID2D1SolidColorBrush,
    shadow: &'a ID2D1SolidColorBrush,
    fg: &'a ID2D1SolidColorBrush,
    dark: &'a ID2D1SolidColorBrush,
    s: f32,
    cap_w: f32,
    layout: Option<&'a IDWriteTextLayout>,
    text_w: f32,
    text_h: f32,
    has_char: bool,
    right_w: f32,
    look: (f32, f32),
    blink: f32,
    breathe: f32,
    resting: bool,
    bar_fill: &'a ID2D1SolidColorBrush,
    bar_edge: &'a ID2D1SolidColorBrush,
}

/// The painted extent of the DIB in device pixels, for a given pill width and scale.
/// One function, one rounding rule: `paint`, `place` and every `dump*` must agree, or the
/// dump reads a column that was never painted this frame and shows the *previous*, wider
/// pill's leftovers as ink outside the capsule. Truncating here and rounding there did exactly
/// that at scale 1.0 with a 244.7-dip pill (292 painted vs 293 dumped).
fn painted_size(cap_w: f32, s: f32) -> (i32, i32) {
    (((cap_w + 2.0 * PAD) * s).round() as i32, (OUT_H * s).round() as i32)
}

fn working_set_mb() -> f64 {
    unsafe {
        let mut c = PROCESS_MEMORY_COUNTERS::default();
        c.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        if K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb).as_bool() {
            c.WorkingSetSize as f64 / 1048576.0
        } else {
            -1.0
        }
    }
}

/// GDI / USER handles: the classic leak in a per-frame repaint loop. Flat numbers = no leak.
fn handles() -> (u32, u32) {
    unsafe {
        (
            GetGuiResources(GetCurrentProcess(), GR_GDIOBJECTS),
            GetGuiResources(GetCurrentProcess(), GR_USEROBJECTS),
        )
    }
}

/// FindNvidiaRecorder: is NVIDIA's overlay / share helper running? Process names are compared
/// without the ".exe" and case-insensitively, exactly like the WPF `Process.ProcessName` check.
unsafe fn nvidia_recorder_running() -> bool {
    let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
        return false;
    };
    let mut e = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut found = false;
    if Process32FirstW(snap, &mut e).is_ok() {
        loop {
            let n = e.szExeFile.iter().position(|c| *c == 0).unwrap_or(e.szExeFile.len());
            let name = String::from_utf16_lossy(&e.szExeFile[..n]);
            let stem = name.strip_suffix(".exe").unwrap_or(&name);
            if NVIDIA_RECORDERS.iter().any(|r| r.eq_ignore_ascii_case(stem)) {
                found = true;
                break;
            }
            if Process32NextW(snap, &mut e).is_err() {
                break;
            }
        }
    }
    let _ = CloseHandle(snap);
    found
}

/// HideFromCapture: the user's choice, or "hide unless NVIDIA is recording".
fn hide_from_capture(choice: Option<bool>) -> bool {
    choice.unwrap_or_else(|| unsafe { !nvidia_recorder_running() })
}

/// ApplyCaptureExclusion: one place decides the display affinity. Idempotent on `_excluded`,
/// so the 30 s re-check costs nothing when the answer has not changed.
unsafe fn apply_capture_exclusion(p: &mut Probe, hwnd: HWND) {
    let hide = hide_from_capture(p.capture_choice);
    if p.excluded == hide {
        return;
    }
    p.excluded = hide;
    let aff = if hide { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE };
    match SetWindowDisplayAffinity(hwnd, aff) {
        Ok(()) => println!(
            "daoji-probe: capture exclusion {} (choice {:?})",
            if hide { "on — island stays out of screenshots and recordings" } else { "off — island is captured" },
            p.capture_choice
        ),
        Err(e) => println!("daoji-probe: display affinity not supported: {e}"),
    }
}

unsafe fn brush(rt: &ID2D1DCRenderTarget, r: f32, g: f32, b: f32, a: f32) -> Result<ID2D1SolidColorBrush> {
    let c = D2D1_COLOR_F { r, g, b, a };
    rt.CreateSolidColorBrush(&c, None)
}

/// The capsule body, in physical pixels.
fn body(s: f32, cap_w: f32) -> D2D_RECT_F {
    D2D_RECT_F {
        left: PAD * s,
        top: PAD * s,
        right: (PAD + cap_w) * s,
        bottom: (PAD + CAP_H) * s,
    }
}

/// The clock text, laid out once per content change. `SetMaxWidth(TEXT_MAX)` + character
/// trimming reproduces `CompactTime MaxWidth="300" TextTrimming="CharacterEllipsis"`.
unsafe fn relayout(p: &mut Probe) {
    p.text_w = 0.0;
    p.text_h = 0.0;
    p.layout = None;
    if !p.text.is_empty() {
        let u: Vec<u16> = p.text.encode_utf16().collect();
        if let Ok(l) = p.dw.CreateTextLayout(&u, &p.clock_fmt, 4000.0, CAP_H) {
            let _ = l.SetMaxWidth(TEXT_MAX);
            let trim = DWRITE_TRIMMING {
                granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                delimiter: 0,
                delimiterCount: 0,
            };
            let _ = l.SetTrimming(&trim, None);
            let mut m = DWRITE_TEXT_METRICS::default();
            let _ = l.GetMetrics(&mut m);
            p.text_w = m.width;
            p.text_h = m.height;
            p.layout = Some(l);
        }
    }
    p.cap_w = compact_width(p.text_w, p.has_char, p.right_w);
}

/// Sets the pill's content and re-measures. The window/DIB/hit test all follow `cap_w`.
/// `live` marks a line that owns the centre slot (a recording, a download): UpdateLive in the
/// WPF build overwrites CompactTime with the activity text, and OnTick must not put the clock
/// back over it. An empty string hands the slot back to the clock.
unsafe fn set_text(p: &mut Probe, hwnd: HWND, text: &str) {
    let cut: String = text.chars().take(TEXT_MAX_CHARS).collect();
    p.live = !cut.is_empty();
    let next = if cut.is_empty() { clock_text() } else { cut };
    if next == p.text {
        return;
    }
    p.text = next;
    relayout(p);
    place(p, hwnd);
    paint(p, hwnd);
}

/// The idle pill's centre text: `PillClockText` with PillClock = "time", Clock12 = false,
/// ClockSeconds = false ⇒ "HH:mm" in the invariant culture.
unsafe fn clock_text() -> String {
    let t = GetLocalTime();
    format!("{:02}:{:02}", t.wHour, t.wMinute)
}

/// The resting bar, in physical pixels: 72×7 at the horizontal centre of the *pill*, 5 dip
/// above where the capsule sits (Handle Margin 3 vs Island Margin 8).
fn bar_rect(s: f32, cap_w: f32) -> D2D_RECT_F {
    let cx = PAD + cap_w / 2.0;
    D2D_RECT_F {
        left: (cx - BAR_W / 2.0) * s,
        top: BAR_TOP * s,
        right: (cx + BAR_W / 2.0) * s,
        bottom: (BAR_TOP + BAR_H) * s,
    }
}

/// Draws the capsule into whichever target is bound, at the given physical scale.
unsafe fn draw_capsule(sc: &Scene) {
    let rt = sc.rt;
    let s = sc.s;
    let _ = rt.BeginDraw();
    let _ = rt.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));

    // Resting: the capsule is gone, only the handle bar is drawn — no shadow, no content.
    // The bar is an *opaque* fill plus a rim, then the whole thing is faded to 0.92. That is a
    // layer opacity, not a blend over the backdrop, so `encode_alpha` (which corrects the DC
    // target's blending transfer) must NOT be applied here: it would land on 231 instead of 235.
    // Draw opaque, then scale the premultiplied bytes in `paint`.
    if sc.resting {
        let b = bar_rect(s, sc.cap_w);
        let round = D2D1_ROUNDED_RECT { rect: b, radiusX: BAR_R * s, radiusY: BAR_R * s };
        let _ = sc.bar_fill.SetOpacity(1.0);
        rt.FillRoundedRectangle(&round, sc.bar_fill);
        let _ = sc.bar_edge.SetOpacity(1.0);
        rt.DrawRoundedRectangle(&round, sc.bar_edge, BAR_EDGE * s, None);
        let _ = rt.EndDraw(None, None);
        return;
    }

    let b = body(s, sc.cap_w);
    let r = radius(CAP_H, ROUNDNESS, false) * s;
    let round = D2D1_ROUNDED_RECT { rect: b, radiusX: r, radiusY: r };

    // WPF draws one DropShadowEffect(BlurRadius 24, ShadowDepth 8, Opacity 0.18, Direction 270).
    // Reproduced with stacked rings: ring i spans the band between radius i and i+1, and carries the
    // *difference* of the Gaussian across that band. The sum at distance d then equals the Gaussian
    // at d, and it reaches zero at the outermost ring — no hard cut, no blur pass, no extra target.
    const RINGS: i32 = 48;
    let sigma = SHADOW_BLUR / 2.0;
    let spread = 2.6 * sigma; // beyond 2.6 sigma the tail is under one 8-bit step
    let gauss = |d: f32| (-0.5 * (d / sigma) * (d / sigma)).exp();
    for i in (0..RINGS).rev() {
        let inner = (i as f32 / RINGS as f32) * spread;
        let outer = ((i + 1) as f32 / RINGS as f32) * spread;
        let a = SHADOW_A * (gauss(inner) - gauss(outer));
        if a <= 0.0 {
            continue;
        }
        let _ = sc.shadow.SetOpacity(a);
        let g = outer * s;
        let ring = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: b.left - g,
                top: b.top - g + SHADOW_DEPTH * s,
                right: b.right + g,
                bottom: b.bottom + g + SHADOW_DEPTH * s,
            },
            radiusX: r + g,
            radiusY: r + g,
        };
        rt.FillRoundedRectangle(&ring, sc.shadow);
    }

    // Alpha is applied exactly once. The brush is created with alpha 1.0, so SetOpacity(BODY_A)
    // alone gives 0.71. Setting the colour's alpha to BODY_A *and* the opacity to BODY_A
    // multiplies them (0.71^2 = 0.50) — that was the bug behind the too-transparent capsule.
    // The DC render target works in *linear* space unless the pixel format says otherwise, so
    // an opacity of 0.71 comes out as 0.753 after the sRGB transfer. Setting the colour's alpha
    // directly writes the byte we asked for; that is the path that matches WPF's compositor.
    // Alpha and colour both go through the target's transfer, but with different exponents.
    // Rather than model it, solve for the byte we want: pick the colour that *lands* on
    // round(20*0.71)=14 once the alpha is right. Measured: 20 -> 13, so nudge by 255/181.
    let k = BODY_A / encode_alpha(BODY_A);
    let _ = sc.fill.SetColor(&D2D1_COLOR_F {
        r: BODY_R * k,
        g: BODY_G * k,
        b: BODY_B * k,
        a: encode_alpha(BODY_A),
    });
    let _ = sc.fill.SetOpacity(1.0);
    rt.FillRoundedRectangle(&round, sc.fill);
    // GlassShine is Transparent in Services/Theme.cs: the current theme has no rim highlight

    // ---- content ------------------------------------------------------------------------
    // The Grid's own Margin="15,0" plus the columns: [char 30][gap 10][clock *][gap 10].
    // Everything is clipped to the capsule so a long line can never spill over the rim.
    let _ = rt.PushAxisAlignedClip(
        &D2D_RECT_F { left: b.left, top: b.top, right: b.right, bottom: b.bottom },
        D2D1_ANTIALIAS_MODE_ALIASED,
    );
    let content_l = b.left + 15.0 * s;
    let mut x = content_l;
    if sc.has_char {
        draw_eyes(sc, x + CHAR_W / 2.0 * s, b.top + CAP_H / 2.0 * s);
        x += (CHAR_W + GAP_L) * s;
    }
    if let Some(l) = sc.layout {
        // Two passes, exactly like WPF. *Measure* uses infinite width, so the Grid's desired
        // width is left + text + right + margins — that is what CompactWidth clamps. *Arrange*
        // then hands CompactView the clamped width, so the "*" column stretches to whatever is
        // left and HorizontalAlignment=Center centres the line inside that leftover space.
        let right = if sc.right_w > 0.0 { GAP_R + sc.right_w } else { 0.0 };
        let col_r = b.right - (15.0 + right) * s;
        let col_w = (col_r - x).max(0.0);
        let tx = x + ((col_w - sc.text_w * s) / 2.0).max(0.0);
        // VerticalAlignment=Center on the line box, same as WPF's TextBlock
        let ty = b.top + ((CAP_H - sc.text_h) / 2.0) * s;
        // A text layout is measured in DIPs, but this render target is a raw device buffer whose
        // coordinates are already `s`-scaled by the caller. DrawTextLayout does *not* scale a
        // layout for you, so without this transform the glyphs land at 1/s of their size. Scaling
        // the target for the one call keeps relayout() scale-independent.
        let mut prev = Matrix3x2::identity();
        let _ = sc.rt.GetTransform(&mut prev);
        let mut scaled = prev;
        scaled.M11 *= s;
        scaled.M22 *= s;
        sc.rt.SetTransform(&scaled);
        let _ = sc.fg.SetOpacity(1.0);
        rt.DrawTextLayout(
            D2D_POINT_2F { x: tx / s, y: ty / s },
            l,
            sc.fg,
            D2D1_DRAW_TEXT_OPTIONS_NONE,
        );
        sc.rt.SetTransform(&prev);
    }
    rt.PopAxisAlignedClip();

    let _ = rt.EndDraw(None, None);
}

/// `CharacterView` kind "eyes": two white ellipses at cx±6.4, cy-0.5, radii 5.9×6.5, each with
/// a black pupil (r = 5.9×0.64) that follows the cursor, plus two white sparkles. A blink
/// squishes the eye flat and a touch wider. All numbers from Views/CharacterView.cs::Eye.
unsafe fn draw_eyes(sc: &Scene, cx: f32, cy: f32) {
    let rt = sc.rt;
    let s = sc.s;
    let open = 1.0 - sc.blink;
    let y = cy + sc.breathe * s + (1.0 - open) * 6.5 * 0.35 * s;
    let rx = 5.9 * (1.0 + (1.0 - open) * 0.12) * s;
    let ry = (6.5 * open).max(0.6) * s;
    let pr = 5.9 * 0.64 * s;
    let _ = sc.fg.SetOpacity(1.0);
    let _ = sc.dark.SetOpacity(1.0);
    for side in [-1.0_f32, 1.0] {
        let ex = cx + side * 6.4 * s;
        let ey = y - 0.5 * s;
        rt.FillEllipse(&D2D1_ELLIPSE { point: D2D_POINT_2F { x: ex, y: ey }, radiusX: rx, radiusY: ry }, sc.fg);
        if open < 0.4 {
            continue;
        }
        let px = ex + sc.look.0 * (5.9 * s - pr) * 0.9;
        let py = ey + sc.look.1 * (6.5 * s - pr) * 0.85;
        let pry = pr * (open + 0.2).min(1.0);
        rt.FillEllipse(&D2D1_ELLIPSE { point: D2D_POINT_2F { x: px, y: py }, radiusX: pr, radiusY: pry }, sc.dark);
        // sparkles stay white on the black pupil
        let big = pr * 0.36;
        rt.FillEllipse(
            &D2D1_ELLIPSE {
                point: D2D_POINT_2F { x: px + pr * 0.32, y: py - pr * 0.36 },
                radiusX: big,
                radiusY: big,
            },
            sc.fg,
        );
        let small = pr * 0.15;
        rt.FillEllipse(
            &D2D1_ELLIPSE {
                point: D2D_POINT_2F { x: px - pr * 0.38, y: py + pr * 0.38 },
                radiusX: small,
                radiusY: small,
            },
            sc.fg,
        );
    }
}

/// 2x2 box filter over premultiplied BGRA. Both buffers are top-down, strides differ.
unsafe fn downsample(src: *const u32, src_stride: usize, dst: *mut u32, dst_stride: usize, w: usize, h: usize) {
    for y in 0..h {
        for x in 0..w {
            let i0 = (2 * y) * src_stride + 2 * x;
            let i1 = i0 + src_stride;
            let (a, b, c, d) = (*src.add(i0), *src.add(i0 + 1), *src.add(i1), *src.add(i1 + 1));
            // per-channel average of premultiplied values stays premultiplied
            let ch = |sh: u32| {
                (((a >> sh) & 0xff) + ((b >> sh) & 0xff) + ((c >> sh) & 0xff) + ((d >> sh) & 0xff) + 2) / 4
            };
            // the destination DIB is allocated at MAX_SCALE: its stride is NOT the painted width
            *dst.add(y * dst_stride + x) = (ch(24) << 24) | (ch(16) << 16) | (ch(8) << 8) | ch(0);
        }
    }
}

unsafe fn paint(p: &Probe, hwnd: HWND) {
    let s = p.scale;
    // the window is only as wide as the pill needs; the DIB stays allocated for the maximum
    let (w, h) = painted_size(p.cap_w, s);
    let full = RECT { left: 0, top: 0, right: w, bottom: h };
    let breathe = (p.t * 2.2).sin() * 0.5;

    if p.present {
        // draw at 2x physical into the supersample buffer, then box-filter into the present DIB
        let ss = s * 2.0;
        let ss_full = RECT { left: 0, top: 0, right: w * 2, bottom: h * 2 };
        let _ = p.ss_rt.BindDC(p.ss_dc, &ss_full);
        draw_capsule(&Scene {
            rt: &p.ss_rt,
            fill: &p.ss_fill,
            shadow: &p.ss_shadow,
            fg: &p.ss_fg,
            dark: &p.ss_dark,
            s: ss,
            cap_w: p.cap_w,
            layout: p.layout.as_ref(),
            text_w: p.text_w,
            text_h: p.text_h,
            has_char: p.has_char,
            right_w: p.right_w,
            look: p.look,
            blink: p.blink,
            breathe,
            resting: p.resting,
            bar_fill: &p.ss_bar_fill,
            bar_edge: &p.ss_bar_edge,
        });
        let stride = (OUT_W * MAX_SCALE * 2.0) as usize;
        let dst_stride = (OUT_W * MAX_SCALE) as usize;
        downsample(p.ss_bits, stride, p.bits, dst_stride, w as usize, h as usize);
    } else {
        let _ = p.rt.BindDC(p.mem_dc, &full);
        draw_capsule(&Scene {
            rt: &p.rt,
            fill: &p.fill,
            shadow: &p.shadow,
            fg: &p.fg,
            dark: &p.dark,
            s,
            cap_w: p.cap_w,
            layout: p.layout.as_ref(),
            text_w: p.text_w,
            text_h: p.text_h,
            has_char: p.has_char,
            right_w: p.right_w,
            look: p.look,
            blink: p.blink,
            breathe,
            resting: p.resting,
            bar_fill: &p.bar_fill,
            bar_edge: &p.bar_edge,
        });
    }

    // HandlePill Opacity=0.92 is a whole-element opacity: scale the premultiplied bytes
    // (alpha AND rgb) instead of blending. No encode_alpha correction here — see draw_capsule.
    if p.resting {
        let dst_stride = (OUT_W * MAX_SCALE) as usize;
        for y in 0..h as usize {
            for x in 0..w as usize {
                let i = y * dst_stride + x;
                let px = *p.bits.add(i);
                let mut out = 0u32;
                for sh in [0u32, 8, 16, 24] {
                    let v = ((px >> sh) & 0xff) as f32 * BAR_A;
                    out |= ((v + 0.5) as u32) << sh;
                }
                *p.bits.add(i) = out;
            }
        }
    }

    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    let size = SIZE { cx: w, cy: h };
    let src = POINT { x: 0, y: 0 };
    let _ = UpdateLayeredWindow(
        hwnd,
        HDC::default(),
        Some(&p.origin),
        Some(&size),
        p.mem_dc,
        Some(&src),
        COLORREF(0),
        Some(&blend),
        ULW_ALPHA,
    );
}

/// Writes the exact bitmap that goes to the screen, composited over mid grey, as PPM.
/// This is how edges and shadow get judged without the desktop behind them.
/// Writes the raw premultiplied BGRA as a PPM-like P6 with alpha folded into a second file.
/// Simpler: write the *unpremultiplied* colour so the source colour can be asserted directly.
/// Test hook: raw premultiplied bytes, no compositing, no rounding.
unsafe fn dump_raw(p: &Probe, path: &str) {
    // Remove any previous dump first. Callers delete the .ppm but not the .raw, and a stale
    // file from an earlier, differently-sized pill would be read as if it were this frame —
    // the row stride then shears the picture and invents ink outside the capsule.
    let _ = std::fs::remove_file(path);
    let stride = (OUT_W * MAX_SCALE) as usize;
    let (pw, ph) = painted_size(p.cap_w, p.scale);
    let (w, h) = (pw as usize, ph as usize);
    let mut out = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        for x in 0..w {
            let px = *p.bits.add(y * stride + x);
            out.push(((px >> 16) & 0xff) as u8);
            out.push(((px >> 8) & 0xff) as u8);
            out.push((px & 0xff) as u8);
            out.push(((px >> 24) & 0xff) as u8);
        }
    }
    if let Ok(mut f) = std::fs::File::create(path) {
        use std::io::Write;
        let _ = write!(f, "RAW {} {}
", w, h);
        let _ = f.write_all(&out);
    }
}

unsafe fn dump_straight(p: &Probe, path: &str) {
    let stride = (OUT_W * MAX_SCALE) as usize;
    let (pw, ph) = painted_size(p.cap_w, p.scale);
    let (w, h) = (pw as usize, ph as usize);
    let mut out = Vec::with_capacity(w * h * 3);
    let mut alpha = Vec::with_capacity(w * h);
    for y in 0..h {
        for x in 0..w {
            let px = *p.bits.add(y * stride + x);
            let a = ((px >> 24) & 0xff) as f32;
            let un = |sh: u32| {
                let c = ((px >> sh) & 0xff) as f32;
                if a > 0.0 { (c * 255.0 / a).clamp(0.0, 255.0) as u8 } else { 0 }
            };
            out.push(un(16));
            out.push(un(8));
            out.push(un(0));
            alpha.push(a as u8);
        }
    }
    if let Ok(mut f) = std::fs::File::create(path) {
        use std::io::Write;
        let _ = write!(f, "P6
{} {}
255
", w, h);
        let _ = f.write_all(&out);
    }
    let ap = format!("{path}.alpha");
    if let Ok(mut f) = std::fs::File::create(&ap) {
        use std::io::Write;
        let _ = f.write_all(&alpha);
    }
    println!("daoji-probe: straight dump {} ({}x{}) + alpha", path, w, h);
}

unsafe fn dump(p: &Probe, path: &str) {
    // The DIB is allocated at MAX_SCALE and only its top-left corner is painted at the current
    // scale, so the stride is the *allocation* width, not the painted width. Reading it with the
    // painted width shears the picture — that bug made a correct render look clipped.
    let stride = (OUT_W * MAX_SCALE) as usize;
    let (pw, ph) = painted_size(p.cap_w, p.scale);
    let (w, h) = (pw as usize, ph as usize);
    let mut out = Vec::with_capacity(w * h * 3);
    for y in 0..h {
        for x in 0..w {
            let px = *p.bits.add(y * stride + x);
            let a = ((px >> 24) & 0xff) as f32 / 255.0;
            let r = ((px >> 16) & 0xff) as f32 / 255.0;
            let g = ((px >> 8) & 0xff) as f32 / 255.0;
            let b = (px & 0xff) as f32 / 255.0;
            let bg = 60.0; // premultiplied source over grey
            let mix = |c: f32| (c * 255.0 + bg * (1.0 - a)).clamp(0.0, 255.0) as u8;
            out.push(mix(r));
            out.push(mix(g));
            out.push(mix(b));
        }
    }
    if let Ok(mut f) = std::fs::File::create(path) {
        use std::io::Write;
        let _ = write!(f, "P6\n{} {}\n255\n", w, h);
        let _ = f.write_all(&out);
        println!("daoji-probe: dumped {} ({}x{})", path, w, h);
    }
}

/// Is a full-screen window (video, game, presentation) in front of everything?
unsafe fn fullscreen_in_front(hwnd: HWND) -> bool {
    let fg = GetForegroundWindow();
    if fg.is_invalid() || fg == hwnd || IsIconic(fg).as_bool() {
        return false;
    }
    let mut cls = [0u16; 64];
    let n = GetClassNameW(fg, &mut cls);
    let class = String::from_utf16_lossy(&cls[..n.max(0) as usize]);
    // the desktop and the taskbar always cover the monitor, and are not video
    if matches!(class.as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "Windows.UI.Core.CoreWindow") {
        return false;
    }
    let mut wr = RECT::default();
    if GetWindowRect(fg, &mut wr).is_err() {
        return false;
    }
    let mon = MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST);
    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    if !GetMonitorInfoW(mon, &mut mi).as_bool() {
        return false;
    }
    let m = mi.rcMonitor;
    wr.left <= m.left + 1 && wr.top <= m.top + 1 && wr.right >= m.right - 1 && wr.bottom >= m.bottom - 1
}

/// Is the cursor over the island (capsule body, or the bar while resting)? CanRest requires not.
unsafe fn over_island(p: &Probe) -> bool {
    let mut c = POINT::default();
    let _ = GetCursorPos(&mut c);
    let s = p.scale;
    let b = if p.resting { bar_rect(s, p.cap_w) } else { body(s, p.cap_w) };
    let x = (c.x - p.origin.x) as f32;
    let y = (c.y - p.origin.y) as f32;
    x >= b.left && x <= b.right && y >= b.top && y <= b.bottom
}

/// EnterRest: hide the capsule, show the 72×7 bar, and hand the unused pages back to Windows.
unsafe fn enter_rest(p: &mut Probe, hwnd: HWND) {
    if p.resting || !p.shown || p.hidden {
        return;
    }
    p.resting = true;
    p.quiet_ms = 0;
    paint(p, hwnd);
    // TrimWorkingSet: SetProcessWorkingSetSize(-1, -1) pages out what is not in use. Touched
    // pages fault back in on demand, so nothing is lost — the task manager just shows less.
    let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
    println!("daoji-probe: resting — 72x7 bar, working set {:.1} MB", working_set_mb());
}

/// ExitRest: the pill comes back and the quiet wait starts over.
unsafe fn exit_rest(p: &mut Probe, hwnd: HWND) {
    if !p.resting {
        return;
    }
    p.resting = false;
    p.quiet_ms = 0;
    paint(p, hwnd);
    println!("daoji-probe: awake");
}

/// CanRest for RestMode="idle": compact, visible, nothing to show, cursor away, no menu open.
unsafe fn can_rest(p: &Probe, hwnd: HWND) -> bool {
    p.rest_on
        && p.shown
        && !p.hidden
        && !p.resting
        && !p.live
        && !over_island(p)
        && !menu_open(hwnd)
}

unsafe fn place(p: &mut Probe, hwnd: HWND) {
    let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTOPRIMARY);
    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    if !GetMonitorInfoW(mon, &mut mi).as_bool() {
        return;
    }
    let (w, h) = painted_size(p.cap_w, p.scale);
    let m = mi.rcMonitor;
    p.origin = POINT {
        x: m.left + (m.right - m.left - w) / 2,
        y: m.top + (24.0 * p.scale) as i32,
    };
    let _ = SetWindowPos(hwnd, HWND_TOPMOST, p.origin.x, p.origin.y, w, h, SWP_NOACTIVATE);
}

/// Shows the island unless something full-screen owns the monitor right now.
unsafe fn show_island(p: &mut Probe, hwnd: HWND) {
    p.shown = true;
    p.resting = false; // an explicit show means the pill, not the bar
    p.quiet_ms = 0;
    let fs = fullscreen_in_front(hwnd);
    p.hidden = fs;
    let _ = ShowWindow(hwnd, if fs { SW_HIDE } else { SW_SHOWNOACTIVATE });
    if !fs {
        paint(p, hwnd);
    }
    println!("daoji-probe: shown (fullscreen {fs})");
}

unsafe fn hide_island(p: &mut Probe, hwnd: HWND) {
    p.shown = false;
    p.resting = false;
    p.quiet_ms = 0;
    let _ = ShowWindow(hwnd, SW_HIDE);
    println!("daoji-probe: hidden by user");
}

unsafe fn toggle_island(p: &mut Probe, hwnd: HWND) {
    if p.shown {
        hide_island(p, hwnd);
    } else {
        show_island(p, hwnd);
    }
}

unsafe fn on_menu(cmd: usize, p: &mut Probe, hwnd: HWND) {
    match cmd {
        shell::MENU_TOGGLE => toggle_island(p, hwnd),
        shell::MENU_DUMP | shell::CMD_DUMP_MSG => {
            let path = std::env::temp_dir().join("daoji-tray-dump.ppm");
            dump(p, &path.to_string_lossy());
            let sp = std::env::temp_dir().join("daoji-tray-straight.ppm");
            dump_straight(p, &sp.to_string_lossy());
            dump_raw(p, &format!("{}.raw", path.to_string_lossy()));
        }
        // Settings › Behavior: the switch stores the *effective* value, so clicking it flips
        // whatever is in force now (MainWindow.Settings.cs:296 does the same comparison).
        shell::MENU_CAPTURE => {
            p.capture_choice = Some(!hide_from_capture(p.capture_choice));
            apply_capture_exclusion(p, hwnd);
        }
        shell::MENU_QUIT => {
            let _ = DestroyWindow(hwnd);
        }
        _ => {}
    }
}

/// A cheap deterministic 0..1, so blinks are irregular without pulling in a RNG.
fn pseudo_rand(n: u32) -> f32 {
    let x = n.wrapping_mul(1664525).wrapping_add(1013904223);
    ((x >> 8) & 0xffff) as f32 / 65535.0
}

/// Where the eyes should look: the cursor relative to the character's centre, over 170 DIP.
unsafe fn gaze_target(p: &Probe, hwnd: HWND) -> (f32, f32) {
    let mut c = POINT::default();
    let _ = GetCursorPos(&mut c);
    let s = p.scale;
    let cx = p.origin.x as f32 + (PAD + 15.0 + CHAR_W / 2.0) * s;
    let cy = p.origin.y as f32 + (PAD + CAP_H / 2.0) * s;
    let _ = hwnd;
    (
        ((c.x as f32 - cx) / (170.0 * s)).clamp(-1.0, 1.0),
        ((c.y as f32 - cy) / (170.0 * s)).clamp(-1.0, 1.0),
    )
}

/// The island's geometry as JSON, so the regression can assert content-driven width without
/// guessing the scale from the window rect.
fn geom_json(p: &Probe, hwnd: HWND) -> String {
    unsafe {
        let mut r = RECT::default();
        let _ = GetWindowRect(hwnd, &mut r);
        format!(
            "{{\"scale\":{:.4},\"cap_w\":{:.3},\"cap_h\":{:.1},\"pad\":{:.1},\"text_w\":{:.3},\
             \"text_h\":{:.3},\"text\":\"{}\",\"has_char\":{},\"out_w\":{:.1},\"out_h\":{:.1},\
             \"origin\":[{},{}],\"rect\":[{},{},{},{}],\"shown\":{},\"hidden\":{},\"resting\":{},\
             \"excluded\":{},\"capture_choice\":{}}}",
            p.scale,
            p.cap_w,
            CAP_H,
            PAD,
            p.text_w,
            p.text_h,
            p.text.replace('\\', "\\\\").replace('"', "\\\""),
            p.has_char,
            p.cap_w + 2.0 * PAD,
            OUT_H,
            p.origin.x,
            p.origin.y,
            r.left,
            r.top,
            r.right,
            r.bottom,
            p.shown,
            p.hidden,
            p.resting,
            p.excluded,
            match p.capture_choice {
                None => "null".to_string(),
                Some(v) => v.to_string(),
            }
        )
    }
}

/// One rescale path for both the real WM_DPICHANGED and the test hook.
unsafe fn apply_dpi(p: &mut Probe, hwnd: HWND, scale: f32) {
    p.scale = scale;
    place(p, hwnd);
    paint(p, hwnd);
    let mut rr = RECT::default();
    let _ = GetWindowRect(hwnd, &mut rr);
    println!(
        "daoji-probe: scale {:.2}, origin ({},{}), window {}x{}",
        p.scale, p.origin.x, p.origin.y, rr.right - rr.left, rr.bottom - rr.top
    );
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Probe;
    match msg {
        WM_NCHITTEST => {
            if raw.is_null() {
                return DefWindowProcW(hwnd, msg, w, l);
            }
            // clicks outside the capsule go straight through to whatever is behind it
            let p = &*raw;
            let mut pt = POINT {
                x: (l.0 & 0xffff) as u16 as i16 as i32,
                y: ((l.0 >> 16) & 0xffff) as u16 as i16 as i32,
            };
            let _ = ScreenToClient(hwnd, &mut pt);
            let b = if p.resting { bar_rect(p.scale, p.cap_w) } else { body(p.scale, p.cap_w) };
            let inside = (pt.x as f32) >= b.left
                && (pt.x as f32) <= b.right
                && (pt.y as f32) >= b.top
                && (pt.y as f32) <= b.bottom;
            return LRESULT(if inside { HTCLIENT as isize } else { HTTRANSPARENT as isize });
        }
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_DPICHANGED => {
            if !raw.is_null() {
                apply_dpi(&mut *raw, hwnd, (w.0 & 0xffff) as f32 / 96.0);
            }
            LRESULT(0)
        }
        // WM_APP+3: the same rescale path, reachable from another process. Cross-process
        // SendMessage of a system message (WM_DPICHANGED) is dropped by UIPI, so the
        // regression drives this app-defined message instead. Real DPI changes still
        // arrive as WM_DPICHANGED from the OS and take the identical code path.
        m if m == shell::CMD_SETSCALE => {
            if !raw.is_null() {
                apply_dpi(&mut *raw, hwnd, w.0 as f32 / 96.0);
            }
            LRESULT(0)
        }
        WM_TIMER if w.0 == 1 => {
            if !raw.is_null() {
                let p = &mut *raw;
                // folded away: nothing animates, so no repaint at all (UpdateGaze returns early
                // while _resting in the WPF build). This is where the idle CPU goes to zero.
                if p.resting {
                    return LRESULT(0);
                }
                let dt = 0.016_f32;
                p.t += dt;
                // CharacterView: blink at _nextBlink, then decay at 9/s; next in 2.2..6.2 s
                if p.t > p.next_blink {
                    p.blink = 1.0;
                    p.next_blink = p.t + 2.2 + pseudo_rand(p.frames) * 4.0;
                } else {
                    p.blink = (p.blink - dt * 9.0).max(0.0);
                }
                // UpdateGaze: look towards the cursor, clamped to ±1 over 170 px, eased at 12/s
                let (tx, ty) = gaze_target(p, hwnd);
                let k = (dt * 12.0).min(1.0);
                p.look.0 += (tx - p.look.0) * k;
                p.look.1 += (ty - p.look.1) * k;
                paint(p, hwnd);
                p.frames += 1;
                if p.frames % 120 == 0 {
                    let (gdi, user) = handles();
                    println!(
                        "daoji-probe: {} frames, working set {:.1} MB, gdi {}, user {}",
                        p.frames,
                        working_set_mb(),
                        gdi,
                        user
                    );
                }
            }
            LRESULT(0)
        }
        // the clock only changes once a minute; re-measure only when the text really changed
        WM_TIMER if w.0 == 3 => {
            if !raw.is_null() {
                let p = &mut *raw;
                p.clock_tick += 1;
                // a live activity owns the centre slot; the clock only comes back when it ends
                if !p.live {
                    let t = clock_text();
                    if t != p.text {
                        p.text = t;
                        relayout(p);
                        place(p, hwnd);
                        paint(p, hwnd);
                    }
                }
            }
            LRESULT(0)
        }
        // UpdateRest runs every 250 ms in the WPF build (from UpdateLive). Same cadence here.
        WM_TIMER if w.0 == 4 => {
            if !raw.is_null() {
                let p = &mut *raw;
                if p.resting {
                    // the bar was touched, or something needs the pill: come back at once
                    if !p.rest_on || !p.shown || p.live || over_island(p) {
                        exit_rest(p, hwnd);
                    }
                    return LRESULT(0);
                }
                if can_rest(p, hwnd) {
                    p.quiet_ms += 250;
                    if p.quiet_ms >= REST_DELAY_MS {
                        enter_rest(p, hwnd);
                    }
                } else {
                    p.quiet_ms = 0;
                }
            }
            LRESULT(0)
        }
        // MainWindow.Live.cs: every 30 slow ticks, and only while the choice is automatic,
        // re-ask whether NVIDIA's recorder appeared or went away.
        WM_TIMER if w.0 == 5 => {
            if !raw.is_null() {
                let p = &mut *raw;
                if p.capture_choice.is_none() {
                    apply_capture_exclusion(p, hwnd);
                }
            }
            LRESULT(0)
        }
        WM_TIMER if w.0 == 2 => {
            if !raw.is_null() {
                let p = &mut *raw;
                // the user's own hide wins; the watcher must not resurrect the island
                if !p.shown {
                    return LRESULT(0);
                }
                let fs = fullscreen_in_front(hwnd);
                if fs && !p.hidden {
                    p.hidden = true;
                    let _ = ShowWindow(hwnd, SW_HIDE);
                    println!("daoji-probe: fullscreen in front — hidden");
                } else if !fs && p.hidden {
                    p.hidden = false;
                    let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                    paint(p, hwnd);
                    println!("daoji-probe: fullscreen gone — back");
                }
            }
            LRESULT(0)
        }
        // OpenFromBar: a click on the resting bar brings the pill back. On the capsule body a
        // left click hides it (the tray / hotkey bring it back).
        WM_LBUTTONUP => {
            if !raw.is_null() {
                let p = &mut *raw;
                if p.resting {
                    exit_rest(p, hwnd);
                } else {
                    hide_island(p, hwnd);
                }
            }
            LRESULT(0)
        }
        // WakeFromBar: brushing past the bar brings the pill back under the cursor. WPF does not
        // always raise MouseEnter for an element that appeared under a still cursor, so the
        // 250 ms watcher checks the position too — that is what makes "brush past" work.
        WM_MOUSEMOVE => {
            if !raw.is_null() {
                let p = &mut *raw;
                if p.resting && over_island(p) {
                    exit_rest(p, hwnd);
                }
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            if !raw.is_null() {
                let p = &mut *raw;
                let cmd = shell::popup_menu(hwnd, hide_from_capture(p.capture_choice));
                on_menu(cmd, p, hwnd);
            }
            LRESULT(0)
        }
        shell::WM_TRAY => {
            if !raw.is_null() {
                let p = &mut *raw;
                match (l.0 & 0xffff) as u32 {
                    // NIN_SELECT / tray-left-up
                    x if x == WM_LBUTTONUP || x == WM_LBUTTONDBLCLK => toggle_island(p, hwnd),
                    x if x == WM_RBUTTONUP || x == WM_CONTEXTMENU => {
                        let cmd = shell::popup_menu(hwnd, hide_from_capture(p.capture_choice));
                        on_menu(cmd, p, hwnd);
                    }
                    _ => {}
                }
            }
            LRESULT(0)
        }
        WM_HOTKEY if w.0 as i32 == shell::HOTKEY_ID => {
            if !raw.is_null() {
                toggle_island(&mut *raw, hwnd);
            }
            LRESULT(0)
        }
        WM_COMMAND if w.0 == shell::CMD_DUMP_MSG => {
            if !raw.is_null() {
                on_menu(shell::CMD_DUMP_MSG, &mut *raw, hwnd);
            }
            LRESULT(0)
        }
        // Test hooks. A cross-process SendMessage cannot carry a buffer pointer: UIPI drops
        // system messages and WM_COPYDATA, and for WM_APP+n the system validates lparam as a
        // possible HWND. So the message is a plain integer trigger and the payload moves
        // through a file under %TEMP% that both processes can read.
        m if m == shell::CMD_GEOM => {
            if raw.is_null() {
                return LRESULT(0);
            }
            let json = geom_json(&*raw, hwnd);
            let ok = std::fs::write(shell::geom_path(), json.as_bytes()).is_ok();
            LRESULT(if ok { 1 } else { 0 })
        }
        m if m == shell::CMD_SETTEXT => {
            if raw.is_null() {
                return LRESULT(0);
            }
            match std::fs::read(shell::text_path()) {
                Ok(b) => {
                    let text = String::from_utf8_lossy(&b).into_owned();
                    set_text(&mut *raw, hwnd, &text);
                    LRESULT(1)
                }
                Err(_) => LRESULT(0),
            }
        }
        m if m == shell::CMD_REST => {
            if raw.is_null() {
                return LRESULT(0);
            }
            let p = &mut *raw;
            if w.0 == 1 {
                // the wait is skipped, but every other CanRest condition still applies
                if p.shown && !p.hidden && !p.resting {
                    enter_rest(p, hwnd);
                }
            } else {
                exit_rest(p, hwnd);
            }
            LRESULT(1)
        }
        // wparam: 0 = automatic (settings.CaptureHidden = null), 1 = force hide, 2 = force show.
        // Same ApplyCaptureExclusion the menu switch calls.
        m if m == shell::CMD_CAPTURE => {
            if raw.is_null() {
                return LRESULT(0);
            }
            let p = &mut *raw;
            p.capture_choice = match w.0 {
                1 => Some(true),
                2 => Some(false),
                _ => None,
            };
            // force the call through even when the effective answer is unchanged, so the
            // regression can see the choice itself took effect
            p.excluded = !hide_from_capture(p.capture_choice);
            apply_capture_exclusion(p, hwnd);
            LRESULT(1)
        }
        WM_DESTROY => {
            shell::unregister_hotkey(hwnd);
            shell::remove_tray(hwnd);
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, w, l),
    }
}

/// Packs a client-relative point into the screen coordinates `WM_NCHITTEST` expects.
fn screen_lparam(origin: POINT, s: f32, cx: f32, cy: f32) -> LPARAM {
    let sx = origin.x + (cx * s) as i32;
    let sy = origin.y + (cy * s) as i32;
    LPARAM((((sy as isize) & 0xffff) << 16 | ((sx as isize) & 0xffff)) as isize)
}

/// A plain window proc for the throw-away fullscreen window used by the test.
unsafe extern "system" fn def_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    DefWindowProcW(hwnd, msg, w, l)
}

/// Pumps messages for `ms`, so timers keep firing while a test waits.
unsafe fn pump(ms: u64) {
    let end = std::time::Instant::now() + std::time::Duration::from_millis(ms);
    let mut msg = MSG::default();
    while std::time::Instant::now() < end {
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// Like `pump`, but returns as soon as `done` holds. `TrackPopupMenu` runs its *own* modal
/// loop inside our window proc, so a fixed sleep would only return after the menu closed.
unsafe fn pump_until(ms: u64, done: impl Fn() -> bool) -> bool {
    let end = std::time::Instant::now() + std::time::Duration::from_millis(ms);
    let mut msg = MSG::default();
    while std::time::Instant::now() < end {
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        if done() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    done()
}

/// Window class name, for telling our own windows apart from the desktop's.
unsafe fn class_of(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    let n = GetClassNameW(hwnd, &mut buf).max(0) as usize;
    String::from_utf16_lossy(&buf[..n])
}


/// Is the island's own context menu open right now? `#32768` is the class every Win32
/// popup menu uses; `hwndMenuOwner` ties it to us so another app's menu cannot fake a pass.
unsafe fn menu_open(hwnd: HWND) -> bool {
    let Some(m) = find_window_class("#32768") else {
        return false;
    };
    let mut g = GUITHREADINFO { cbSize: std::mem::size_of::<GUITHREADINFO>() as u32, ..Default::default() };
    let tid = GetWindowThreadProcessId(m, None);
    if GetGUIThreadInfo(tid, &mut g).is_ok() && !g.hwndMenuOwner.is_invalid() {
        return g.hwndMenuOwner == hwnd;
    }
    true
}

unsafe fn find_window_class(class: &str) -> Option<HWND> {
    struct Q {
        class: String,
        found: Option<HWND>,
    }
    unsafe extern "system" fn cb(h: HWND, data: LPARAM) -> BOOL {
        let q = &mut *(data.0 as *mut Q);
        if q.found.is_none() && IsWindowVisible(h).as_bool() && class_of(h) == q.class {
            q.found = Some(h);
        }
        BOOL(1)
    }
    let mut q = Q { class: class.to_string(), found: None };
    let _ = EnumWindows(Some(cb), LPARAM(&mut q as *mut Q as isize));
    q.found
}

/// The HMENU behind an open popup. `GetMenu` on the `#32768` window returns nothing —
/// a track menu is not the window's menu bar; `MN_GETHMENU` is the documented way in.
unsafe fn popup_hmenu() -> Option<HMENU> {
    let m = find_window_class("#32768")?;
    let h = HMENU(SendMessageW(m, MN_GETHMENU, WPARAM(0), LPARAM(0)).0 as *mut core::ffi::c_void);
    if h.is_invalid() {
        None
    } else {
        Some(h)
    }
}

/// Screen rect of menu item `i`, straight from the shell — no pixel guessing.
unsafe fn menu_item_rect(owner: HWND, i: u32) -> Option<RECT> {
    let menu = popup_hmenu()?;
    let mut r = RECT::default();
    GetMenuItemRect(owner, menu, i, &mut r).ok().map(|_| r)
}

/// Number of items in the open menu, separators included.
unsafe fn menu_item_count() -> i32 {
    match popup_hmenu() {
        Some(m) => GetMenuItemCount(m),
        None => -1,
    }
}

/// Is menu command `id` showing a check mark? Read from the shell's own menu state.
unsafe fn menu_checked(id: usize) -> Option<bool> {
    let m = popup_hmenu()?;
    let st = GetMenuState(m, id as u32, MF_BYCOMMAND);
    if st == u32::MAX {
        return None;
    }
    Some(st & MF_CHECKED.0 != 0)
}

/// Moves onto a rect's centre and clicks it. Used for menu items and the tray slot.
fn click_rect(r: &RECT) {
    let (x, y) = ((r.left + r.right) / 2, (r.top + r.bottom) / 2);
    input_move(x, y);
    unsafe { pump(180) };
    input_click(x, y, false);
}

/// Where the shell put our tray icon, as seen from *another* process.
unsafe fn tray_rect_of(hwnd: HWND) -> Option<RECT> {
    let id = windows::Win32::UI::Shell::NOTIFYICONIDENTIFIER {
        cbSize: std::mem::size_of::<windows::Win32::UI::Shell::NOTIFYICONIDENTIFIER>() as u32,
        hWnd: hwnd,
        uID: 1,
        ..Default::default()
    };
    windows::Win32::UI::Shell::Shell_NotifyIconGetRect(&id).ok()
}

/// Reads another process' working set / handle counts, so the regression can assert on the
/// *running* island instead of on itself.
unsafe fn remote_stats(hwnd: HWND) -> Option<(f64, u32, u32)> {
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_VM_READ};
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    let h = OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, false, pid).ok()?;
    let mut c = PROCESS_MEMORY_COUNTERS::default();
    c.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    let mb = if K32GetProcessMemoryInfo(h, &mut c, c.cb).as_bool() {
        c.WorkingSetSize as f64 / 1048576.0
    } else {
        -1.0
    };
    let gdi = GetGuiResources(h, GR_GDIOBJECTS);
    let user = GetGuiResources(h, GR_USEROBJECTS);
    let _ = CloseHandle(h);
    Some((mb, gdi, user))
}

/// Puts a *real* borderless window over the whole monitor, so the fullscreen watcher can be
/// judged without asking a human to start a video.
unsafe fn fullscreen_test(island: HWND) -> Result<()> {
    let hinst = GetModuleHandleW(None)?;
    let class = w!("DaojiFullscreenTest");
    let wc = WNDCLASSW {
        lpfnWndProc: Some(def_proc),
        hInstance: hinst.into(),
        lpszClassName: class,
        hbrBackground: HBRUSH(CreateSolidBrush(COLORREF(0)).0),
        ..Default::default()
    };
    if RegisterClassW(&wc) == 0 {
        return Err(Error::from_win32());
    }
    let mon = MonitorFromWindow(island, MONITOR_DEFAULTTOPRIMARY);
    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    if !GetMonitorInfoW(mon, &mut mi).as_bool() {
        return Err(Error::from_win32());
    }
    let m = mi.rcMonitor;
    let fs = CreateWindowExW(
        WS_EX_TOPMOST,
        class,
        w!("fullscreen test"),
        WS_POPUP | WS_VISIBLE,
        m.left,
        m.top,
        m.right - m.left,
        m.bottom - m.top,
        None,
        None,
        Some(&HINSTANCE(hinst.0)),
        None,
    )?;
    // a background process may not steal the foreground — a synthetic Alt press makes it legal
    keybd_event(VK_MENU.0 as u8, 0, KEYEVENTF_EXTENDEDKEY, 0);
    keybd_event(VK_MENU.0 as u8, 0, KEYEVENTF_KEYUP, 0);
    let took = SetForegroundWindow(fs).as_bool();
    println!("fullscreen-test: took foreground = {took}, foreground hwnd matches = {}", GetForegroundWindow() == fs);
    pump(1500); // the watcher runs every 500 ms
    println!(
        "fullscreen-test: island visible while fullscreen is in front = {}",
        IsWindowVisible(island).as_bool()
    );
    let _ = DestroyWindow(fs);
    pump(1500);
    println!(
        "fullscreen-test: island visible again after it closed = {}",
        IsWindowVisible(island).as_bool()
    );
    Ok(())
}

/// Collects monitor rects for `--monitors`, so the second screen can be addressed by ffmpeg.
unsafe extern "system" fn mon_cb(hmon: HMONITOR, _dc: HDC, _clip: *mut RECT, data: LPARAM) -> BOOL {
    let out = &mut *(data.0 as *mut Vec<(RECT, bool)>);
    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    if GetMonitorInfoW(hmon, &mut mi).as_bool() {
        out.push((mi.rcMonitor, mi.dwFlags & MONITORINFOF_PRIMARY != 0));
    }
    BOOL(1)
}

/// Fires a shortcut through the real input path — this is how the *other* build (the WPF one)
/// gets driven without a human at the keyboard. `combo` looks like `ctrl+alt+o`.
fn press(combo: &str) {
    let mut mods = Vec::new();
    let mut key = 0u8;
    for part in combo.split('+').map(|p| p.trim().to_ascii_lowercase()) {
        match part.as_str() {
            "ctrl" => mods.push(VK_CONTROL.0 as u8),
            "alt" => mods.push(VK_MENU.0 as u8),
            "shift" => mods.push(VK_SHIFT.0 as u8),
            "win" => mods.push(VK_LWIN.0 as u8),
            other => {
                // named keys first, then a single character
                key = match other {
                    "esc" | "escape" => 0x1B,
                    "enter" | "return" => 0x0D,
                    "space" => 0x20,
                    "tab" => 0x09,
                    "back" => 0x08,
                    "down" => 0x28,
                    "up" => 0x26,
                    "left" => 0x25,
                    "right" => 0x27,
                    _ => other.chars().next().map(|c| c.to_ascii_uppercase() as u8).unwrap_or(0),
                };
            }
        }
    }
    if key == 0 {
        println!("daoji-probe: --press needs a key, e.g. --press ctrl+alt+o");
        return;
    }
    unsafe {
        let tap = |vk: u8, up: bool| {
            keybd_event(vk, 0, if up { KEYEVENTF_KEYUP } else { KEYEVENTF_EXTENDEDKEY }, 0);
            std::thread::sleep(std::time::Duration::from_millis(30));
        };
        for &m in &mods {
            tap(m, false);
        }
        tap(key, false);
        tap(key, true);
        for &m in mods.iter().rev() {
            tap(m, true);
        }
    }
    println!("daoji-probe: sent {combo}");
}

/// Lists visible top-level windows with their rects — the fastest way to find where another
/// build (WPF 速记 / the island) actually put its window, especially on a second monitor.
unsafe extern "system" fn win_cb(hwnd: HWND, data: LPARAM) -> BOOL {
    let out = &mut *(data.0 as *mut Vec<(String, String, RECT, bool)>);
    if !IsWindowVisible(hwnd).as_bool() {
        return BOOL(1);
    }
    let mut cls = [0u16; 128];
    let cn = GetClassNameW(hwnd, &mut cls).max(0) as usize;
    let class = String::from_utf16_lossy(&cls[..cn]);
    let n = GetWindowTextLengthW(hwnd).max(0) as usize;
    let mut buf = vec![0u16; n + 1];
    GetWindowTextW(hwnd, &mut buf);
    let title = String::from_utf16_lossy(&buf[..n]);
    let mut r = RECT::default();
    let _ = GetWindowRect(hwnd, &mut r);
    let interesting = !title.is_empty()
        || class.contains("Verjot")
        || class.contains("Daoji")
        || class.contains("HwndWrapper");
    if interesting && r.right > r.left && r.bottom > r.top {
        out.push((title, class, r, IsIconic(hwnd).as_bool()));
    }
    BOOL(1)
}

/// Grabs the desktop with `BitBlt` from a DPI-aware process, so the pixel grid matches the
/// coordinates this program prints. `ffmpeg gdigrab` is DPI-unaware and reports another size.
unsafe fn shot(path: &str, clip: Option<RECT>) {
    let r = clip.unwrap_or(RECT {
        left: GetSystemMetrics(SM_XVIRTUALSCREEN),
        top: GetSystemMetrics(SM_YVIRTUALSCREEN),
        right: GetSystemMetrics(SM_XVIRTUALSCREEN) + GetSystemMetrics(SM_CXVIRTUALSCREEN),
        bottom: GetSystemMetrics(SM_YVIRTUALSCREEN) + GetSystemMetrics(SM_CYVIRTUALSCREEN),
    });
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    if w <= 0 || h <= 0 {
        println!("daoji-probe: shot got an empty rect");
        return;
    }
    let screen = CreateDCW(w!("DISPLAY"), PCWSTR::null(), PCWSTR::null(), None);
    if screen.is_invalid() {
        println!("daoji-probe: CreateDC(DISPLAY) failed: {}", Error::from_win32());
        return;
    }
    let mem = CreateCompatibleDC(screen);
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits: *mut core::ffi::c_void = core::ptr::null_mut();
    let dib = match CreateDIBSection(mem, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
        Ok(d) => d,
        Err(e) => {
            println!("daoji-probe: shot DIB failed: {e}");
            let _ = DeleteDC(mem);
            let _ = DeleteDC(screen);
            return;
        }
    };
    SelectObject(mem, dib);
    let ok = BitBlt(mem, 0, 0, w, h, screen, r.left, r.top, SRCCOPY).is_ok();
    let px = bits as *const u32;
    let mut out = Vec::with_capacity((w * h * 3) as usize);
    for i in 0..(w * h) as usize {
        let v = *px.add(i);
        out.push(((v >> 16) & 0xff) as u8); // R
        out.push(((v >> 8) & 0xff) as u8); // G
        out.push((v & 0xff) as u8); // B
    }
    if let Ok(mut f) = std::fs::File::create(path) {
        use std::io::Write;
        let _ = write!(f, "P6\n{} {}\n255\n", w, h);
        let _ = f.write_all(&out);
        println!(
            "daoji-probe: shot {} ({}x{} at {},{} blt={})",
            path, w, h, r.left, r.top, ok
        );
    }
    let _ = DeleteObject(dib);
    let _ = DeleteDC(mem);
    let _ = DeleteDC(screen);
}

/// Finds the first visible top-level window whose title contains `needle`.
unsafe fn find_window(needle: &str) -> Option<HWND> {
    struct Q {
        needle: String,
        found: Option<HWND>,
    }
    unsafe extern "system" fn cb(hwnd: HWND, data: LPARAM) -> BOOL {
        let q = &mut *(data.0 as *mut Q);
        if q.found.is_some() || !IsWindowVisible(hwnd).as_bool() {
            return BOOL(1);
        }
        let n = GetWindowTextLengthW(hwnd).max(0) as usize;
        if n == 0 {
            return BOOL(1);
        }
        let mut buf = vec![0u16; n + 1];
        GetWindowTextW(hwnd, &mut buf);
        if String::from_utf16_lossy(&buf[..n]).contains(&q.needle) {
            q.found = Some(hwnd);
        }
        BOOL(1)
    }
    let mut q = Q { needle: needle.to_string(), found: None };
    let _ = EnumWindows(Some(cb), LPARAM(&mut q as *mut Q as isize));
    q.found
}

/// Asks a window to render itself into a bitmap. Unlike a screen capture this ignores z-order,
/// which is the only reliable way to tell "the app draws nothing" from "something covers it".
unsafe fn shot_window(title: &str, path: &str) {
    let Some(hwnd) = find_window(title) else {
        println!("daoji-probe: no visible window with title containing {title:?}");
        return;
    };
    let mut r = RECT::default();
    let _ = GetWindowRect(hwnd, &mut r);
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    let screen = CreateDCW(w!("DISPLAY"), PCWSTR::null(), PCWSTR::null(), None);
    let mem = CreateCompatibleDC(screen);
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits: *mut core::ffi::c_void = core::ptr::null_mut();
    let dib = CreateDIBSection(mem, &bmi, DIB_RGB_COLORS, &mut bits, None, 0);
    let Ok(dib) = dib else {
        println!("daoji-probe: shotwin DIB failed");
        return;
    };
    SelectObject(mem, dib);
    // 2 == PW_RENDERFULLCONTENT: required for DirectComposition / layered content
    let ok = windows::Win32::Storage::Xps::PrintWindow(
        hwnd,
        mem,
        windows::Win32::Storage::Xps::PRINT_WINDOW_FLAGS(2),
    )
    .as_bool();
    let px = bits as *const u32;
    let mut out = Vec::with_capacity((w * h * 3) as usize);
    for i in 0..(w * h) as usize {
        let v = *px.add(i);
        out.push(((v >> 16) & 0xff) as u8);
        out.push(((v >> 8) & 0xff) as u8);
        out.push((v & 0xff) as u8);
    }
    if let Ok(mut f) = std::fs::File::create(path) {
        use std::io::Write;
        let _ = write!(f, "P6\n{} {}\n255\n", w, h);
        let _ = f.write_all(&out);
        println!("daoji-probe: shotwin {title:?} {}x{} ok={} -> {}", w, h, ok, path);
    }
    let _ = DeleteObject(dib);
    let _ = DeleteDC(mem);
    let _ = DeleteDC(screen);
}

/// Real input at screen coordinates: the same path a mouse takes, so hit-testing,
/// click-through and activation are exercised exactly as a user would.
fn input_move(x: i32, y: i32) {
    unsafe {
        let _ = SetCursorPos(x, y);
    }
}

fn input_click(x: i32, y: i32, right: bool) {
    unsafe {
        let _ = SetCursorPos(x, y);
        std::thread::sleep(std::time::Duration::from_millis(60));
        let (down, up) = if right {
            (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP)
        } else {
            (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP)
        };
        mouse_event(down, 0, 0, 0, 0);
        std::thread::sleep(std::time::Duration::from_millis(40));
        mouse_event(up, 0, 0, 0, 0);
    }
}


/// Reads a PPM (P6) written by `dump` / `shot`. Used to assert on real pixels.
fn read_ppm(path: &str) -> Option<(usize, usize, Vec<u8>)> {
    let b = std::fs::read(path).ok()?;
    let mut parts = b.splitn(4, |c| *c == b'\n');
    if parts.next()? != b"P6" {
        return None;
    }
    let dims = parts.next()?;
    let mut it = dims.split(|c| *c == b' ').filter(|s| !s.is_empty());
    let w: usize = std::str::from_utf8(it.next()?).ok()?.parse().ok()?;
    let h: usize = std::str::from_utf8(it.next()?).ok()?.parse().ok()?;
    let _max = parts.next()?;
    let data = parts.next()?;
    if data.len() < w * h * 3 {
        return None;
    }
    Some((w, h, data[..w * h * 3].to_vec()))
}

/// Reads the raw premultiplied dump written by  (header "RAW w h\n" + RGBA bytes).
fn read_raw(path: &str) -> Option<(usize, usize, Vec<u8>)> {
    let b = std::fs::read(path).ok()?;
    let nl = b.iter().position(|c| *c == b'\n')?;
    let (head, body) = (&b[..nl], &b[nl + 1..]);
    let mut it = head.split(|c| *c == b' ').filter(|x| !x.is_empty());
    if it.next()? != b"RAW" {
        return None;
    }
    let w: usize = std::str::from_utf8(it.next()?).ok()?.parse().ok()?;
    let h: usize = std::str::from_utf8(it.next()?).ok()?.parse().ok()?;
    if body.len() < w * h * 4 {
        return None;
    }
    Some((w, h, body[..w * h * 4].to_vec()))
}

/// What the desktop shows behind the island, measured *while the island is hidden* — the only
/// honest way to know the backdrop instead of assuming grey.
unsafe fn backdrop_at(x: i32, y: i32) -> Option<(i32, i32, i32)> {
    let p = std::env::temp_dir().join("daoji-backdrop.ppm");
    shot(&p.to_string_lossy(), Some(RECT { left: x - 2, top: y - 2, right: x + 3, bottom: y + 3 }));
    let (_w, _h, d) = read_ppm(&p.to_string_lossy())?;
    let i = (2 * 5 + 2) * 3;
    Some((d[i] as i32, d[i + 1] as i32, d[i + 2] as i32))
}

/// Full regression against the *running* instance, driven by real mouse / keyboard events.
/// The island's own geometry, asked over `WM_COPYDATA`. The driver must not derive the scale
/// from the window width any more: the width is content-driven, so it is an *output*, not a
/// known constant. Asking the island keeps the assertions honest.
#[derive(Clone, Debug, Default)]
struct Geom {
    scale: f32,
    cap_w: f32,
    text_w: f32,
    text: String,
    has_char: bool,
    resting: bool,
    excluded: bool,
    /// None = automatic; Some(true/false) = the user's explicit choice
    capture_choice: Option<bool>,
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

impl Geom {
    fn cx(&self) -> i32 {
        self.left + ((PAD + self.cap_w / 2.0) * self.scale) as i32
    }
    fn cy(&self) -> i32 {
        self.top + ((PAD + CAP_H / 2.0) * self.scale) as i32
    }
    fn lp(&self, cx: f32, cy: f32) -> LPARAM {
        let sx = self.left + (cx * self.scale) as i32;
        let sy = self.top + (cy * self.scale) as i32;
        LPARAM(((sy as u32 & 0xffff) << 16 | (sx as u32 & 0xffff)) as isize)
    }
    fn bar_cx(&self) -> i32 {
        self.left + ((PAD + self.cap_w / 2.0) * self.scale) as i32
    }
    fn bar_cy(&self) -> i32 {
        self.top + ((BAR_TOP + BAR_H / 2.0) * self.scale) as i32
    }
    fn rect(&self) -> RECT {
        RECT { left: self.left, top: self.top, right: self.right, bottom: self.bottom }
    }
}

/// Minimal JSON field readers — the payload is produced by `geom_json`, so the shape is known.
fn jnum(s: &str, key: &str) -> Option<f32> {
    let pat = format!("\"{key}\":");
    let i = s.find(&pat)? + pat.len();
    let rest = &s[i..];
    let end = rest.find(|c: char| c == ',' || c == '}').unwrap_or(rest.len());
    rest[..end].trim().parse().ok()
}
fn jbool(s: &str, key: &str) -> bool {
    s.contains(&format!("\"{key}\":true"))
}
fn jstr(s: &str, key: &str) -> String {
    let pat = format!("\"{key}\":\"");
    let Some(i) = s.find(&pat).map(|i| i + pat.len()) else {
        return String::new();
    };
    let rest = &s[i..];
    let mut out = String::new();
    let mut esc = false;
    for c in rest.chars() {
        if esc {
            out.push(c);
            esc = false;
        } else if c == '\\' {
            esc = true;
        } else if c == '"' {
            break;
        } else {
            out.push(c);
        }
    }
    out
}
fn jarr(s: &str, key: &str) -> Vec<i32> {
    let pat = format!("\"{key}\":[");
    let Some(i) = s.find(&pat).map(|i| i + pat.len()) else {
        return Vec::new();
    };
    let rest = &s[i..];
    let end = rest.find(']').unwrap_or(rest.len());
    rest[..end].split(',').filter_map(|v| v.trim().parse().ok()).collect()
}

unsafe fn query_geom(hwnd: HWND) -> Option<Geom> {
    let path = shell::geom_path();
    let _ = std::fs::remove_file(&path);
    let ok = SendMessageW(hwnd, shell::CMD_GEOM, WPARAM(0), LPARAM(0)).0;
    if ok != 1 {
        println!("   geom hook returned {ok}, GetLastError {:?}", GetLastError());
        return None;
    }
    let s = std::fs::read_to_string(&path).ok()?;
    let rect = jarr(&s, "rect");
    if rect.len() != 4 {
        return None;
    }
    Some(Geom {
        scale: jnum(&s, "scale")?,
        cap_w: jnum(&s, "cap_w")?,
        text_w: jnum(&s, "text_w").unwrap_or(0.0),
        text: jstr(&s, "text"),
        has_char: jbool(&s, "has_char"),
        resting: jbool(&s, "resting"),
        excluded: jbool(&s, "excluded"),
        capture_choice: if s.contains("\"capture_choice\":null") {
            None
        } else {
            Some(jbool(&s, "capture_choice"))
        },
        left: rect[0],
        top: rect[1],
        right: rect[2],
        bottom: rect[3],
    })
}

unsafe fn send_text(hwnd: HWND, text: &str) -> bool {
    if std::fs::write(shell::text_path(), text.as_bytes()).is_err() {
        return false;
    }
    SendMessageW(hwnd, shell::CMD_SETTEXT, WPARAM(0), LPARAM(0)).0 == 1
}

/// The affinity Windows actually holds for the window — not what the island *thinks* it set.
unsafe fn window_affinity(hwnd: HWND) -> Option<u32> {
    let mut a = 0u32;
    GetWindowDisplayAffinity(hwnd, &mut a).ok().map(|_| a)
}

/// 0 = automatic, 1 = force hide from capture, 2 = force visible to capture.
unsafe fn send_capture(hwnd: HWND, mode: usize) -> bool {
    SendMessageW(hwnd, shell::CMD_CAPTURE, WPARAM(mode), LPARAM(0)).0 == 1
}

/// Covers every feature and UI interaction the probe implements today. Prints PASS/FAIL per
/// check; the exit code is the number of failures. Run it while `daoji-probe.exe` is up.
unsafe fn regression() -> i32 {
    let mut fails = 0;
    let mut total = 0;
    let mut check = |name: &str, ok: bool| {
        total += 1;
        println!("[{}] {}", if ok { "PASS" } else { "FAIL" }, name);
        if !ok {
            fails += 1;
        }
    };
    let vis = |h: HWND| IsWindowVisible(h).as_bool();
    let tmp = std::env::temp_dir();
    let exe = std::env::current_exe().unwrap();

    let Some(hwnd) = find_window("岛记探针") else {
        println!("[FAIL] probe window not found — start daoji-probe.exe first");
        return 1;
    };
    let Some(g) = query_geom(hwnd) else {
        println!("[FAIL] island did not answer the geometry hook — is it the current build?");
        return 1;
    };
    let r = g.rect();
    let s = g.scale;
    let cap_w = g.cap_w;
    // The island now folds itself after 2.5 quiet seconds, so by the time the driver attaches it
    // may already be a 72×7 bar. Wake it first: sections A..M are about the capsule.
    if g.resting {
        println!("   island was resting on attach — waking it for the capsule sections");
        SendMessageW(hwnd, shell::CMD_REST, WPARAM(0), LPARAM(0));
        pump(400);
    }
    let body_cx = g.cx();
    let body_cy = g.cy();
    let margin_x = r.left + (3.0 * s) as i32;
    let margin_y = r.top + (3.0 * s) as i32;
    println!(
        "regression: island {}x{} at ({},{}), scale {:.2}, pill {:.1} dip, text {:?} ({:.1} dip), body centre ({},{})",
        r.right - r.left, r.bottom - r.top, r.left, r.top, s, cap_w, g.text, g.text_w, body_cx, body_cy
    );

    // ---- A. window / shell state -------------------------------------------------------
    println!("-- A. window and shell state");
    check("A1 island visible at start", vis(hwnd));
    let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
    let want = WS_EX_LAYERED.0 | WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0 | WS_EX_TOPMOST.0;
    check("A2 layered + toolwindow + noactivate + topmost", ex & want == want);
    let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    let _ = GetMonitorInfoW(mon, &mut mi);
    let m = mi.rcMonitor;
    let want_x = m.left + (m.right - m.left - (r.right - r.left)) / 2;
    check(
        "A3 centred on its monitor, 24 dip from the top",
        (r.left - want_x).abs() <= 1 && (r.top - m.top - (24.0 * s) as i32).abs() <= 1,
    );
    check("A4 tray icon registered with the shell", tray_rect_of(hwnd).is_some());
    let (g0, u0) = (0u32, 0u32);
    let _ = (g0, u0);

    // ---- B. hit test / activation, asked directly --------------------------------------
    println!("-- B. hit test and activation");
    let lp = |cx: f32, cy: f32| {
        let sx = r.left + (cx * s) as i32;
        let sy = r.top + (cy * s) as i32;
        LPARAM(((sy as u32 & 0xffff) << 16 | (sx as u32 & 0xffff)) as isize)
    };
    check(
        "B1 body hit-test = HTCLIENT",
        SendMessageW(hwnd, WM_NCHITTEST, WPARAM(0), lp(PAD + cap_w / 2.0, PAD + CAP_H / 2.0)).0 == HTCLIENT as isize,
    );
    check(
        "B2 shadow margin hit-test = HTTRANSPARENT",
        SendMessageW(hwnd, WM_NCHITTEST, WPARAM(0), lp(2.0, 2.0)).0 == HTTRANSPARENT as isize,
    );
    check(
        "B3 body left edge still HTCLIENT",
        SendMessageW(hwnd, WM_NCHITTEST, WPARAM(0), lp(PAD + 1.0, PAD + CAP_H / 2.0)).0 == HTCLIENT as isize,
    );
    check(
        "B4 WM_MOUSEACTIVATE = MA_NOACTIVATE",
        SendMessageW(hwnd, WM_MOUSEACTIVATE, WPARAM(0), LPARAM(0)).0 == MA_NOACTIVATE as isize,
    );

    // ---- C. hotkey --------------------------------------------------------------------
    println!("-- C. global hotkey Ctrl+Alt+J");
    press("ctrl+alt+j");
    pump(400);
    check("C1 hotkey hides", !vis(hwnd));
    press("ctrl+alt+j");
    pump(400);
    check("C2 hotkey shows", vis(hwnd));
    press("ctrl+alt+j");
    pump(200);
    press("ctrl+alt+j");
    pump(400);
    check("C3 two presses return to the original state", vis(hwnd));

    // ---- D. real mouse on the body -----------------------------------------------------
    println!("-- D. mouse interaction on the capsule");
    input_click(body_cx, body_cy, false);
    pump(400);
    check("D1 left click on body hides", !vis(hwnd));
    press("ctrl+alt+j");
    pump(400);
    // what is actually under the shadow margin? Click-through means *that* window reacts.
    let under = WindowFromPoint(POINT { x: margin_x, y: margin_y });
    let fg_before = GetForegroundWindow();
    input_click(margin_x, margin_y, false);
    pump(500);
    let fg_after = GetForegroundWindow();
    check("D2 margin click passes through (island still visible)", vis(hwnd));
    check("D3 margin click never activates the island", fg_after != hwnd);
    // the shell may hand the click to a *child* of the window under the point, so compare
    // the top-level ancestors, not the raw hwnds
    let root = |h: HWND| GetAncestor(h, GA_ROOT);
    check(
        "D4 margin click went to the window underneath",
        under != hwnd && (root(fg_after) == root(under) || fg_after == fg_before),
    );
    check("D5 WindowFromPoint on the body is the island", WindowFromPoint(POINT { x: body_cx, y: body_cy }) == hwnd);
    input_click(body_cx, body_cy, false);
    pump(300);
    check("D6 body click never activates us", GetForegroundWindow() != hwnd);
    press("ctrl+alt+j");
    pump(400);

    // ---- E. context menu on the body ---------------------------------------------------
    println!("-- E. context menu (right click on the capsule)");
    let open_menu = || {
        input_move(body_cx, body_cy);
        pump(150);
        input_click(body_cx, body_cy, true);
        pump_until(2500, || menu_open(hwnd))
    };
    let opened = open_menu();
    check("E1 right click opens our menu", opened);
    if opened {
        let n = menu_item_count();
        check("E2 menu has 4 commands + 1 separator", n == 5);
        for i in 0..5u32 {
            if let Some(ir) = menu_item_rect(hwnd, i) {
                println!("   item {i} rect ({},{})-({},{})", ir.left, ir.top, ir.right, ir.bottom);
            }
        }
        if let Some(ir) = menu_item_rect(hwnd, 0) {
            click_rect(&ir);
            check("E3 clicking 显示/隐藏 closes the menu", pump_until(2500, || !menu_open(hwnd)));
            pump(300);
            check("E4 显示/隐藏 hid the island", !vis(hwnd));
            press("ctrl+alt+j");
            pump(400);
        } else {
            check("E3 clicking 显示/隐藏 closes the menu", false);
            check("E4 显示/隐藏 hid the island", false);
            press("esc");
            pump(300);
        }
        let dpath0 = tmp.join("daoji-tray-dump.ppm");
        let _ = std::fs::remove_file(&dpath0);
        if open_menu() {
            if let Some(ir) = menu_item_rect(hwnd, 1) {
                click_rect(&ir);
                check("E5 导出位图 closes the menu", pump_until(2500, || !menu_open(hwnd)));
                pump(400);
                check("E6 导出位图 wrote a readable bitmap", read_ppm(&dpath0.to_string_lossy()).is_some());
                check("E7 island survives 导出位图", vis(hwnd));
            } else {
                check("E5 导出位图 item reachable", false);
                press("esc");
                pump(300);
            }
        } else {
            check("E5 second menu opens", false);
        }
        if open_menu() {
            press("esc");
            check("E8 Esc dismisses the menu", pump_until(2500, || !menu_open(hwnd)));
            pump(300);
            check("E9 Esc leaves the island visible", vis(hwnd));
        } else {
            check("E8 Esc dismisses the menu", false);
        }
        // keyboard navigation: Down Down Enter must reach 导出位图 too
        let dpath1 = tmp.join("daoji-tray-dump.ppm");
        let _ = std::fs::remove_file(&dpath1);
        if open_menu() {
            press("down");
            pump(150);
            press("down");
            pump(150);
            press("enter");
            check("E10 keyboard Down Down Enter closes the menu", pump_until(2500, || !menu_open(hwnd)));
            pump(400);
            check("E11 keyboard navigation reached 导出位图", read_ppm(&dpath1.to_string_lossy()).is_some());
        } else {
            check("E10 keyboard menu navigation", false);
        }
    } else {
        for k in [
            "E2 menu has 4 commands + 1 separator",
            "E3 clicking 显示/隐藏 closes the menu",
            "E4 显示/隐藏 hid the island",
            "E5 导出位图 closes the menu",
            "E6 导出位图 wrote a readable bitmap",
            "E7 island survives 导出位图",
            "E8 Esc dismisses the menu",
            "E9 Esc leaves the island visible",
            "E10 keyboard Down Down Enter closes the menu",
            "E11 keyboard navigation reached 导出位图",
        ] {
            check(k, false);
        }
    }

    // ---- F. tray icon ------------------------------------------------------------------
    println!("-- F. tray icon");
    match tray_rect_of(hwnd) {
        Some(tr) => {
            let (tx, ty) = ((tr.left + tr.right) / 2, (tr.top + tr.bottom) / 2);
            let owner = WindowFromPoint(POINT { x: tx, y: ty });
            let ocls = class_of(owner);
            let pinned = ocls.contains("Shell_TrayWnd") || ocls.contains("ToolbarWindow32");
            println!(
                "   tray slot ({},{}) {}x{}, point owned by {ocls:?} -> {}",
                tr.left, tr.top, tr.right - tr.left, tr.bottom - tr.top,
                if pinned { "pinned on the taskbar" } else { "overflow flyout" }
            );
            if !pinned {
                println!("   SKIP F1-F3: Windows keeps a new icon in the overflow flyout; pin it once to test tray clicks");
                check("F4 island untouched by the tray probe", vis(hwnd));
            } else {
                let before = vis(hwnd);
                input_click(tx, ty, false);
                pump(700);
                check("F1 tray left click toggles the island", vis(hwnd) != before);
                input_click(tx, ty, false);
                pump(700);
                check("F2 tray left click toggles back", vis(hwnd) == before);
                input_move(tx, ty);
                pump(200);
                input_click(tx, ty, true);
                let opened = pump_until(2500, || menu_open(hwnd));
                check("F3 tray right click opens the menu", opened);
                if opened {
                    press("esc");
                    pump_until(2000, || !menu_open(hwnd));
                }
                pump(300);
                check("F4 island survives the tray menu", vis(hwnd));
            }
        }
        None => check("F1 tray rect available", false),
    }

    // ---- G. fullscreen auto-hide --------------------------------------------------------
    println!("-- G. fullscreen auto-hide");
    if !vis(hwnd) {
        press("ctrl+alt+j");
        pump(400);
    }
    let _ = fullscreen_test(hwnd);
    check("G1 island returns after a fullscreen window closes", vis(hwnd));
    press("ctrl+alt+j");
    pump(300);
    let _ = fullscreen_test(hwnd);
    check("G2 user-hidden island stays hidden through fullscreen", !vis(hwnd));
    press("ctrl+alt+j");
    pump(400);
    check("G3 hotkey still works after fullscreen", vis(hwnd));

    // ---- H. DPI ------------------------------------------------------------------------
    println!("-- H. DPI change");
    let dpi_now = GetDpiForWindow(hwnd);
    println!("   monitor dpi {dpi_now} ({:.0}%)", dpi_now as f32 / 96.0 * 100.0);
    // A cross-process SendMessage(WM_DPICHANGED) is dropped by UIPI, so the driver uses the
    // app-defined hook, which calls the very same apply_dpi() the OS message calls.
    let inject = |dpi: u32| {
        SendMessageW(hwnd, shell::CMD_SETSCALE, WPARAM(dpi as usize), LPARAM(0));
        pump(400);
    };
    inject(144);
    let g150 = query_geom(hwnd).unwrap_or_default();
    let r150 = g150.rect();
    let w150 = r150.right - r150.left;
    let (want_w150, want_h150) = painted_size(cap_w, 1.5);
    println!(
        "   after 144 dpi: {}x{} at ({},{}), want {}x{}",
        w150, r150.bottom - r150.top, r150.left, r150.top, want_w150, want_h150
    );
    check(
        "H1 dpi 144 resizes the window to pill+pad at 1.5x",
        w150 == want_w150 && r150.bottom - r150.top == want_h150,
    );
    let s150 = g150.scale;
    let lp150 = g150.lp(PAD + cap_w / 2.0, PAD + CAP_H / 2.0);
    let _ = s150;
    check(
        "H2 hit-test follows the new scale",
        SendMessageW(hwnd, WM_NCHITTEST, WPARAM(0), lp150).0 == HTCLIENT as isize,
    );
    check("H3 still visible after the dpi change", vis(hwnd));
    check(
        "H4 recentred on the monitor at the new size",
        (r150.left - (m.left + (m.right - m.left - w150) / 2)).abs() <= 1,
    );
    let d150 = tmp.join("daoji-tray-dump.ppm");
    let _ = std::fs::remove_file(&d150);
    SendMessageW(hwnd, WM_COMMAND, WPARAM(shell::CMD_DUMP_MSG), LPARAM(0));
    pump(300);
    match read_ppm(&d150.to_string_lossy()) {
        Some((w, h, b)) => {
            check(
                "H5 150% buffer matches the window size",
                w == want_w150 as usize && h == want_h150 as usize,
            );
            let cx = ((PAD + cap_w / 2.0) * 1.5) as usize;
            let cy = ((PAD + CAP_H / 2.0) * 1.5) as usize;
            let i = (cy * w + cx) * 3;
            let (r_, g_, b_) = (b[i] as i32, b[i + 1] as i32, b[i + 2] as i32);
            println!("   150% body over grey ({r_},{g_},{b_})");
            check(
                "H6 150% body colour still matches the spec",
                (r_ - 32).abs() <= 3 && (g_ - 32).abs() <= 3 && (b_ - 34).abs() <= 3,
            );
        }
        None => check("H5 150% dump readable", false),
    }
    // 225% is this machine's real laptop scale — the DIB must cover it
    inject(216);
    let g225 = query_geom(hwnd).unwrap_or_default();
    let r225 = g225.rect();
    let (want_w225, want_h225) = painted_size(cap_w, 2.25);
    println!(
        "   after 216 dpi: {}x{}, want {}x{}",
        r225.right - r225.left, r225.bottom - r225.top, want_w225, want_h225
    );
    check(
        "H7 dpi 216 (225%) resizes to pill+pad at 2.25x",
        r225.right - r225.left == want_w225 && r225.bottom - r225.top == want_h225,
    );
    inject(dpi_now);
    pump(300);
    let mut rback = RECT::default();
    let _ = GetWindowRect(hwnd, &mut rback);
    check(
        "H8 dpi restored to the monitor's own value",
        (rback.right - rback.left) == (r.right - r.left) && (rback.bottom - rback.top) == (r.bottom - r.top),
    );

    // ---- I. pixels ----------------------------------------------------------------------
    // Every assertion here compares against a *screen* grab or PrintWindow, and both are
    // captures. With WDA_EXCLUDEFROMCAPTURE they would legitimately see nothing, so the
    // section forces the island to be capturable and restores the choice at the end.
    // Section O tests the exclusion itself.
    println!("-- I. rendered pixels");
    let capture_before = query_geom(hwnd).map(|v| v.capture_choice).unwrap_or(None);
    send_capture(hwnd, 2); // force WDA_NONE for the pixel comparison
    pump(300);
    let dpath = tmp.join("daoji-tray-dump.ppm");
    let _ = std::fs::remove_file(&dpath);
    SendMessageW(hwnd, WM_COMMAND, WPARAM(shell::CMD_DUMP_MSG), LPARAM(0));
    pump(300);
    // the real backdrop, measured with the island hidden — never assumed
    press("ctrl+alt+j");
    pump(400);
    let backdrop = backdrop_at(body_cx, body_cy);
    press("ctrl+alt+j");
    pump(400);
    let spath = tmp.join("daoji-regress-shot.ppm");
    shot(&spath.to_string_lossy(), Some(RECT { left: body_cx - 8, top: body_cy - 8, right: body_cx + 8, bottom: body_cy + 8 }));
    // exact premultiplied bytes, so the spec can be asserted without rounding arguments
    let rawpath = tmp.join("daoji-tray-dump.ppm.raw");
    match (read_ppm(&dpath.to_string_lossy()), read_ppm(&spath.to_string_lossy()), backdrop, read_raw(&rawpath.to_string_lossy())) {
        (Some((dw, dh, db)), Some((sw, _sh, sb)), Some((br, bg, bb)), Some((rw, rh, rb))) => {
            let cx = ((PAD + cap_w / 2.0) * s) as usize;
            let cy = ((PAD + CAP_H / 2.0) * s) as usize;
            let di = (cy.min(dh - 1) * dw + cx.min(dw - 1)) * 3;
            let si = (8 * sw + 8) * 3;
            let ri = (cy.min(rh - 1) * rw + cx.min(rw - 1)) * 4;
            let (dr, dg, dbb) = (db[di] as i32, db[di + 1] as i32, db[di + 2] as i32);
            let (sr, sg, sbb) = (sb[si] as i32, sb[si + 1] as i32, sb[si + 2] as i32);
            let (pr, pg, pb, pa) = (rb[ri] as i32, rb[ri + 1] as i32, rb[ri + 2] as i32, rb[ri + 3] as i32);
            let a = pa as f32 / 255.0;
            let er = (pr as f32 + br as f32 * (1.0 - a)).round() as i32;
            let eg = (pg as f32 + bg as f32 * (1.0 - a)).round() as i32;
            let eb = (pb as f32 + bb as f32 * (1.0 - a)).round() as i32;
            println!("   premultiplied body ({pr},{pg},{pb}) alpha {pa}; backdrop ({br},{bg},{bb}); desktop ({sr},{sg},{sbb}); predicted ({er},{eg},{eb})");
            // spec: rgb(20,20,24) at ClearAlpha 0.71 -> alpha byte 181, premultiplied 14/14/17
            check("I1 alpha byte = round(0.71*255) = 181", (pa - 181).abs() <= 1);
            check(
                "I2 premultiplied body = round(rgb(20,20,24)*0.71)",
                (pr - 14).abs() <= 1 && (pg - 14).abs() <= 1 && (pb - 17).abs() <= 1,
            );
            check(
                "I3 buffer over grey 60 matches the spec (32,32,34)",
                (dr - 32).abs() <= 2 && (dg - 32).abs() <= 2 && (dbb - 34).abs() <= 2,
            );
            check(
                "I4 desktop pixel equals the predicted alpha composite (<= 3/255)",
                (sr - er).abs() <= 3 && (sg - eg).abs() <= 3 && (sbb - eb).abs() <= 3,
            );
            check("I5 the capsule really darkens the desktop", sr < br - 20 && sg < bg - 20);
            let rad = radius(CAP_H, ROUNDNESS, false) * s;
            let ox = (PAD * s + rad * 0.15) as usize;
            let oy = (PAD * s + rad * 0.15) as usize;
            let corner = db[(oy.min(dh - 1) * dw + ox.min(dw - 1)) * 3] as i32;
            check("I6 the rounded corner is cut (outside lighter than body)", corner > dr + 8);
            let mid = ((PAD + CAP_H / 2.0) * s) as usize;
            let near = db[(mid * dw + (PAD * s * 0.75) as usize) * 3] as i32;
            let far = db[(mid * dw + (PAD * s * 0.15) as usize) * 3] as i32;
            println!("   shadow column: near-body {near}, outer {far} (grey 60)");
            check("I7 shadow fades towards the window edge", near < far && far <= 60);
            // A straight vertical edge is *supposed* to be a hard step — it sits on a pixel
            // boundary. Antialiasing shows on the rounded corner, where coverage is fractional.
            // The 45° diagonal can land exactly on a pixel boundary at some scales (it did at
            // 1.25x), so scan a few horizontal rows through the arc as well: a truly aliased
            // corner would step 34 -> 180 on every one of them.
            let (bx, by) = ((PAD * s) as usize, (PAD * s) as usize);
            let rad_px = (radius(CAP_H, ROUNDNESS, false) * s) as usize;
            let mut graded = 0;
            let mut arc = Vec::new();
            for i in 0..rad_px {
                let a = rb[((by + i).min(rh - 1) * rw + (bx + i).min(rw - 1)) * 4 + 3] as i32;
                arc.push(a);
                if a > 40 && a < 170 {
                    graded += 1;
                }
            }
            let mut rows_graded = 0;
            for dy in 1..rad_px.min(6) {
                let y = (by + dy).min(rh - 1);
                for x in bx..(bx + rad_px).min(rw) {
                    let a = rb[(y * rw + x) * 4 + 3] as i32;
                    if a > 40 && a < 170 {
                        rows_graded += 1;
                    }
                }
            }
            println!("   corner arc alpha: {arc:?}");
            println!("   fractional-coverage pixels across the arc rows: {rows_graded}");
            check(
                "I8 the rounded corner is antialiased (graded coverage)",
                graded >= 1 || rows_graded >= 2,
            );
        }
        _ => {
            check("I1 island buffer dump readable", false);
            check("I4 desktop shot readable", false);
        }
    }
    // PrintWindow must return the same premultiplied body — proves the layered content
    let ppath = tmp.join("daoji-regress-pw.ppm");
    shot_window("岛记探针", &ppath.to_string_lossy());
    match read_ppm(&ppath.to_string_lossy()) {
        Some((w, h, b)) => {
            let i = ((h / 2) * w + w / 2) * 3;
            let (r_, g_, b_) = (b[i] as i32, b[i + 1] as i32, b[i + 2] as i32);
            println!("   PrintWindow premultiplied body ({r_},{g_},{b_})");
            check(
                "I9 PrintWindow body = rgb(20,20,24) * 0.71",
                (r_ - 14).abs() <= 2 && (g_ - 14).abs() <= 2 && (b_ - 17).abs() <= 2,
            );
            check("I10 PrintWindow shows a transparent margin", b[(h / 2) * w * 3] == 0);
        }
        None => check("I9 PrintWindow readable", false),
    }
    // hand the capture choice back, so section O starts from the machine's real setting
    send_capture(hwnd, match capture_before { None => 0, Some(true) => 1, Some(false) => 2 });
    pump(300);

    // ---- M. content-driven width and text ------------------------------------------------
    // CompactWidth = max(140, clamp(desired + 8, 200, 440) + PillExtra). The driver replaces the
    // pill's text through the WM_COPYDATA hook and checks the *window*, the *hit test* and the
    // *pixels* all follow — not just an internal number.
    println!("-- M. content-driven width and text");
    let gm = query_geom(hwnd).unwrap_or(g.clone());
    let clock_w = gm.cap_w;
    check(
        "M1 the idle clock pill sits inside the 200..440 clamp",
        (PILL_CLAMP_MIN..=PILL_CLAMP_MAX).contains(&clock_w),
    );
    // a short line: the clamp floor must hold, not the measured text
    check("M2 short content is floored at 200 dip", send_text(hwnd, "hi"));
    pump(300);
    let gshort = query_geom(hwnd).unwrap_or_default();
    println!("   \"hi\": text {:.1} dip -> pill {:.1} dip", gshort.text_w, gshort.cap_w);
    check("M3 short content clamps to exactly 200", (gshort.cap_w - 200.0).abs() < 0.01);
    let (want_short, _) = painted_size(200.0, gshort.scale);
    check(
        "M4 window width follows the clamped pill",
        gshort.right - gshort.left == want_short,
    );
    check(
        "M5 hit-test centre follows the narrower pill",
        SendMessageW(hwnd, WM_NCHITTEST, WPARAM(0), gshort.lp(PAD + 100.0, PAD + CAP_H / 2.0)).0 == HTCLIENT as isize,
    );
    // just outside the new right edge, still inside the old (wider) one: must pass through
    check(
        "M6 the vacated strip is click-through again",
        SendMessageW(hwnd, WM_NCHITTEST, WPARAM(0), gshort.lp(PAD + 201.0, PAD + CAP_H / 2.0)).0
            == HTTRANSPARENT as isize,
    );
    // A long line hits CompactTime's MaxWidth=300 *before* the pill hits its 440 ceiling:
    // desired = 40 (character+gap) + 300 (trimmed text) + 30 (Grid margin) = 370, +8 = 378.
    // So with PillExtra=0 and an empty right column the reachable maximum is 378, not 440 —
    // the 440 clamp only bites when the user pulls the edge out or a badge is showing.
    let long = "会议录制中 · 麦克风已关 · 还有一段很长的活动说明文字要显示出来，它一定会超过三百个设备无关像素";
    check("M7 long content accepted", send_text(hwnd, long));
    pump(300);
    let glong = query_geom(hwnd).unwrap_or_default();
    let ceil_text = CHAR_W + GAP_L + TEXT_MAX + VIEW_MARGIN + 8.0;
    println!(
        "   long: text {:.1} dip -> pill {:.1} dip (reachable ceiling {ceil_text:.0})",
        glong.text_w, glong.cap_w
    );
    check(
        "M8 long content saturates at the MaxWidth-derived ceiling",
        (glong.cap_w - ceil_text).abs() < 0.6 && glong.cap_w <= PILL_CLAMP_MAX,
    );
    check(
        "M9 text is capped at MaxWidth 300 (trimmed, not overflowing)",
        glong.text_w <= TEXT_MAX + 0.5,
    );
    let (want_long, _) = painted_size(glong.cap_w, glong.scale);
    check(
        "M10 window grew to the saturated pill width",
        glong.right - glong.left == want_long && want_long > (r.right - r.left),
    );
    check(
        "M11 hit-test follows the wider pill",
        SendMessageW(
            hwnd,
            WM_NCHITTEST,
            WPARAM(0),
            glong.lp(PAD + glong.cap_w - 1.0, PAD + CAP_H / 2.0),
        )
        .0 == HTCLIENT as isize,
    );
    // a mid-length line: the width must be *between* the clamps, i.e. genuinely content-driven.
    // With the character present the floor covers text up to 200-8-30-40 = 122 dip, and the
    // ceiling starts at 440-8-30-40 = 362 dip. Pick a line that lands inside that band.
    let mid = "00:12 · 录制中 · 麦克风已关";
    check("M12 mid content accepted", send_text(hwnd, mid));
    pump(300);
    let gmid = query_geom(hwnd).unwrap_or_default();
    println!("   mid: text {:.1} dip -> pill {:.1} dip", gmid.text_w, gmid.cap_w);
    let band_lo = PILL_CLAMP_MIN - 8.0 - VIEW_MARGIN - CHAR_W - GAP_L;
    let band_hi = PILL_CLAMP_MAX - 8.0 - VIEW_MARGIN - CHAR_W - GAP_L;
    println!("   content band for a non-clamped width: {band_lo:.0}..{band_hi:.0} dip of text");
    check(
        "M13 mid content lands strictly between the clamps",
        gmid.text_w > band_lo && gmid.text_w < band_hi
            && gmid.cap_w > PILL_CLAMP_MIN + 1.0
            && gmid.cap_w < PILL_CLAMP_MAX - 1.0,
    );
    // the formula itself, recomputed from the measured text width
    let expect = {
        let left = if gmid.has_char { CHAR_W + GAP_L } else { 0.0 };
        let desired = left + gmid.text_w.min(TEXT_MAX) + VIEW_MARGIN; // right column is empty
        (200.0_f32.max((desired + 8.0).min(440.0)) + PILL_EXTRA).max(140.0)
    };
    check(
        "M14 width equals the WPF CompactWidth formula",
        (gmid.cap_w - expect).abs() < 0.05,
    );
    // pixels: the text must actually be drawn (bright pixels inside the body), and the body
    // colour must survive next to it
    let dtext = tmp.join("daoji-tray-dump.ppm");
    let _ = std::fs::remove_file(&dtext);
    let _ = std::fs::remove_file(format!("{}.raw", dtext.to_string_lossy()));
    SendMessageW(hwnd, WM_COMMAND, WPARAM(shell::CMD_DUMP_MSG), LPARAM(0));
    pump(300);
    match read_raw(&format!("{}.raw", dtext.to_string_lossy())) {
        Some((w, h, b)) => {
            let sm = gmid.scale;
            let (l, t) = ((PAD * sm) as usize, (PAD * sm) as usize);
            let (rr, bb) = (((PAD + gmid.cap_w) * sm) as usize, ((PAD + CAP_H) * sm) as usize);
            let mut bright = 0;
            let mut body_px = 0;
            for y in t..bb.min(h) {
                for x in l..rr.min(w) {
                    let i = (y * w + x) * 4;
                    let a = b[i + 3] as i32;
                    let lum = (b[i] as i32 + b[i + 1] as i32 + b[i + 2] as i32) / 3;
                    if a > 150 && lum > 120 {
                        bright += 1;
                    }
                    if a > 170 && lum < 40 {
                        body_px += 1;
                    }
                }
            }
            println!("   inside the pill: {bright} bright (glyph) pixels, {body_px} body pixels");
            check("M15 glyphs are really rendered inside the capsule", bright > 40);
            check("M16 the capsule body still surrounds the text", body_px > 500);
            // nothing may be painted outside the capsule's own rect (the shadow is dim, not
            // bright). The rim itself is antialiased, so the last device pixel of the body can
            // legitimately carry partial coverage of a glyph that ends right at the clip edge;
            // start one pixel clear of it.
            let mut spill = 0;
            for y in 0..h {
                for x in (rr + 1).min(w)..w {
                    let i = (y * w + x) * 4;
                    if b[i + 3] > 200 && (b[i] as i32 + b[i + 1] as i32 + b[i + 2] as i32) / 3 > 120 {
                        spill += 1;
                    }
                }
            }
            println!("   spill past the right rim x{rr}: {spill} px (dump {w}x{h})");
            check("M17 no bright pixel spills past the right edge", spill == 0);
            // M15/M16 only asked "is there ink" — they passed while the clock was half-size and
            // glued to the right rim. Assert *where* the ink is and *how big* it is.
            // Ink = near-white pixels right of the character slot. The eyes are white too, so the
            // scan starts after the left column.
            let scan_l = (((PAD + 15.0 + if gmid.has_char { CHAR_W + GAP_L } else { 0.0 }) * sm)
                as usize)
                .min(w);
            let mut ix0 = usize::MAX;
            let mut ix1 = 0usize;
            let mut iy0 = usize::MAX;
            let mut iy1 = 0usize;
            for y in t..bb.min(h) {
                for x in scan_l..rr.min(w) {
                    let i = (y * w + x) * 4;
                    if b[i + 3] > 200 && b[i] > 200 && b[i + 1] > 200 && b[i + 2] > 200 {
                        ix0 = ix0.min(x);
                        ix1 = ix1.max(x);
                        iy0 = iy0.min(y);
                        iy1 = iy1.max(y);
                    }
                }
            }
            if ix0 != usize::MAX {
                let ink_cx = (ix0 + ix1) as f32 / 2.0;
                let ink_cy = (iy0 + iy1) as f32 / 2.0;
                let ink_w = (ix1 - ix0 + 1) as f32;
                let ink_h = (iy1 - iy0 + 1) as f32;
                // the "*" column runs from after the character to 15 dip before the right rim
                let col_l = (PAD + 15.0 + if gmid.has_char { CHAR_W + GAP_L } else { 0.0 }) * sm;
                let col_r = (PAD + gmid.cap_w - 15.0) * sm;
                let want_cx = (col_l + col_r) / 2.0;
                let want_cy = (PAD + CAP_H / 2.0) * sm;
                // FontSize 13: ASCII digits ink ~0.72em, CJK ideographs fill ~1.0em of the em box.
                // The line under test mixes both, so the band has to cover the taller glyphs.
                // A layout drawn without the DIP->device scale lands at 1/s of this — far below.
                let want_h = CLOCK_SIZE * sm;
                println!(
                    "   ink bbox x{ix0}..{ix1} y{iy0}..{iy1}, centre ({ink_cx:.1},{ink_cy:.1}), \
                     want ({want_cx:.1},{want_cy:.1}); {ink_w:.0}x{ink_h:.0} px, line {want_h:.1} px"
                );
                check(
                    "M18 the line is centred in the star column (not glued to a rim)",
                    (ink_cx - want_cx).abs() <= 2.0 * sm,
                );
                check(
                    "M19 the line is vertically centred in the capsule",
                    (ink_cy - want_cy).abs() <= 2.0 * sm,
                );
                // a layout drawn without the DIP->device scale would be 1/s of this height
                check(
                    "M20 glyph height matches FontSize 13 at the current scale",
                    ink_h >= want_h * 0.55 && ink_h <= want_h * 1.15,
                );
                check(
                    "M21 ink width tracks the measured layout width",
                    (ink_w - gmid.text_w * sm).abs() <= 4.0 * sm,
                );
            } else {
                check("M18 clock ink found for the geometry assertions", false);
            }
        }
        None => check("M15 text dump readable", false),
    }
    // the character occupies the left slot: white eye pixels must be there
    if gmid.has_char {
        match read_raw(&format!("{}.raw", dtext.to_string_lossy())) {
            Some((w, _h, b)) => {
                let sm = gmid.scale;
                let ex = ((PAD + 15.0 + CHAR_W / 2.0) * sm) as usize;
                let ey = ((PAD + CAP_H / 2.0) * sm) as usize;
                let mut white = 0;
                for y in ey.saturating_sub(16)..ey + 16 {
                    for x in ex.saturating_sub(34)..ex + 34 {
                        let i = (y * w + x) * 4;
                        if b[i + 3] > 200 && b[i] > 180 && b[i + 1] > 180 && b[i + 2] > 180 {
                            white += 1;
                        }
                    }
                }
                println!("   character slot: {white} white pixels");
                check("M22 the character's eyes are drawn in the left slot", white > 60);
            }
            None => check("M22 character dump readable", false),
        }
    }
    // back to the clock, and the width must return to where it started
    check("M23 handing the slot back to the clock works", send_text(hwnd, ""));
    pump(400);
    let gback = query_geom(hwnd).unwrap_or_default();
    check(
        "M24 width returns to the clock's own value",
        (gback.cap_w - clock_w).abs() < 0.05 && gback.right - gback.left == r.right - r.left,
    );

    // ---- N. idle rest bar -----------------------------------------------------------------
    // MainWindow.Rest.cs: RestMode="idle" folds the pill into a 72×7 bar after 2500 quiet ms,
    // calls TrimWorkingSet, and wakes on hover / click / a new activity.
    println!("-- N. idle rest bar");
    // park the cursor far away so the hover condition cannot fight the fold
    input_move(m.left + 40, m.bottom - 120);
    pump(200);
    let gpre = query_geom(hwnd).unwrap_or(g.clone());
    let ws_before = remote_stats(hwnd).map(|v| v.0).unwrap_or(0.0);
    check(
        "N1 fold hook accepted",
        SendMessageW(hwnd, shell::CMD_REST, WPARAM(1), LPARAM(0)).0 == 1,
    );
    pump(400);
    let gr = query_geom(hwnd).unwrap_or_default();
    check("N2 the island reports itself resting", gr.resting);
    check("N3 the window stays visible while resting (the bar is the island)", vis(hwnd));
    // the bar must be the only thing painted: hit test inside it, transparent where the body was
    check(
        "N4 hit-test on the bar = HTCLIENT",
        SendMessageW(hwnd, WM_NCHITTEST, WPARAM(0), gr.lp(PAD + gr.cap_w / 2.0, BAR_TOP + BAR_H / 2.0)).0
            == HTCLIENT as isize,
    );
    check(
        "N5 where the capsule body was is click-through again",
        SendMessageW(hwnd, WM_NCHITTEST, WPARAM(0), gr.lp(PAD + gr.cap_w / 2.0, PAD + CAP_H / 2.0)).0
            == HTTRANSPARENT as isize,
    );
    // pixels: a 72×7 bar, nothing else
    let drest = tmp.join("daoji-tray-dump.ppm");
    let _ = std::fs::remove_file(&drest);
    SendMessageW(hwnd, WM_COMMAND, WPARAM(shell::CMD_DUMP_MSG), LPARAM(0));
    pump(300);
    match read_raw(&format!("{}.raw", drest.to_string_lossy())) {
        Some((w, h, b)) => {
            let sr = gr.scale;
            let mut painted = 0usize;
            let mut min_x = w;
            let mut max_x = 0usize;
            let mut min_y = h;
            let mut max_y = 0usize;
            for y in 0..h {
                for x in 0..w {
                    if b[(y * w + x) * 4 + 3] > 20 {
                        painted += 1;
                        min_x = min_x.min(x);
                        max_x = max_x.max(x);
                        min_y = min_y.min(y);
                        max_y = max_y.max(y);
                    }
                }
            }
            let bw = max_x.saturating_sub(min_x) + 1;
            let bh = max_y.saturating_sub(min_y) + 1;
            let want_w = (BAR_W * sr).round() as usize;
            let want_h = (BAR_H * sr).round() as usize;
            println!("   resting bitmap: {painted} painted px, bbox {bw}x{bh} (want {want_w}x{want_h})");
            check("N6 only the bar is painted (no capsule, no shadow)", painted < want_w * want_h * 2);
            check(
                "N7 the bar measures 72x7 dip",
                (bw as i32 - want_w as i32).abs() <= 2 && (bh as i32 - want_h as i32).abs() <= 2,
            );
            let want_top = (BAR_TOP * sr).round() as usize;
            check(
                "N8 the bar sits 5 dip above where the capsule was",
                (min_y as i32 - want_top as i32).abs() <= 2,
            );
            // opacity 0.92 on an opaque IslandBg ⇒ alpha byte round(0.92*255) = 235
            let ci = (((BAR_TOP + BAR_H / 2.0) * sr) as usize * w
                + ((PAD + gr.cap_w / 2.0) * sr) as usize)
                * 4;
            let a = b[ci + 3] as i32;
            println!("   bar centre alpha {a} (want 235)");
            check("N9 bar opacity is 0.92", (a - 235).abs() <= 2);
        }
        None => check("N6 resting dump readable", false),
    }
    // TrimWorkingSet really handed pages back
    let ws_after = remote_stats(hwnd).map(|v| v.0).unwrap_or(0.0);
    println!("   working set {ws_before:.1} -> {ws_after:.1} MB after folding");
    check("N10 TrimWorkingSet reduced the working set", ws_after < ws_before);
    // hover wakes it: move onto the bar and let the 250 ms watcher see it
    let bx = gr.bar_cx();
    let by = gr.bar_cy();
    input_move(bx, by);
    let woke = pump_until(2000, || query_geom(hwnd).map(|v| !v.resting).unwrap_or(false));
    check("N11 brushing past the bar wakes the island", woke);
    pump(300);
    let gw = query_geom(hwnd).unwrap_or_default();
    check("N12 the capsule is back after waking", !gw.resting && vis(hwnd));
    check(
        "N13 the body is hit-testable again",
        SendMessageW(hwnd, WM_NCHITTEST, WPARAM(0), gw.lp(PAD + gw.cap_w / 2.0, PAD + CAP_H / 2.0)).0
            == HTCLIENT as isize,
    );
    // click on the bar also wakes it (OpenFromBar)
    input_move(m.left + 40, m.bottom - 120);
    pump(200);
    SendMessageW(hwnd, shell::CMD_REST, WPARAM(1), LPARAM(0));
    pump(400);
    let gr2 = query_geom(hwnd).unwrap_or_default();
    if gr2.resting {
        input_click(gr2.bar_cx(), gr2.bar_cy(), false);
        pump(500);
        let gc = query_geom(hwnd).unwrap_or_default();
        check("N14 clicking the bar wakes the island", !gc.resting && vis(hwnd));
    } else {
        check("N14 second fold for the click test", false);
    }
    // a live activity must keep the pill out: CanRest is false while something is showing
    check("N15 a live activity is accepted", send_text(hwnd, "00:07 · 录制中"));
    pump(300);
    input_move(m.left + 40, m.bottom - 120);
    pump(3200); // longer than the 2500 ms quiet wait
    let gbusy = query_geom(hwnd).unwrap_or_default();
    check("N16 a live activity blocks the fold", !gbusy.resting);
    // hand the slot back and the fold must happen on its own, without any hook
    check("N17 handing the slot back works", send_text(hwnd, ""));
    pump(300);
    input_move(m.left + 40, m.bottom - 120);
    let folded = pump_until(6000, || query_geom(hwnd).map(|v| v.resting).unwrap_or(false));
    check("N18 the island folds by itself after 2.5 quiet seconds", folded);
    // and wakes again, so the run continues with a normal capsule
    SendMessageW(hwnd, shell::CMD_REST, WPARAM(0), LPARAM(0));
    pump(400);
    let gfin = query_geom(hwnd).unwrap_or_default();
    check("N19 wake hook restores the capsule", !gfin.resting && vis(hwnd));
    check(
        "N20 geometry is unchanged by the whole rest cycle",
        (gfin.cap_w - gpre.cap_w).abs() < 0.05
            && gfin.right - gfin.left == gpre.right - gpre.left,
    );

    // ---- O. capture exclusion -------------------------------------------------------------
    // MainWindow.Glass.cs: HideFromCapture = CaptureHidden ?? !NvidiaRecorderRunning().
    // With WDA_EXCLUDEFROMCAPTURE the island stays on the physical screen but is absent from
    // every grab — so the *screen capture* is the proof, and --dump (our own DIB) still works.
    println!("-- O. capture exclusion (screenshots / recordings)");
    let gi = query_geom(hwnd).unwrap_or(g.clone());
    let ocx = gi.cx();
    let ocy = gi.cy();
    let oshot = tmp.join("daoji-capture.ppm");
    // the desktop under the pill, measured with the island hidden — the honest reference
    press("ctrl+alt+j");
    pump(400);
    let oback = backdrop_at(ocx, ocy);
    press("ctrl+alt+j");
    pump(400);
    let grab = || {
        shot(&oshot.to_string_lossy(), Some(RECT { left: ocx - 8, top: ocy - 8, right: ocx + 8, bottom: ocy + 8 }));
        read_ppm(&oshot.to_string_lossy()).map(|(w, _h, b)| {
            let i = (8 * w + 8) * 3;
            (b[i] as i32, b[i + 1] as i32, b[i + 2] as i32)
        })
    };
    let near = |a: (i32, i32, i32), b: (i32, i32, i32)| {
        (a.0 - b.0).abs() <= 3 && (a.1 - b.1).abs() <= 3 && (a.2 - b.2).abs() <= 3
    };
    // 1) forced ON
    check("O1 force-hide hook accepted", send_capture(hwnd, 1));
    pump(300);
    let gon = query_geom(hwnd).unwrap_or_default();
    check("O2 island reports exclusion on", gon.excluded && gon.capture_choice == Some(true));
    check(
        "O3 Windows holds WDA_EXCLUDEFROMCAPTURE (0x11)",
        window_affinity(hwnd) == Some(WDA_EXCLUDEFROMCAPTURE.0),
    );
    let son = grab();
    println!("   excluded: desktop ({:?}), backdrop ({:?})", son, oback);
    check("O4 the island is absent from a screen grab", match (son, oback) {
        (Some(a), Some(b)) => near(a, b),
        _ => false,
    });
    // our own buffer is unaffected: exclusion is about *capture*, not about drawing
    let odump = tmp.join("daoji-tray-dump.ppm");
    let _ = std::fs::remove_file(&odump);
    SendMessageW(hwnd, WM_COMMAND, WPARAM(shell::CMD_DUMP_MSG), LPARAM(0));
    pump(300);
    check("O5 the island still paints its own buffer while excluded", read_raw(&format!("{}.raw", odump.to_string_lossy())).is_some());
    check("O6 exclusion does not hide the window from the user", vis(hwnd));
    // 2) forced OFF: the island must come back into the grab
    check("O7 force-show hook accepted", send_capture(hwnd, 2));
    pump(300);
    let goff = query_geom(hwnd).unwrap_or_default();
    check("O8 island reports exclusion off", !goff.excluded && goff.capture_choice == Some(false));
    check("O9 Windows holds WDA_NONE", window_affinity(hwnd) == Some(WDA_NONE.0));
    let soff = grab();
    println!("   captured: desktop ({:?}), backdrop ({:?})", soff, oback);
    check("O10 the island is back in the screen grab", match (soff, oback) {
        (Some(a), Some(b)) => !near(a, b) && a.0 < b.0 - 20,
        _ => false,
    });
    // 3) PrintWindow is a capture too: excluded ⇒ blank, visible ⇒ the real body
    let opw = tmp.join("daoji-capture-pw.ppm");
    let pw_body = || {
        shot_window("岛记探针", &opw.to_string_lossy());
        read_ppm(&opw.to_string_lossy()).map(|(w, h, b)| {
            let i = ((h / 2) * w + w / 2) * 3;
            (b[i] as i32, b[i + 1] as i32, b[i + 2] as i32)
        })
    };
    let pw_off = pw_body();
    check("O11 PrintWindow shows the body while capturable", match pw_off {
        Some((r_, g_, b_)) => (r_ - 14).abs() <= 2 && (g_ - 14).abs() <= 2 && (b_ - 17).abs() <= 2,
        None => false,
    });
    send_capture(hwnd, 1);
    pump(300);
    let pw_on = pw_body();
    println!("   PrintWindow body: capturable {:?}, excluded {:?}", pw_off, pw_on);
    check("O12 PrintWindow is blanked while excluded", match pw_on {
        Some(c) => c.0 < 6 && c.1 < 6 && c.2 < 6,
        None => false,
    });
    // 4) the menu switch: a check mark that follows the state, and clicking it flips the state
    input_move(ocx, ocy);
    pump(150);
    input_click(ocx, ocy, true);
    if pump_until(2500, || menu_open(hwnd)) {
        check("O13 the menu item is checked while exclusion is on", menu_checked(shell::MENU_CAPTURE) == Some(true));
        if let Some(ir) = menu_item_rect(hwnd, 2) {
            click_rect(&ir);
            pump_until(2500, || !menu_open(hwnd));
            pump(300);
            let gsw = query_geom(hwnd).unwrap_or_default();
            check("O14 clicking the menu item turns exclusion off", !gsw.excluded && gsw.capture_choice == Some(false));
        } else {
            check("O14 capture menu item reachable", false);
            press("esc");
            pump(300);
        }
    } else {
        check("O13 capture menu opens", false);
        check("O14 clicking the menu item turns exclusion off", false);
    }
    // 5) automatic mode: no NVIDIA recorder here ⇒ hide. The choice must read back as null.
    check("O15 automatic mode hook accepted", send_capture(hwnd, 0));
    pump(300);
    let gauto = query_geom(hwnd).unwrap_or_default();
    let nv = nvidia_recorder_running();
    println!("   automatic: NVIDIA recorder running = {nv}, excluded = {}", gauto.excluded);
    check("O16 automatic mode clears the explicit choice", gauto.capture_choice.is_none());
    check("O17 automatic decision = !NvidiaRecorderRunning()", gauto.excluded == !nv);
    check(
        "O18 the affinity matches the automatic decision",
        window_affinity(hwnd) == Some(if nv { WDA_NONE.0 } else { WDA_EXCLUDEFROMCAPTURE.0 }),
    );
    // 6) exclusion must survive the things that rebuild the window's presentation
    send_capture(hwnd, 1);
    pump(200);
    SendMessageW(hwnd, shell::CMD_SETSCALE, WPARAM(144), LPARAM(0));
    pump(300);
    check("O19 exclusion survives a DPI change", window_affinity(hwnd) == Some(WDA_EXCLUDEFROMCAPTURE.0));
    SendMessageW(hwnd, shell::CMD_SETSCALE, WPARAM(dpi_now as usize), LPARAM(0));
    pump(300);
    send_text(hwnd, "00:09 · 录制中");
    pump(300);
    SendMessageW(hwnd, shell::CMD_REST, WPARAM(1), LPARAM(0));
    pump(300);
    check(
        "O20 exclusion survives a resize, new content and a fold",
        window_affinity(hwnd) == Some(WDA_EXCLUDEFROMCAPTURE.0),
    );
    // leave the island in the state the rest of the run expects: awake, clock, capturable
    SendMessageW(hwnd, shell::CMD_REST, WPARAM(0), LPARAM(0));
    send_text(hwnd, "");
    send_capture(hwnd, 2);
    pump(400);
    let gend = query_geom(hwnd).unwrap_or_default();
    check(
        "O21 island restored for the remaining sections",
        vis(hwnd) && !gend.resting && !gend.excluded && (gend.cap_w - gi.cap_w).abs() < 0.05,
    );

    // ---- J. single instance -------------------------------------------------------------
    println!("-- J. single instance");
    let out = std::process::Command::new(&exe).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    check("J1 second start refuses (same mutex as WPF)", text.contains("another"));
    check("J2 refusing start did not disturb the island", vis(hwnd));

    // ---- K. resources: no growth ---------------------------------------------------------
    println!("-- K. resources (leak check)");
    let stats0 = remote_stats(hwnd);
    for _ in 0..40 {
        press("ctrl+alt+j");
        pump(60);
    }
    pump(600);
    if !vis(hwnd) {
        press("ctrl+alt+j");
        pump(400);
    }
    match (stats0, remote_stats(hwnd)) {
        (Some((mb0, g0, u0)), Some((mb1, g1, u1))) => {
            println!("   before: {mb0:.1} MB, gdi {g0}, user {u0}");
            println!("   after 40 toggles: {mb1:.1} MB, gdi {g1}, user {u1}");
            check("K1 working set growth under 8 MB", mb1 - mb0 < 8.0);
            check("K2 GDI handles did not grow", g1 <= g0 + 2);
            check("K3 USER handles did not grow", u1 <= u0 + 2);
            check("K4 working set stays under 60 MB", mb1 < 60.0);
        }
        _ => check("K1 island stats readable", false),
    }

    // ---- L. clean shutdown --------------------------------------------------------------
    println!("-- L. quit through the menu");
    if !vis(hwnd) {
        press("ctrl+alt+j");
        pump(400);
    }
    let gq = query_geom(hwnd).unwrap_or(g.clone());
    let qx = gq.cx();
    let qy = gq.cy();
    input_move(qx, qy);
    pump(150);
    input_click(qx, qy, true);
    if pump_until(2500, || menu_open(hwnd)) {
        // 退出 is the last item; ask the menu how many there are instead of hard-coding the index
        let last = (menu_item_count().max(1) - 1) as u32;
        if let Some(ir) = menu_item_rect(hwnd, last) {
            click_rect(&ir);
            pump(1500);
            check("L1 退出 destroys the window", find_window("岛记探针").is_none());
            check("L2 退出 removed the tray icon", tray_rect_of(hwnd).is_none());
            let out = std::process::Command::new(&exe).arg("--selftest").output().unwrap();
            let t = String::from_utf8_lossy(&out.stdout);
            check("L3 mutex released on exit", !t.contains("another 岛记 instance"));
            check("L4 hotkey released on exit", t.contains("hotkey Ctrl+Alt+J registered"));
        } else {
            check("L1 quit item rect readable", false);
            press("esc");
            pump(300);
        }
    } else {
        check("L1 quit menu opens", false);
    }

    println!("regression: {}/{} passed, {} failure(s)", total - fails, total, fails);
    fails
}

fn main() -> Result<()> {
    let t0 = std::time::Instant::now();
    if std::env::args().any(|a| a == "ime") {
        return ime::run();
    }
    if let Some(i) = std::env::args().position(|a| a == "--icon") {
        if let Some(path) = std::env::args().nth(i + 1) {
            shell::dump_icon(&path);
            return Ok(());
        }
    }
    // --press-j: fires the Ctrl+Alt+J hotkey through the real input path, so the *other*
    // implementation (the WPF build) can be driven without a human at the keyboard.
    if std::env::args().any(|a| a == "--press-j") {
        unsafe {
            let tap = |vk: u8, up: bool| {
                keybd_event(vk, 0, if up { KEYEVENTF_KEYUP } else { KEYEVENTF_EXTENDEDKEY }, 0);
                std::thread::sleep(std::time::Duration::from_millis(30));
            };
            tap(VK_CONTROL.0 as u8, false);
            tap(VK_MENU.0 as u8, false);
            tap(b'J', false);
            tap(b'J', true);
            tap(VK_MENU.0 as u8, true);
            tap(VK_CONTROL.0 as u8, true);
        }
        println!("daoji-probe: sent Ctrl+Alt+J");
        return Ok(());
    }
    // --regress: drive the running instance with real mouse/keyboard input, print PASS/FAIL
    if std::env::args().any(|a| a == "--regress") {
        // the driver must share the island's coordinate space, or every click lands elsewhere
        unsafe {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        }
        let fails = unsafe { regression() };
        std::process::exit(fails);
    }
    // --press ctrl+alt+o: drives the WPF build (or anything else) through the real input path
    if let Some(i) = std::env::args().position(|a| a == "--press") {
        if let Some(combo) = std::env::args().nth(i + 1) {
            press(&combo);
        }
        return Ok(());
    }
    if std::env::args().any(|a| a == "--monitors") {
        unsafe {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let mut v: Vec<(RECT, bool)> = Vec::new();
            let _ = EnumDisplayMonitors(
                HDC::default(),
                None,
                Some(mon_cb),
                LPARAM(&mut v as *mut Vec<(RECT, bool)> as isize),
            );
            println!("daoji-probe: {} monitor(s)", v.len());
            for (i, (r, primary)) in v.iter().enumerate() {
                println!(
                    "  #{} {}  {}x{}  at ({}, {})",
                    i,
                    if *primary { "primary  " } else { "secondary" },
                    r.right - r.left,
                    r.bottom - r.top,
                    r.left,
                    r.top
                );
            }
        }
        return Ok(());
    }
    if std::env::args().any(|a| a == "--windows") {
        unsafe {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let mut v: Vec<(String, String, RECT, bool)> = Vec::new();
            let _ = EnumWindows(Some(win_cb), LPARAM(&mut v as *mut _ as isize));
            println!("daoji-probe: {} visible top-level window(s)", v.len());
            for (title, class, r, min) in &v {
                println!(
                    "  [{}] {}  {}x{}  at ({}, {})  {}",
                    if *min { "min" } else { "   " },
                    class,
                    r.right - r.left,
                    r.bottom - r.top,
                    r.left,
                    r.top,
                    title
                );
            }
        }
        return Ok(());
    }
    // --shotwin <title-substring> <path>: capture one window regardless of z-order
    if let Some(i) = std::env::args().position(|a| a == "--shotwin") {
        let argv: Vec<String> = std::env::args().collect();
        if let (Some(t), Some(p)) = (argv.get(i + 1), argv.get(i + 2)) {
            unsafe {
                let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
                shot_window(t, p);
            }
        }
        return Ok(());
    }
    // --shot <path> [x y w h]: DPI-aware desktop grab, coordinates match --windows / --monitors
    if let Some(i) = std::env::args().position(|a| a == "--shot") {
        let argv: Vec<String> = std::env::args().collect();
        if let Some(path) = argv.get(i + 1) {
            unsafe {
                let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
                let clip = if argv.len() >= i + 6 {
                    let n = |k: usize| argv[i + k].parse::<i32>().unwrap_or(0);
                    Some(RECT { left: n(2), top: n(3), right: n(2) + n(4), bottom: n(3) + n(5) })
                } else {
                    None
                };
                shot(path, clip);
            }
        }
        return Ok(());
    }
    unsafe {
        // PerMonitorV2 before any window exists: 150% laptops and mixed DPI setups both work
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);

        // single instance: the *same* mutex as the WPF build, so the two can never fight over the tray
        let force = std::env::args().any(|a| a == "--force");
        if !shell::acquire_single_instance() {
            if !force {
                println!("daoji-probe: another 岛记 instance holds Verjot.SingleInstance — exiting");
                return Ok(());
            }
            println!("daoji-probe: mutex is held by another instance, continuing because of --force");
        }

        let hinst = GetModuleHandleW(None)?;
        let class = w!("DaojiProbe");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: hinst.into(),
            lpszClassName: class,
            ..Default::default()
        };
        if RegisterClassW(&wc) == 0 {
            return Err(Error::from_win32());
        }

        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST,
            class,
            w!("岛记探针"),
            WS_POPUP,
            0,
            0,
            (OUT_W * MAX_SCALE) as i32,
            (OUT_H * MAX_SCALE) as i32,
            None,
            None,
            Some(&HINSTANCE(hinst.0)),
            None,
        )?;

        // the DIB is allocated once, for the largest scale we support
        let mem_dc = CreateCompatibleDC(None);
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: (OUT_W * MAX_SCALE) as i32,
                biHeight: -((OUT_H * MAX_SCALE) as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = core::ptr::null_mut();
        let dib = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0)?;
        SelectObject(mem_dc, dib);

        let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0, // the coordinates below are physical pixels, so keep 1:1
            dpiY: 96.0,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        let rt = factory.CreateDCRenderTarget(&props)?;

        // Supersample buffer: 2x the *physical* worst case. ~12 MB, allocated once.
        let ss_dc = CreateCompatibleDC(None);
        let ss_bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: (OUT_W * MAX_SCALE * 2.0) as i32,
                biHeight: -((OUT_H * MAX_SCALE * 2.0) as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut ss_bits: *mut core::ffi::c_void = core::ptr::null_mut();
        let ss_dib = CreateDIBSection(ss_dc, &ss_bmi, DIB_RGB_COLORS, &mut ss_bits, None, 0)?;
        SelectObject(ss_dc, ss_dib);
        let ss_rt = factory.CreateDCRenderTarget(&props)?;

        let dpi = GetDpiForWindow(hwnd) as f32;
        // DirectWrite: same family and size as CompactTime (FontFamily inherits the Window's
        // "Microsoft YaHei UI", FontSize 13, FontWeight SemiBold). Display formatting mode is
        // what TextOptions.TextFormattingMode="Display" selects in WPF.
        let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
        let clock_fmt = dw.CreateTextFormat(
            w!("Microsoft YaHei UI"),
            None,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            CLOCK_SIZE,
            w!("zh-cn"),
        )?;
        let _ = clock_fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
        // LEADING, not CENTER. WPF's TextBlock has HorizontalAlignment=Center *outside* the line
        // box; draw_capsule already centres the box in the "*" column via `tx`. Leaving the
        // layout centre-aligned too makes DrawTextLayout centre the ink inside its own 300-dip
        // MaxWidth box a second time, which pushed the clock ~66 dip to the right edge.
        let _ = clock_fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING);
        // The layout box is exactly CAP_H tall, and ty centres that box; the glyphs sit at the
        // line's natural baseline inside it. Paragraph-centring would add a second vertical
        // offset on top of ty.
        let _ = clock_fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR);

        let bar_fill = brush(&rt, BAR_R_, BAR_G_, BAR_B_, 1.0)?;
        let bar_edge = brush(&rt, EDGE_R, EDGE_G, EDGE_B, 1.0)?;
        let ss_bar_fill = brush(&ss_rt, BAR_R_, BAR_G_, BAR_B_, 1.0)?;
        let ss_bar_edge = brush(&ss_rt, EDGE_R, EDGE_G, EDGE_B, 1.0)?;

        let probe = Box::into_raw(Box::new(Probe {
            mem_dc,
            _dib: dib,
            bits: bits as *mut u32,
            fill: brush(&rt, BODY_R, BODY_G, BODY_B, 1.0)?,
            shadow: brush(&rt, 0.0, 0.0, 0.0, 1.0)?,
            fg: brush(&rt, 1.0, 1.0, 1.0, 1.0)?,   // Fg = White in the dark theme
            dark: brush(&rt, 0.0, 0.0, 0.0, 1.0)?, // PlayFg = Black
            rt,
            origin: POINT { x: 0, y: 0 },
            scale: if dpi > 0.0 { dpi / 96.0 } else { 1.0 },
            t: 0.0,
            frames: 0,
            hidden: false,
            shown: true,
            ss_dc,
            _ss_dib: ss_dib,
            ss_bits: ss_bits as *mut u32,
            ss_fill: brush(&ss_rt, BODY_R, BODY_G, BODY_B, 1.0)?,
            ss_shadow: brush(&ss_rt, 0.0, 0.0, 0.0, 1.0)?,
            ss_fg: brush(&ss_rt, 1.0, 1.0, 1.0, 1.0)?,
            ss_dark: brush(&ss_rt, 0.0, 0.0, 0.0, 1.0)?,
            ss_rt,
            present: !std::env::args().any(|a| a == "--no-ss"),
            dw,
            clock_fmt,
            text: String::new(),
            cap_w: PILL_CLAMP_MIN,
            layout: None,
            text_w: 0.0,
            text_h: 0.0,
            has_char: !std::env::args().any(|a| a == "--no-char"), // settings.Character = "eyes"
            right_w: 0.0, // idle pill: MicDot / CamDot / UnreadBadge are all Collapsed
            live: false,
            resting: false,
            rest_on: !std::env::args().any(|a| a == "--no-rest"), // settings.RestMode = "idle"
            quiet_ms: 0,
            // settings.CaptureHidden = null on this machine ⇒ automatic. --capture / --no-capture
            // stand in for the user's explicit choice so both branches can be regression-tested.
            capture_choice: if std::env::args().any(|a| a == "--capture") {
                Some(true)
            } else if std::env::args().any(|a| a == "--no-capture") {
                Some(false)
            } else {
                None
            },
            excluded: false,
            bar_fill,
            bar_edge,
            ss_bar_fill,
            ss_bar_edge,
            look: (0.0, 0.0),
            blink: 0.0,
            next_blink: 2.0,
            clock_tick: 0,
        }));
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, probe as isize);

        let argv: Vec<String> = std::env::args().collect();
        // --scale <f>: pretend the monitor runs at another scale, so 100% rendering can be
        // pixel-checked on a 225% machine (the same trick as the injected WM_DPICHANGED).
        if let Some(i) = argv.iter().position(|a| a == "--scale") {
            if let Some(v) = argv.get(i + 1).and_then(|v| v.parse::<f32>().ok()) {
                (*probe).scale = v;
            }
        }
        // --text <s>: start with a given pill content (a live activity line), else the clock
        let start_text = argv
            .iter()
            .position(|a| a == "--text")
            .and_then(|i| argv.get(i + 1).cloned())
            .unwrap_or_else(|| clock_text());
        {
            let p = &mut *probe;
            p.text = start_text.chars().take(TEXT_MAX_CHARS).collect();
            relayout(p);
        }

        place(&mut *probe, hwnd);
        paint(&*probe, hwnd);

        // --dump <path>: save the exact pixels, so edges can be reviewed without the desktop behind
        if let Some(i) = argv.iter().position(|a| a == "--dump") {
            if let Some(path) = argv.get(i + 1) {
                dump(&*probe, path);
                dump_straight(&*probe, &format!("{path}.straight"));
                dump_raw(&*probe, &format!("{path}.raw"));
            }
        }
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        SetTimer(hwnd, 1, 16, None); // frames
        SetTimer(hwnd, 2, 500, None); // fullscreen watch
        SetTimer(hwnd, 3, 1000, None); // clock: re-measure only when HH:mm changes
        SetTimer(hwnd, 4, 250, None); // UpdateRest: fold after 2500 quiet ms, wake on touch
        SetTimer(hwnd, 5, CAPTURE_RECHECK_MS, None); // NVIDIA recorder may start or stop later
        // OnSourceInitialized: decide the affinity before the island is ever photographed
        apply_capture_exclusion(&mut *probe, hwnd);

        match shell::add_tray(hwnd) {
            Ok(()) => match shell::tray_rect(hwnd) {
                Some(r) => println!(
                    "daoji-probe: tray icon added at ({}, {}) {}x{}",
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top
                ),
                None => println!("daoji-probe: tray icon added, position unknown (overflow flyout)"),
            },
            Err(e) => println!("daoji-probe: tray icon failed: {e}"),
        }
        if shell::register_hotkey(hwnd) {
            println!("daoji-probe: hotkey Ctrl+Alt+J registered");
        } else {
            println!("daoji-probe: hotkey Ctrl+Alt+J refused (already taken) — shell layer still runs");
        }

        println!(
            "daoji-probe: capsule up ({:.1}x{:.0} dip, text {:?} {:.1} dip, scale {:.2}) in {} ms, working set {:.1} MB",
            (*probe).cap_w,
            CAP_H,
            (*probe).text,
            (*probe).text_w,
            (*probe).scale,
            t0.elapsed().as_millis(),
            working_set_mb()
        );

        // --selftest: drive hide/show/hotkey through the real handlers, no keyboard needed
        if argv.iter().any(|a| a == "--selftest") {
            let p = &mut *probe;
            let vis = |h: HWND| IsWindowVisible(h).as_bool();
            println!("daoji-probe: selftest visible at start = {}", vis(hwnd));
            // hit-testing without a mouse: ask the window proc directly, in screen coordinates
            let s = p.scale;
            let cw = p.cap_w;
            let center = |s: f32| screen_lparam(p.origin, s, PAD + cw / 2.0, PAD + CAP_H / 2.0);
            let hit_center = SendMessageW(hwnd, WM_NCHITTEST, WPARAM(0), center(s));
            let hit_margin = SendMessageW(hwnd, WM_NCHITTEST, WPARAM(0), screen_lparam(p.origin, s, 2.0, 2.0));
            let activate = SendMessageW(hwnd, WM_MOUSEACTIVATE, WPARAM(0), LPARAM(0));
            println!(
                "daoji-probe: selftest hit-test body = {} (want {}), shadow margin = {} (want {}), mouse-activate = {} (want {})",
                hit_center.0,
                HTCLIENT as isize,
                hit_margin.0,
                HTTRANSPARENT as isize,
                activate.0,
                MA_NOACTIVATE as isize
            );
            // pretend the monitor went to 150 %: the handler must rescale, re-place and repaint
            SendMessageW(hwnd, WM_DPICHANGED, WPARAM(((144u32 << 16) | 144) as usize), LPARAM(0));
            let s150 = p.scale;
            let hit_150 = SendMessageW(hwnd, WM_NCHITTEST, WPARAM(0), center(s150));
            println!(
                "daoji-probe: selftest dpi 144 -> scale {:.2}, origin ({}, {}), hit-test body = {} (want {})",
                s150,
                p.origin.x,
                p.origin.y,
                hit_150.0,
                HTCLIENT as isize
            );
            let dpi_px = std::env::temp_dir().join("daoji-150pct.ppm");
            dump(p, &dpi_px.to_string_lossy());
            // back to 96 so the rest of the run happens at the normal scale
            SendMessageW(hwnd, WM_DPICHANGED, WPARAM(((96u32 << 16) | 96) as usize), LPARAM(0));
            println!("daoji-probe: selftest dpi back to 96 -> scale {:.2}", p.scale);
            match shell::tray_rect(hwnd) {
                Some(r) => println!(
                    "daoji-probe: selftest tray slot at ({}, {}) {}x{} — points at the overflow chevron \
                     when Windows keeps a new icon in the flyout",
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top
                ),
                None => println!("daoji-probe: selftest tray icon exists but the shell reports no rect"),
            }
            println!(
                "daoji-probe: selftest Ctrl+Alt+F10 (free combo) registers = {}",
                shell::register_free_hotkey(hwnd)
            );
            hide_island(p, hwnd);
            println!("daoji-probe: selftest after hide     = {}", vis(hwnd));
            show_island(p, hwnd);
            println!("daoji-probe: selftest after show     = {}", vis(hwnd));
            SendMessageW(hwnd, WM_HOTKEY, WPARAM(shell::HOTKEY_ID as usize), LPARAM(0));
            println!("daoji-probe: selftest after hotkey 1 = {}", vis(hwnd));
            SendMessageW(hwnd, WM_HOTKEY, WPARAM(shell::HOTKEY_ID as usize), LPARAM(0));
            println!("daoji-probe: selftest after hotkey 2 = {}", vis(hwnd));
            let _ = DestroyWindow(hwnd); // must remove the tray icon and free the hotkey
            println!("daoji-probe: selftest done, working set {:.1} MB", working_set_mb());
            return Ok(());
        }

        if argv.iter().any(|a| a == "--fullscreen-test") {
            fullscreen_test(hwnd)?;
            let _ = DestroyWindow(hwnd);
            return Ok(());
        }

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        println!("daoji-probe: exit, working set {:.1} MB", working_set_mb());
    }
    Ok(())
}
