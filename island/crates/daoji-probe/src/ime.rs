//! IME gate: a layered window that takes focus, draws Chinese text with DirectWrite,
//! and puts the candidate window right under the caret. If this works, the速记 input box is safe.

use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::Ime::*;
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::*;

const W: i32 = 480;
const H: i32 = 132;
const PAD: f32 = 10.0;
const RADIUS: f32 = 22.0;
const TEXT_X: f32 = 24.0;
const TEXT_Y: f32 = 62.0;

struct Ui {
    mem_dc: HDC,
    _dib: HBITMAP,
    rt: ID2D1DCRenderTarget,
    dw: IDWriteFactory,
    small: IDWriteTextFormat,
    body: IDWriteTextFormat,
    bg: ID2D1SolidColorBrush,
    edge: ID2D1SolidColorBrush,
    dim: ID2D1SolidColorBrush,
    fg: ID2D1SolidColorBrush,
    pre: ID2D1SolidColorBrush,
    origin: POINT,
    text: String,
    preedit: String,
    swallow: usize,
    blink_on: bool,
    focused: bool,
}

unsafe fn brush(rt: &ID2D1DCRenderTarget, r: f32, g: f32, b: f32, a: f32) -> Result<ID2D1SolidColorBrush> {
    let c = D2D1_COLOR_F { r, g, b, a };
    rt.CreateSolidColorBrush(&c, None)
}

unsafe fn measure(dw: &IDWriteFactory, fmt: &IDWriteTextFormat, s: &str) -> f32 {
    if s.is_empty() {
        return 0.0;
    }
    let u: Vec<u16> = s.encode_utf16().collect();
    let layout = dw.CreateTextLayout(&u, fmt, 4000.0, 200.0).unwrap();
    let mut m = DWRITE_TEXT_METRICS::default();
    let _ = layout.GetMetrics(&mut m);
    m.width
}

unsafe fn put(rt: &ID2D1RenderTarget, fmt: &IDWriteTextFormat, s: &str, x: f32, y: f32, b: &ID2D1SolidColorBrush) {
    if s.is_empty() {
        return;
    }
    let u: Vec<u16> = s.encode_utf16().collect();
    let rect = D2D_RECT_F { left: x, top: y, right: x + 4000.0, bottom: y + 60.0 };
    rt.DrawText(&u, fmt, &rect, b, D2D1_DRAW_TEXT_OPTIONS_NONE, DWRITE_MEASURING_MODE_NATURAL);
}

unsafe fn paint(u: &Ui, hwnd: HWND) {
    let full = RECT { left: 0, top: 0, right: W, bottom: H };
    let _ = u.rt.BindDC(u.mem_dc, &full);
    let _ = u.rt.BeginDraw();
    let _ = u.rt.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));

    let card = D2D1_ROUNDED_RECT {
        rect: D2D_RECT_F {
            left: PAD,
            top: PAD,
            right: W as f32 - PAD,
            bottom: H as f32 - PAD,
        },
        radiusX: RADIUS,
        radiusY: RADIUS,
    };
    u.rt.FillRoundedRectangle(&card, &u.bg);
    u.rt.DrawRoundedRectangle(&card, &u.edge, 1.0, None);

    put(&u.rt, &u.small, "速记 · 按下中文输入法直接打", TEXT_X, 32.0, &u.dim);

    let w = measure(&u.dw, &u.body, &u.text);
    put(&u.rt, &u.body, &u.text, TEXT_X, TEXT_Y, &u.fg);

    // composition string sits after the committed text, in the accent colour
    let w2 = measure(&u.dw, &u.body, &u.preedit);
    put(&u.rt, &u.body, &u.preedit, TEXT_X + w, TEXT_Y, &u.pre);
    if !u.preedit.is_empty() {
        let x = TEXT_X + w;
        let bar = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F { left: x, top: TEXT_Y - 2.0, right: x + w2, bottom: TEXT_Y + 26.0 },
            radiusX: 2.0,
            radiusY: 2.0,
        };
        let _ = u.pre.SetOpacity(0.25);
        u.rt.FillRoundedRectangle(&bar, &u.pre);
    }

    if u.focused && u.blink_on {
        let x = TEXT_X + w + w2 + 1.0;
        let caret = D2D_RECT_F { left: x, top: TEXT_Y - 1.0, right: x + 1.6, bottom: TEXT_Y + 24.0 };
        u.rt.FillRectangle(&caret, &u.fg);
    }

    let _ = u.rt.EndDraw(None, None);

    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    let size = SIZE { cx: W, cy: H };
    let src = POINT { x: 0, y: 0 };
    let _ = UpdateLayeredWindow(hwnd, HDC::default(), Some(&u.origin), Some(&size), u.mem_dc, Some(&src), COLORREF(0), Some(&blend), ULW_ALPHA);
}

/// Ask the IME to hang its candidate window right under the caret.
unsafe fn place_caret(u: &Ui, hwnd: HWND) {
    let himc = ImmGetContext(hwnd);
    if himc.is_invalid() {
        return;
    }
    let w = measure(&u.dw, &u.body, &u.text) + measure(&u.dw, &u.body, &u.preedit);
    let form = COMPOSITIONFORM {
        dwStyle: CFS_POINT,
        ptCurrentPos: POINT { x: (TEXT_X + w) as i32, y: (TEXT_Y + 26.0) as i32 },
        rcArea: RECT::default(),
    };
    let _ = ImmSetCompositionWindow(himc, &form);
    let _ = ImmReleaseContext(hwnd, himc);
}

/// GCS_RESULTSTR / GCS_COMPSTR are UTF-16 and may be longer than one call returns.
unsafe fn composition(hwnd: HWND, flag: IME_COMPOSITION_STRING) -> String {
    let himc = ImmGetContext(hwnd);
    if himc.is_invalid() {
        return String::new();
    }
    let bytes = ImmGetCompositionStringW(himc, flag, None, 0);
    let mut out = String::new();
    if bytes > 0 {
        let mut buf = vec![0u8; bytes as usize];
        let n = ImmGetCompositionStringW(himc, flag, Some(buf.as_mut_ptr() as *mut core::ffi::c_void), bytes as u32);
        if n > 0 {
            let units: Vec<u16> = buf
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            out = String::from_utf16_lossy(&units);
        }
    }
    let _ = ImmReleaseContext(hwnd, himc);
    out
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Ui;
    if raw.is_null() {
        return DefWindowProcW(hwnd, msg, w, l);
    }
    let u = &mut *raw;
    match msg {
        WM_LBUTTONDOWN => {
            let _ = SetFocus(hwnd);
            LRESULT(0)
        }
        WM_SETFOCUS => {
            u.focused = true;
            paint(u, hwnd);
            LRESULT(0)
        }
        WM_KILLFOCUS => {
            u.focused = false;
            paint(u, hwnd);
            LRESULT(0)
        }
        WM_IME_STARTCOMPOSITION => {
            place_caret(u, hwnd);
            LRESULT(0)
        }
        WM_IME_COMPOSITION => {
            let flags = l.0 as u32;
            if flags & GCS_RESULTSTR.0 != 0 {
                let s = composition(hwnd, GCS_RESULTSTR);
                if !s.is_empty() {
                    u.swallow = s.chars().count();
                    u.text.push_str(&s);
                    u.preedit.clear();
                }
            }
            if flags & GCS_COMPSTR.0 != 0 {
                u.preedit = composition(hwnd, GCS_COMPSTR);
                place_caret(u, hwnd);
            }
            paint(u, hwnd);
            LRESULT(0)
        }
        WM_IME_ENDCOMPOSITION => {
            u.preedit.clear();
            paint(u, hwnd);
            LRESULT(0)
        }
        WM_CHAR => {
            let ch = w.0 as u32;
            if u.swallow > 0 {
                u.swallow -= 1; // already taken from GCS_RESULTSTR
            } else if ch == 8 {
                u.text.pop();
            } else if ch >= 32 {
                if let Some(c) = char::from_u32(ch) {
                    u.text.push(c);
                }
            }
            paint(u, hwnd);
            LRESULT(0)
        }
        WM_KEYDOWN if w.0 == 0x1B => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_TIMER => {
            u.blink_on = !u.blink_on;
            paint(u, hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, w, l),
    }
}

pub fn run() -> Result<()> {
    unsafe {
        let hinst = GetModuleHandleW(None)?;
        let class = w!("DaojiProbeIme");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: hinst.into(),
            lpszClassName: class,
            ..Default::default()
        };
        if RegisterClassW(&wc) == 0 {
            return Err(Error::from_win32());
        }
        let origin = POINT { x: 200, y: 200 };
        // layered, but NOT no-activate: this one must take focus and the IME
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            class,
            w!("岛记输入探针"),
            WS_POPUP,
            origin.x,
            origin.y,
            W,
            H,
            None,
            None,
            Some(&HINSTANCE(hinst.0)),
            None,
        )?;

        let mem_dc = CreateCompatibleDC(None);
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: W,
                biHeight: -H,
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
            dpiX: 96.0,
            dpiY: 96.0,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        let rt = factory.CreateDCRenderTarget(&props)?;

        let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
        let family = w!("Microsoft YaHei UI");
        let locale = w!("zh-cn");
        let small = dw.CreateTextFormat(family, None, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, 12.5, locale)?;
        let body = dw.CreateTextFormat(family, None, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, 17.0, locale)?;

        let ui = Box::into_raw(Box::new(Ui {
            mem_dc,
            _dib: dib,
            bg: brush(&rt, 0.06, 0.06, 0.075, 0.97)?,
            edge: brush(&rt, 1.0, 1.0, 1.0, 0.12)?,
            dim: brush(&rt, 0.62, 0.62, 0.68, 1.0)?,
            fg: brush(&rt, 0.96, 0.96, 0.98, 1.0)?,
            pre: brush(&rt, 0.42, 0.72, 1.0, 1.0)?,
            rt,
            dw,
            small,
            body,
            origin,
            text: String::from("下午三点和产品对齐灵动岛内存"),
            preedit: String::new(),
            swallow: 0,
            blink_on: true,
            focused: false,
        }));
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ui as isize);

        paint(&*ui, hwnd);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(hwnd);
        SetTimer(hwnd, 1, 530, None);

        // diagnostics: is the IME reachable at all for this window?
        let himc = ImmGetContext(hwnd);
        println!(
            "daoji-probe ime: ImmGetContext = {} (0 means no IME context attached)",
            if himc.is_invalid() { 0 } else { 1 }
        );
        let _ = ImmReleaseContext(hwnd, himc);
        println!("daoji-probe ime: 点击窗口后用微软拼音输入中文，Esc 退出");

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        println!("daoji-probe ime: exit");
    }
    Ok(())
}
