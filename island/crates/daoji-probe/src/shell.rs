//! Tray icon, global hotkey, single-instance mutex — the three shell duties the WPF version
//! does in `Services/TrayMenu.cs`, `Services/Hotkeys.cs` and `App.xaml.cs`. All raw Win32,
//! so there is no event-loop assumption and nothing to install at runtime.

use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, VK_F10,
};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

pub const WM_TRAY: u32 = WM_APP + 1;
pub const HOTKEY_ID: i32 = 1;

pub const MENU_TOGGLE: usize = 1;
pub const MENU_DUMP: usize = 2;
/// Settings › Behavior › "截图与录屏演示时隐藏". Kept as its own item so the earlier item ids
/// (and the menu positions the regression clicks) stay where they are.
pub const MENU_CAPTURE: usize = 4;
pub const MENU_QUIT: usize = 3;
/// Not in the menu: a test hook so the regression can ask the running island for its own
/// pixels. Same handler as MENU_DUMP, reached with `SendMessage(WM_COMMAND, WM_APP+2)`.
pub const CMD_DUMP_MSG: usize = (WM_APP + 2) as usize;
/// Test hook: rescale to wparam/96. Same code path as a real WM_DPICHANGED.
pub const CMD_SETSCALE: u32 = WM_APP + 3;
/// Test hooks. Two facts about cross-process `SendMessage` shape this design:
///   * UIPI drops system messages (WM_DPICHANGED) and WM_COPYDATA outright;
///   * for a message >= WM_APP the system treats `lparam` as a possible HWND and validates it,
///     so a *pointer* to a buffer in the caller is rejected and the message never arrives.
/// An app-defined message with an integer `wparam` and `lparam = 0` does get through — that is
/// how CMD_SETSCALE works. Anything that must carry data therefore goes through a file:
/// the driver writes/reads it, the island is asked to act with a plain integer message.
///
/// `CMD_GEOM`: write the island's geometry as UTF-8 JSON to `geom_path()`. Returns 1.
pub const CMD_GEOM: u32 = WM_APP + 4;
/// `CMD_SETTEXT`: read UTF-8 text from `text_path()` and make it the pill's content. Returns 1.
pub const CMD_SETTEXT: u32 = WM_APP + 5;
/// `CMD_REST`: wparam 1 = fold now (EnterRest), 0 = wake (ExitRest). Skips the 2.5 s wait so the
/// regression does not have to keep the cursor away for real time. Same handlers the timer calls.
pub const CMD_REST: u32 = WM_APP + 6;
/// `CMD_CAPTURE`: wparam 1 = exclude the island from screen capture, 0 = let it be captured.
/// Same `ApplyCaptureExclusion` the settings switch and the 30 s NVIDIA re-check call.
pub const CMD_CAPTURE: u32 = WM_APP + 7;

/// Where the two data hooks exchange their payload. Fixed names under %TEMP%: both processes
/// run as the same user, and the regression is the only writer.
pub fn geom_path() -> std::path::PathBuf {
    std::env::temp_dir().join("daoji-geom.json")
}
pub fn text_path() -> std::path::PathBuf {
    std::env::temp_dir().join("daoji-text.txt")
}

const TIP: &str = "岛记探针 · 左键切换，右键菜单";

/// Takes the *same* mutex name the WPF app uses, so the two builds can never run together.
/// Returns `false` when another instance (WPF or Rust) already holds it.
pub fn acquire_single_instance() -> bool {
    unsafe {
        // CreateMutexW reports "already exists" through GetLastError, not through the result
        SetLastError(ERROR_SUCCESS);
        match CreateMutexW(None, BOOL(1), w!("Verjot.SingleInstance")) {
            Ok(_handle) => {
                // deliberately never closed: the handle *is* the lock, for the process lifetime
                GetLastError() != ERROR_ALREADY_EXISTS
            }
            Err(_) => false,
        }
    }
}

/// A 16×16 rounded square, drawn here instead of shipping a .ico file.
///
/// Dark plate + bright capsule, not a white glyph: the notification area is light grey on
/// Windows' default theme and near-black on a dark one, so one flat colour always vanishes.
fn icon_pixels() -> Vec<u32> {
    const S: i32 = 16;

    fn inside_rr(x: f32, y: f32, l: f32, t: f32, r: f32, b: f32, rad: f32) -> bool {
        if x < l || x > r || y < t || y > b {
            return false;
        }
        let cx = x.clamp(l + rad, r - rad);
        let cy = y.clamp(t + rad, b - rad);
        let (dx, dy) = (x - cx, y - cy);
        dx * dx + dy * dy <= rad * rad
    }
    // 4×4 supersampling: 256 pixels, the cost is irrelevant at startup
    fn cover(x: f32, y: f32, l: f32, t: f32, r: f32, b: f32, rad: f32) -> f32 {
        let mut hits = 0;
        for sy in 0..4 {
            for sx in 0..4 {
                let px = x + (sx as f32 + 0.5) / 4.0;
                let py = y + (sy as f32 + 0.5) / 4.0;
                if inside_rr(px, py, l, t, r, b, rad) {
                    hits += 1;
                }
            }
        }
        hits as f32 / 16.0
    }

    // premultiplied BGRA: charcoal plate, white capsule inside
    let (cr, cg, cb) = (0.12, 0.12, 0.15);
    let mut out = Vec::with_capacity((S * S) as usize);
    for y in 0..S {
        for x in 0..S {
            let (fx, fy) = (x as f32, y as f32);
            let plate = cover(fx, fy, 0.5, 0.5, 15.5, 15.5, 4.0);
            let dot = cover(fx, fy, 3.0, 6.0, 13.0, 10.0, 2.0);
            let a = dot + plate * (1.0 - dot);
            let c = |base: f32| -> u32 { ((dot + base * plate * (1.0 - dot)) * 255.0) as u32 };
            let a8 = (a * 255.0) as u32;
            // 32bpp BI_RGB in memory is B,G,R,A → as a u32 that is A<<24 | R<<16 | G<<8 | B
            out.push((a8 << 24) | (c(cr) << 16) | (c(cg) << 8) | c(cb));
        }
    }
    out
}

unsafe fn make_icon() -> Result<HICON> {
    const S: i32 = 16;
    let dc = CreateCompatibleDC(None);
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: S,
            biHeight: -S,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits: *mut core::ffi::c_void = core::ptr::null_mut();
    let color = CreateDIBSection(dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0)?;
    let px = bits as *mut u32;
    for (i, v) in icon_pixels().into_iter().enumerate() {
        *px.add(i) = v;
    }
    let mask = CreateBitmap(S, S, 1, 1, None);
    let ii = ICONINFO {
        fIcon: BOOL(1),
        xHotspot: 0,
        yHotspot: 0,
        hbmMask: mask,
        hbmColor: color,
    };
    let icon = CreateIconIndirect(&ii)?;
    let _ = DeleteObject(color);
    let _ = DeleteObject(mask);
    let _ = DeleteDC(dc);
    Ok(icon)
}

/// Test hook: writes the 16×16 icon at 8× over mid grey, so the glyph can be judged
/// without hunting for it in the notification area.
pub fn dump_icon(path: &str) {
    const S: usize = 16;
    const Z: usize = 8;
    const W: usize = S * Z;
    let px = icon_pixels();
    let mut out = Vec::with_capacity(W * W * 3);
    for y in 0..W {
        for x in 0..W {
            let v = px[(y / Z) * S + x / Z];
            let a = ((v >> 24) & 0xff) as f32 / 255.0;
            let bg = 60.0;
            let ch = |c: u32| (c as f32 + bg * (1.0 - a)).clamp(0.0, 255.0) as u8;
            out.push(ch((v >> 16) & 0xff));
            out.push(ch((v >> 8) & 0xff));
            out.push(ch(v & 0xff));
        }
    }
    if let Ok(mut f) = std::fs::File::create(path) {
        use std::io::Write;
        let _ = write!(f, "P6\n{} {}\n255\n", W, W);
        let _ = f.write_all(&out);
        println!("daoji-probe: icon dumped {} ({}x{})", path, W, W);
    }
}

fn nid(hwnd: HWND) -> NOTIFYICONDATAW {
    let mut d = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        ..Default::default()
    };
    let units: Vec<u16> = TIP.encode_utf16().take(127).collect();
    d.szTip[..units.len()].copy_from_slice(&units);
    d
}

pub fn add_tray(hwnd: HWND) -> Result<()> {
    unsafe {
        let mut d = nid(hwnd);
        d.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        d.uCallbackMessage = WM_TRAY;
        d.hIcon = make_icon()?;
        Shell_NotifyIconW(NIM_ADD, &d).ok()
    }
}

pub fn remove_tray(hwnd: HWND) {
    unsafe {
        let d = nid(hwnd);
        let _ = Shell_NotifyIconW(NIM_DELETE, &d);
    }
}

/// Right-click menu; returns the chosen command id (0 when dismissed). `capture` is the current
/// "hide from screenshots / recordings" state, shown as a check mark like the settings switch.
pub fn popup_menu(hwnd: HWND, capture: bool) -> usize {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return 0;
        };
        let _ = AppendMenuW(menu, MF_STRING, MENU_TOGGLE, w!("显示 / 隐藏"));
        let _ = AppendMenuW(menu, MF_STRING, MENU_DUMP, w!("导出位图"));
        let flag = if capture { MF_STRING | MF_CHECKED } else { MF_STRING | MF_UNCHECKED };
        let _ = AppendMenuW(menu, flag, MENU_CAPTURE, w!("截图与录屏中隐藏"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, MENU_QUIT, w!("退出"));

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        // without this the menu stays on screen after a click elsewhere
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, pt.x, pt.y, 0, hwnd, None).0 as usize;
        let _ = DestroyMenu(menu);
        cmd
    }
}

/// Ctrl+Alt+J. A `false` here means the combination is already taken by another program —
/// the same conflict the WPF build reports.
pub fn register_hotkey(hwnd: HWND) -> bool {
    unsafe {
        let mods = HOT_KEY_MODIFIERS(MOD_CONTROL.0 | MOD_ALT.0 | MOD_NOREPEAT.0);
        RegisterHotKey(hwnd, HOTKEY_ID, mods, b'J' as u32).is_ok()
    }
}

pub fn unregister_hotkey(hwnd: HWND) {
    unsafe {
        let _ = UnregisterHotKey(hwnd, HOTKEY_ID);
    }
}

/// Where the shell actually put the icon. `None` means it is in the overflow flyout
/// (Windows' default for a new icon) — the icon exists, the user just has not pinned it.
pub fn tray_rect(hwnd: HWND) -> Option<RECT> {
    unsafe {
        let id = NOTIFYICONIDENTIFIER {
            cbSize: std::mem::size_of::<NOTIFYICONIDENTIFIER>() as u32,
            hWnd: hwnd,
            uID: 1,
            ..Default::default()
        };
        // windows-rs returns the rect directly here instead of an out-parameter
        Shell_NotifyIconGetRect(&id).ok()
    }
}

/// Proves the registration path itself is sound: a combination nobody else owns must succeed.
/// Used by `--selftest` to tell "our code is broken" apart from "Ctrl+Alt+J is taken".
pub fn register_free_hotkey(hwnd: HWND) -> bool {
    unsafe {
        let mods = HOT_KEY_MODIFIERS(MOD_CONTROL.0 | MOD_ALT.0 | MOD_NOREPEAT.0);
        let ok = RegisterHotKey(hwnd, 2, mods, VK_F10.0 as u32).is_ok();
        if ok {
            let _ = UnregisterHotKey(hwnd, 2);
        }
        ok
    }
}
