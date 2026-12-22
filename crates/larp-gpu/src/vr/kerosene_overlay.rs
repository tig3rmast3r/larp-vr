//! Captures ViceHook's Direct2D desktop overlay window (used by Kerosene)
//! and uploads it to an OpenXR quad layer when visible so the menu renders
//! inside the headset with source-alpha transparency.
//!
//! Zero GPU/VRAM overhead when Kerosene is not installed or its menu is closed.

use std::ffi::c_void;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_BARRIER_ACCESS_COMMON, D3D12_BOX, D3D12_HEAP_FLAG_NONE, D3D12_HEAP_PROPERTIES,
    D3D12_HEAP_TYPE_UPLOAD, D3D12_PLACED_SUBRESOURCE_FOOTPRINT, D3D12_RESOURCE_BARRIER,
    D3D12_RESOURCE_BARRIER_0, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
    D3D12_RESOURCE_BARRIER_FLAG_NONE, D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
    D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_BUFFER, D3D12_RESOURCE_FLAG_NONE,
    D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST,
    D3D12_RESOURCE_STATE_GENERIC_READ, D3D12_RESOURCE_TRANSITION_BARRIER,
    D3D12_SUBRESOURCE_FOOTPRINT, D3D12_TEXTURE_COPY_LOCATION, D3D12_TEXTURE_COPY_LOCATION_0,
    D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT, D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
    D3D12_TEXTURE_DATA_PITCH_ALIGNMENT, D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ID3D12Device,
    ID3D12GraphicsCommandList, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS,
    DeleteDC, DeleteObject, GetDC, HBITMAP, ReleaseDC, SelectObject,
};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GWL_EXSTYLE, GetClientRect, GetWindowLongW, GetWindowThreadProcessId,
    IsWindow, IsWindowVisible, WS_EX_LAYERED, WS_EX_TRANSPARENT,
};
use windows::core::BOOL;

#[link(name = "user32")]
unsafe extern "system" {
    fn PrintWindow(hwnd: HWND, hdc_blt: windows::Win32::Graphics::Gdi::HDC, n_flags: u32) -> BOOL;
}

const PW_RENDERFULLCONTENT: u32 = 2;
const POLL_INTERVAL: Duration = Duration::from_millis(66); // ~15 Hz while open
const SEARCH_INTERVAL: Duration = Duration::from_millis(750);

static FOUND_HWND: AtomicIsize = AtomicIsize::new(0);

struct EnumCtx {
    pid: u32,
    found: isize,
    best_area: i64,
}

unsafe extern "system" fn enum_windows_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx = unsafe { &mut *(lparam.0 as *mut EnumCtx) };
    let mut win_pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut win_pid)) };
    if win_pid != ctx.pid {
        return BOOL(1);
    }
    if unsafe { !IsWindowVisible(hwnd).as_bool() } {
        return BOOL(1);
    }
    let ex = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } as u32;
    if (ex & WS_EX_LAYERED.0) == 0 || (ex & WS_EX_TRANSPARENT.0) == 0 {
        return BOOL(1);
    }
    let mut rc = RECT::default();
    if unsafe { GetClientRect(hwnd, &mut rc) }.is_err() {
        return BOOL(1);
    }
    let w = (rc.right - rc.left) as i64;
    let h = (rc.bottom - rc.top) as i64;
    if w >= 320 && h >= 200 && w * h > ctx.best_area {
        ctx.best_area = w * h;
        ctx.found = hwnd.0 as isize;
    }
    BOOL(1)
}

fn find_vicehook_overlay() -> Option<HWND> {
    let cached = FOUND_HWND.load(Ordering::Relaxed);
    if cached != 0 {
        let h = HWND(cached as *mut c_void);
        if unsafe { IsWindow(Some(h)).as_bool() && IsWindowVisible(h).as_bool() } {
            return Some(h);
        }
        FOUND_HWND.store(0, Ordering::Relaxed);
    }
    let mut ctx = EnumCtx {
        pid: unsafe { GetCurrentProcessId() },
        found: 0,
        best_area: 0,
    };
    unsafe {
        let _ = EnumWindows(Some(enum_windows_cb), LPARAM(&mut ctx as *mut EnumCtx as isize));
    }
    if ctx.found != 0 {
        FOUND_HWND.store(ctx.found, Ordering::Relaxed);
        super::vr_log(&format!(
            "vr: Kerosene/ViceHook overlay window detected (HWND={:#x})",
            ctx.found
        ));
        Some(HWND(ctx.found as *mut c_void))
    } else {
        None
    }
}

fn kerosene_installed() -> bool {
    let Some(exe) = std::env::current_exe().ok() else {
        return false;
    };
    exe.parent()
        .map(|d| d.join("mods").join("Kerosene.asi").is_file())
        .unwrap_or(false)
}

pub struct KeroseneOverlayState {
    installed: bool,
    last_search: Instant,
    last_poll: Instant,
    visible: bool,
    width: u32,
    height: u32,
    bgra: Vec<u8>,
    upload_buf: Option<ID3D12Resource>,
    upload_cap: u64,
    logged_capture_ok: bool,
    logged_empty: bool,
    empty_since: Option<Instant>,
    // Keep DIB reusable to avoid churn during capture.
    dib_w: u32,
    dib_h: u32,
    dib_bmp: HBITMAP,
    dib_bits: *mut u8,
}

unsafe impl Send for KeroseneOverlayState {}

impl Default for KeroseneOverlayState {
    fn default() -> Self {
        Self {
            installed: kerosene_installed(),
            last_search: Instant::now() - SEARCH_INTERVAL,
            last_poll: Instant::now() - POLL_INTERVAL,
            visible: false,
            width: 0,
            height: 0,
            bgra: Vec::new(),
            upload_buf: None,
            upload_cap: 0,
            logged_capture_ok: false,
            logged_empty: false,
            empty_since: None,
            dib_w: 0,
            dib_h: 0,
            dib_bmp: HBITMAP::default(),
            dib_bits: std::ptr::null_mut(),
        }
    }
}

impl Drop for KeroseneOverlayState {
    fn drop(&mut self) {
        if !self.dib_bmp.0.is_null() {
            unsafe {
                let _ = DeleteObject(self.dib_bmp.into());
            }
            self.dib_bmp = HBITMAP::default();
            self.dib_bits = std::ptr::null_mut();
        }
    }
}

impl KeroseneOverlayState {
    pub fn visible(&self) -> bool {
        self.visible && self.width > 0 && self.height > 0
    }

    pub fn dims(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    fn ensure_dib(&mut self, w: u32, h: u32) -> bool {
        if self.dib_w == w && self.dib_h == h && !self.dib_bits.is_null() {
            return true;
        }
        if !self.dib_bmp.0.is_null() {
            unsafe {
                let _ = DeleteObject(self.dib_bmp.into());
            }
            self.dib_bmp = HBITMAP::default();
            self.dib_bits = std::ptr::null_mut();
        }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: -(h as i32), // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            bmiColors: [Default::default(); 1],
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let screen_dc = unsafe { GetDC(None) };
        let bmp = unsafe { CreateDIBSection(Some(screen_dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) };
        unsafe { ReleaseDC(None, screen_dc) };
        match bmp {
            Ok(hb) if !hb.0.is_null() && !bits.is_null() => {
                self.dib_w = w;
                self.dib_h = h;
                self.dib_bmp = hb;
                self.dib_bits = bits.cast::<u8>();
                true
            }
            _ => false,
        }
    }

    /// Captures ViceHook's overlay window if due (~15 Hz). Returns `true` when
    /// fresh non-empty BGRA pixels were captured and should be uploaded.
    pub fn poll(&mut self) -> bool {
        if !self.installed {
            return false;
        }
        let now = Instant::now();
        if now.duration_since(self.last_poll) < POLL_INTERVAL {
            return false;
        }
        self.last_poll = now;

        let hwnd = if FOUND_HWND.load(Ordering::Relaxed) != 0
            || now.duration_since(self.last_search) >= SEARCH_INTERVAL
        {
            self.last_search = now;
            find_vicehook_overlay()
        } else {
            None
        };
        let Some(hwnd) = hwnd else {
            self.visible = false;
            if super::kerosene_menu_open() {
                super::set_kerosene_menu_open(false);
                super::vr_log("vr: Kerosene menu nav=false (overlay window hidden)");
            }
            return false;
        };

        let mut rc = RECT::default();
        if unsafe { GetClientRect(hwnd, &mut rc) }.is_err() {
            self.visible = false;
            super::set_kerosene_menu_open(false);
            return false;
        }
        let w = (rc.right - rc.left).max(0) as u32;
        let h = (rc.bottom - rc.top).max(0) as u32;
        if w < 64 || h < 64 || w > 3840 || h > 2160 {
            self.visible = false;
            super::set_kerosene_menu_open(false);
            return false;
        }
        if !self.ensure_dib(w, h) {
            self.visible = false;
            super::set_kerosene_menu_open(false);
            return false;
        }

        let len = (w as usize) * (h as usize) * 4;
        unsafe {
            std::ptr::write_bytes(self.dib_bits, 0, len);
        }
        let screen_dc = unsafe { GetDC(None) };
        let mem_dc = unsafe { CreateCompatibleDC(Some(screen_dc)) };
        unsafe { ReleaseDC(None, screen_dc) };
        if mem_dc.0.is_null() {
            self.visible = false;
            super::set_kerosene_menu_open(false);
            return false;
        }
        let old = unsafe { SelectObject(mem_dc, self.dib_bmp.into()) };
        let ok = unsafe { PrintWindow(hwnd, mem_dc, PW_RENDERFULLCONTENT).as_bool() };
        unsafe {
            let _ = SelectObject(mem_dc, old);
            let _ = DeleteDC(mem_dc);
        }
        if !ok {
            self.visible = false;
            super::set_kerosene_menu_open(false);
            return false;
        }

        let src = unsafe { std::slice::from_raw_parts(self.dib_bits, len) };
        // Fast check: detect whether anything is drawn on the overlay AND
        // distinguish the solid Kerosene menu panel from small corner toasts/HUDs
        // by counting filled pixels (and max single-column vertical coverage).
        let mut any_alpha = false;
        let mut any_rgb = false;
        let mut total_samples: u32 = 0;
        let mut filled_samples: u32 = 0;
        let mut max_col_filled: u32 = 0;
        let row_bytes = (w as usize) * 4;
        let y_step = (h / 96).max(1) as usize;
        let x_step = (w / 64).max(1) as usize;
        let mut y_count = 0u32;
        let mut y0 = 0usize;
        while y0 < h as usize {
            y_count += 1;
            y0 += y_step;
        }
        let col_total = y_count.max(1);
        let mut x = 0usize;
        while x < w as usize {
            let mut col_filled = 0u32;
            let mut y = 0usize;
            while y < h as usize {
                let i = y * row_bytes + x * 4;
                total_samples += 1;
                if src[i + 3] > 2 {
                    any_alpha = true;
                    filled_samples += 1;
                    col_filled += 1;
                } else if (src[i] | src[i + 1] | src[i + 2]) > 4 {
                    any_rgb = true;
                    filled_samples += 1;
                    col_filled += 1;
                }
                y += y_step;
            }
            if col_filled > max_col_filled {
                max_col_filled = col_filled;
            }
            x += x_step;
        }
        if !any_alpha && !any_rgb {
            self.visible = false;
            let empty_t = *self.empty_since.get_or_insert(now);
            if now.duration_since(empty_t) >= Duration::from_millis(300)
                && super::kerosene_menu_open()
            {
                super::set_kerosene_menu_open(false);
                super::vr_log("vr: Kerosene menu nav=false (overlay empty)");
            }
            if !self.logged_empty {
                self.logged_empty = true;
            }
            return false;
        }
        self.empty_since = None;
        let pct_total = filled_samples * 100 / total_samples.max(1);
        let pct_col = max_col_filled * 100 / col_total;
        // Kerosene's menu is a solid vertical panel (~10-25% of screen area, ~40-90% of a column).
        let menu_likely_open = pct_col >= 35 && pct_total >= 5;
        if menu_likely_open != super::kerosene_menu_open() {
            super::set_kerosene_menu_open(menu_likely_open);
            super::vr_log(&format!(
                "vr: Kerosene menu nav={menu_likely_open} (col={pct_col}%, total={pct_total}%)"
            ));
        }

        self.bgra.resize(len, 0);
        self.bgra.copy_from_slice(src);
        // If Direct2D/PrintWindow left alpha=0 on opaque RGB pixels, derive alpha from luminance.
        if !any_alpha && any_rgb {
            for px in self.bgra.chunks_exact_mut(4) {
                let m = px[0].max(px[1]).max(px[2]);
                px[3] = if m > 4 { 235 } else { 0 };
            }
        }
        self.width = w;
        self.height = h;
        self.visible = true;
        if !self.logged_capture_ok {
            self.logged_capture_ok = true;
            super::vr_log(&format!(
                "vr: Kerosene overlay captured ({w}x{h}, alpha={any_alpha}) -> OpenXR quad layer active"
            ));
        }
        true
    }

    /// Uploads the latest captured BGRA pixels into `dst_tex` (OpenXR quad swapchain image).
    pub fn upload_to(
        &mut self,
        dev: &ID3D12Device,
        list: &ID3D12GraphicsCommandList,
        dst_tex: &ID3D12Resource,
        dst_fmt: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
    ) -> Result<(), String> {
        let w = self.width;
        let h = self.height;
        if w == 0 || h == 0 || self.bgra.is_empty() {
            return Ok(());
        }
        let align = D3D12_TEXTURE_DATA_PITCH_ALIGNMENT as usize;
        let src_pitch = (w as usize) * 4;
        let row_pitch = src_pitch.next_multiple_of(align);
        let needed = (row_pitch * (h as usize)) as u64;

        if self.upload_buf.is_none() || self.upload_cap < needed {
            let cap = needed.next_multiple_of(65536);
            let heap = D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_UPLOAD,
                ..Default::default()
            };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: cap,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_UNKNOWN,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: D3D12_RESOURCE_FLAG_NONE,
                ..Default::default()
            };
            let mut buf: Option<ID3D12Resource> = None;
            unsafe {
                dev.CreateCommittedResource(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_RESOURCE_STATE_GENERIC_READ,
                    None,
                    &mut buf,
                )
                .map_err(|e| format!("kerosene upload buffer: {e}"))?;
            }
            self.upload_buf = buf;
            self.upload_cap = cap;
        }

        let buf = self.upload_buf.as_ref().ok_or("missing upload buffer")?;
        let mut mapped: *mut c_void = std::ptr::null_mut();
        unsafe {
            buf.Map(0, None, Some(&mut mapped))
                .map_err(|e| format!("kerosene upload Map: {e}"))?;
        }
        let swap_rb = dst_fmt.0 == 28 || dst_fmt.0 == 29;
        let dst = mapped.cast::<u8>();
        for row in 0..(h as usize) {
            let src_row = &self.bgra[row * src_pitch..(row + 1) * src_pitch];
            unsafe {
                let d_row = dst.add(row * row_pitch);
                if swap_rb {
                    for (i, px) in src_row.chunks_exact(4).enumerate() {
                        let o = d_row.add(i * 4);
                        *o = px[2];
                        *o.add(1) = px[1];
                        *o.add(2) = px[0];
                        *o.add(3) = px[3];
                    }
                } else {
                    std::ptr::copy_nonoverlapping(src_row.as_ptr(), d_row, src_pitch);
                }
            }
        }
        unsafe { buf.Unmap(0, None) };

        let _ = D3D12_BARRIER_ACCESS_COMMON;
        let _ = DXGI_FORMAT_B8G8R8A8_UNORM;
        let to_copy = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    pResource: unsafe { std::mem::transmute_copy(dst_tex) },
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: D3D12_RESOURCE_STATE_COMMON,
                    StateAfter: D3D12_RESOURCE_STATE_COPY_DEST,
                }),
            },
        };
        let to_common = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    pResource: unsafe { std::mem::transmute_copy(dst_tex) },
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: D3D12_RESOURCE_STATE_COPY_DEST,
                    StateAfter: D3D12_RESOURCE_STATE_COMMON,
                }),
            },
        };
        let src_loc = D3D12_TEXTURE_COPY_LOCATION {
            pResource: unsafe { std::mem::transmute_copy(buf) },
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: 0,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: dst_fmt,
                        Width: w,
                        Height: h,
                        Depth: 1,
                        RowPitch: row_pitch as u32,
                    },
                },
            },
        };
        let dst_loc = D3D12_TEXTURE_COPY_LOCATION {
            pResource: unsafe { std::mem::transmute_copy(dst_tex) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
        };
        let src_box = D3D12_BOX { left: 0, top: 0, front: 0, right: w, bottom: h, back: 1 };
        unsafe {
            list.ResourceBarrier(&[to_copy]);
            list.CopyTextureRegion(&dst_loc, 0, 0, 0, &src_loc, Some(&src_box));
            list.ResourceBarrier(&[to_common]);
        }
        Ok(())
    }
}
