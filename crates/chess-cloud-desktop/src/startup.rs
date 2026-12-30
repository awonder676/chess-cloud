//! Short-lived, non-interactive library view.
use std::ptr::{null, null_mut};
use windows_sys::{
    core::w,
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM},
        Graphics::Gdi::*,
        UI::{
            Shell::{DefSubclassProc, SetWindowSubclass},
            WindowsAndMessaging::*,
        },
    },
};

struct Paint {
    dpi: i32,
    light: bool,
    width: i32,
    height: i32,
    pixels: Option<Vec<u8>>,
}

pub struct Preview(HWND, Box<Paint>);

impl Preview {
    // Called on the window thread while the parent is alive.
    pub fn show(
        parent: isize,
        scale: f64,
        light: bool,
        cache: Option<&crate::snapshot::Cache>,
    ) -> Option<Self> {
        unsafe {
            let parent = parent as HWND;
            let mut rect = RECT::default();
            if GetClientRect(parent, &mut rect) == 0 || rect.right <= 0 || rect.bottom <= 0 {
                return None;
            }
            // Keep the bitmap on a separate surface while WebView2 starts painting.
            let create = |style| {
                CreateWindowExW(
                    style,
                    w!("STATIC"),
                    null(),
                    WS_CHILD | WS_DISABLED,
                    0,
                    0,
                    rect.right,
                    rect.bottom,
                    parent,
                    null_mut(),
                    null_mut(),
                    null(),
                )
            };
            let mut hwnd = create(WS_EX_LAYERED);
            if !hwnd.is_null() && SetLayeredWindowAttributes(hwnd, 0, 255, LWA_ALPHA) == 0 {
                DestroyWindow(hwnd);
                hwnd = null_mut();
            }
            if hwnd.is_null() {
                hwnd = create(0);
            }
            if hwnd.is_null() {
                return None;
            }
            let preview = Self(
                hwnd,
                Box::new(Paint {
                    dpi: (scale * 96.0).round() as i32,
                    light,
                    width: rect.right,
                    height: rect.bottom,
                    pixels: cache.and_then(|c| c.load(rect.right, rect.bottom)),
                }),
            );
            // The allocation stays fixed until Drop destroys the child on this thread.
            if SetWindowSubclass(hwnd, Some(handler), 1, &*preview.1 as *const Paint as usize) == 0
            {
                return None;
            }
            preview.raise();
            preview.repaint();
            Some(preview)
        }
    }

    pub fn raise(&self) {
        unsafe {
            // Wry's child can otherwise erase the preview as it first becomes visible.
            let sibling = GetWindow(self.0, GW_HWNDPREV);
            if !sibling.is_null() && IsWindowVisible(sibling) == 0 {
                let style = GetWindowLongPtrW(sibling, GWL_STYLE);
                SetWindowLongPtrW(sibling, GWL_STYLE, style | WS_CLIPSIBLINGS as isize);
            }
            SetWindowPos(
                self.0,
                HWND_TOP,
                0,
                0,
                0,
                0,
                SWP_SHOWWINDOW | SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    }

    pub fn repaint(&self) {
        unsafe {
            InvalidateRect(self.0, null(), 0);
            UpdateWindow(self.0);
        }
    }
}

impl Drop for Preview {
    fn drop(&mut self) {
        unsafe {
            DestroyWindow(self.0);
        }
    }
}

unsafe extern "system" fn handler(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    _: usize,
    style: usize,
) -> LRESULT {
    match msg {
        WM_ERASEBKGND => return 1,
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            if !dc.is_null() {
                let paint = &*(style as *const Paint);
                if !paint.blit(dc) {
                    draw(hwnd, dc, paint.dpi, paint.light);
                }
            }
            EndPaint(hwnd, &ps);
        }
        _ => return DefSubclassProc(hwnd, msg, wp, lp),
    }
    0
}

impl Paint {
    unsafe fn blit(&self, dc: HDC) -> bool {
        let Some(pixels) = &self.pixels else {
            return false;
        };
        let mut info = BITMAPINFO::default();
        info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        info.bmiHeader.biWidth = self.width;
        info.bmiHeader.biHeight = -self.height;
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        SetDIBitsToDevice(
            dc,
            0,
            0,
            self.width as u32,
            self.height as u32,
            0,
            0,
            0,
            self.height as u32,
            pixels.as_ptr().cast(),
            &info,
            DIB_RGB_COLORS,
        ) != 0
    }
}

unsafe fn draw(hwnd: HWND, dc: HDC, dpi: i32, light: bool) {
    let mut bounds = RECT::default();
    GetClientRect(hwnd, &mut bounds);
    let px = |v: i32| (v * dpi + 48) / 96;
    let color = |dark: u32, pale: u32| {
        let rgb = if light { pale } else { dark };
        rgb.swap_bytes() >> 8 // GDI COLORREF
    };
    let fill = |left, top, right, bottom, rgb| {
        let rect = RECT {
            left,
            top,
            right,
            bottom,
        };
        SetDCBrushColor(dc, rgb);
        FillRect(dc, &rect, GetStockObject(DC_BRUSH));
    };
    let ink = color(0xededed, 0x111827);
    let muted = color(0x9a9a9a, 0x5a6472);
    let line = color(0x2e2e2e, 0xcfd5df);
    let sidebar = color(0x161616, 0xf3f5f8);
    let (width, height) = (bounds.right, bounds.bottom);
    fill(0, 0, width, height, color(0x1b1b1b, 0xffffff));
    fill(0, 0, width, px(38), color(0x171717, 0xf3f5f8));
    fill(0, px(39), width, px(70), color(0x161616, 0xedf0f4));
    fill(0, px(71), px(219), height, sidebar);
    fill(px(219), px(71), px(220), height, line);
    fill(px(220), px(71), width, px(107), color(0x1f1f1f, 0xf0f2f5));
    for y in [38, 70, 107] {
        fill(0, px(y), width, px(y) + 1, line);
    }

    SetBkMode(dc, TRANSPARENT as i32);
    let label = |x, y, size, weight, rgb, text: &str| {
        let font = CreateFontW(
            -px(size),
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            1,
            0,
            0,
            5,
            0,
            w!("Segoe UI"),
        );
        let old = SelectObject(dc, font);
        SetTextColor(dc, rgb);
        let chars: Vec<u16> = text.encode_utf16().collect();
        TextOutW(dc, px(x), px(y), chars.as_ptr(), chars.len() as i32);
        SelectObject(dc, old);
        DeleteObject(font);
    };
    // Resource 1 in talon.rc. LoadIcon returns a shared handle.
    let instance = GetWindowLongPtrW(hwnd, GWLP_HINSTANCE);
    let app_icon = LoadIconW(instance as _, 1usize as _);
    if !app_icon.is_null() {
        DrawIconEx(
            dc,
            px(10),
            px(7),
            app_icon,
            px(24),
            px(24),
            0,
            null_mut(),
            DI_NORMAL,
        );
    }
    label(40, 8, 16, 700, ink, "Talon");
    fill(px(10), px(42), px(132), px(67), color(0x203351, 0xdbeafe));
    label(22, 46, 12, 600, color(0x93c5fd, 0x1d4ed8), "All Databases");
    label(10, 80, 13, 600, ink, "Library");
    label(230, 80, 13, 700, ink, "My Databases");
    label(234, 120, 13, 400, muted, "Loading databases…");
    for (y, text) in [
        (145, "All Databases"),
        (173, "Recent Games"),
        (201, "Recent Databases"),
    ] {
        label(32, y, 12, 400, muted, text);
    }
}
