use crate::desktop::{
    CapturedDesktopImage, DesktopActuator, DesktopFuture, DesktopObserver, DesktopOverlay,
    TakeoverMonitor,
};
use crate::desktop_cross_os::{
    classify_win32_focus_editability, encode_baseline_jpeg_rgb24, named_key_to_win32_vk,
    normalize_win32_virtual_desktop_point, ordered_modifier_keys_down, ordered_modifier_keys_up,
    paint_rgb24_black_boxes, parse_nvidia_smi_vram_mib, parse_win32_keyboard_layout_id,
    run_command_output_bounded, scale_letterbox_rgb24, win32_vk_is_extended, Rgb24Size,
    WINDOWS_SYNTHETIC_EXTRA_INFO,
};
use crate::screen::is_private_window_title;
use autarky_core::desktop::{
    ActionError, CapturePixelRect, DisplayDescriptor, DisplayId, FocusedElementInfo,
    FrameTransform, GlobalCgPoint, GlobalCgRect, KeyModifiers, MouseButton, NamedKey,
    OverlayCommand, OverlayId, OverlayItem, PermissionPosture, PermissionState, VisibleWindowInfo,
    WindowSystem,
};
use autarky_core::fleet::{HaltSource, KillSwitchLatch};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::Duration;
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, COLORREF, ERROR_CLASS_ALREADY_EXISTS, HANDLE, HWND, LPARAM,
    LRESULT, POINT, RECT, WPARAM,
};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreatePen, CreateSolidBrush,
    DeleteDC, DeleteObject, DrawTextW, EndPaint, EnumDisplayMonitors, FillRect, FrameRect, GetDC,
    GetDIBits, GetMonitorInfoW, GetStockObject, InvalidateRect, LineTo, MoveToEx, Rectangle,
    ReleaseDC, SelectObject, SetBkMode, SetTextColor, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    CAPTUREBLT, DIB_RGB_COLORS, DT_LEFT, DT_NOPREFIX, DT_TOP, DT_WORDBREAK, HBITMAP, HBRUSH, HDC,
    HGDIOBJ, HMONITOR, HOLLOW_BRUSH, MONITORINFO, MONITORINFOEXW, PAINTSTRUCT, PS_SOLID, SRCCOPY,
    TRANSPARENT,
};
use windows_sys::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThreadId, OpenProcess, OpenProcessToken,
    QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyboardLayout, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MOUSEEVENTF_ABSOLUTE,
    MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN,
    MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP,
    MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEINPUT, VK_CONTROL, VK_ESCAPE, VK_MENU,
    VK_SHIFT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    EnumWindows, GetClassNameW, GetCursorPos, GetForegroundWindow, GetGUIThreadInfo, GetMessageW,
    GetSystemMetrics, GetWindowLongW, GetWindowRect, GetWindowTextLengthW, GetWindowTextW,
    GetWindowThreadProcessId, IsWindowVisible, PeekMessageW, PostThreadMessageW, RegisterClassExW,
    SendMessageTimeoutW, SetLayeredWindowAttributes, SetWindowDisplayAffinity, SetWindowPos,
    SetWindowsHookExW, ShowWindow, TranslateMessage, UnhookWindowsHookEx, GUITHREADINFO,
    GWL_STYLE, HHOOK, HWND_TOPMOST, KBDLLHOOKSTRUCT, LWA_COLORKEY, MONITORINFOF_PRIMARY, MSG,
    MSLLHOOKSTRUCT, PM_NOREMOVE, SMTO_ABORTIFHUNG, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
    SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW,
    SW_SHOWNOACTIVATE, WDA_EXCLUDEFROMCAPTURE, WHEEL_DELTA, WH_KEYBOARD_LL, WH_MOUSE_LL,
    WM_DESTROY, WM_GETDLGCODE, WM_KEYDOWN, WM_LBUTTONDOWN, WM_MBUTTONDOWN, WM_MOUSEHWHEEL,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_QUIT, WM_RBUTTONDOWN, WM_SYSKEYDOWN, WM_USER,
    WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WS_POPUP,
};
use zeroize::Zeroizing;

const WM_OVERLAY_SYNC: u32 = WM_USER + 42;
const WM_OVERLAY_DESTROY_ALL: u32 = WM_USER + 43;
const OVERLAY_CHROMA_KEY: COLORREF = 0x0000_0000;
const NVIDIA_SMI_TIMEOUT: Duration = Duration::from_secs(3);

struct ScreenDcGuard(HDC);

impl Drop for ScreenDcGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                ReleaseDC(std::ptr::null_mut(), self.0);
            }
        }
    }
}

struct MemDcGuard(HDC);

impl Drop for MemDcGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                DeleteDC(self.0);
            }
        }
    }
}

struct GdiObjGuard(HGDIOBJ);

impl Drop for GdiObjGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                DeleteObject(self.0);
            }
        }
    }
}

struct HandleGuard(HANDLE);

impl Drop for HandleGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

fn wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn utf16_slice_to_string(slice: &[u16]) -> String {
    let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
    String::from_utf16_lossy(&slice[..end])
}

fn window_text(hwnd: HWND) -> String {
    let len = unsafe { GetWindowTextLengthW(hwnd) };
    if len <= 0 {
        return String::new();
    }
    let mut buf = vec![0u16; (len as usize).saturating_add(1)];
    let copied = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
    if copied <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..copied as usize])
}

fn window_class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    let copied = unsafe { GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
    if copied <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..copied as usize])
}

fn process_image_name(pid: u32) -> (String, Option<String>) {
    if pid == 0 {
        return (String::new(), None);
    }
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return (String::new(), None);
    }
    let _guard = HandleGuard(handle);
    let mut buf = vec![0u16; 1024];
    let mut size = buf.len() as u32;
    let ok =
        unsafe { QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut size) };
    if ok == 0 || size == 0 {
        return (String::new(), None);
    }
    let full = String::from_utf16_lossy(&buf[..size as usize]);
    let file_name = Path::new(&full)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(&full);
    let owner = Path::new(file_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(file_name)
        .to_string();
    let bundle = (!file_name.is_empty()).then(|| file_name.to_ascii_lowercase());
    (owner, bundle)
}

fn handle_is_elevated(process: HANDLE) -> Option<bool> {
    let mut token: HANDLE = std::ptr::null_mut();
    let ok = unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) };
    if ok == 0 || token.is_null() {
        return None;
    }
    let _token_guard = HandleGuard(token);
    let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
    let mut ret_len: u32 = 0;
    let info_ok = unsafe {
        GetTokenInformation(
            token,
            TokenElevation,
            &mut elevation as *mut TOKEN_ELEVATION as *mut core::ffi::c_void,
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret_len,
        )
    };
    if info_ok == 0 {
        return None;
    }
    Some(elevation.TokenIsElevated != 0)
}

fn is_foreground_uipi_blocked() -> bool {
    let fg = unsafe { GetForegroundWindow() };
    if fg.is_null() {
        return false;
    }
    let mut fg_pid: u32 = 0;
    unsafe { GetWindowThreadProcessId(fg, &mut fg_pid) };
    if fg_pid == 0 || fg_pid == std::process::id() {
        return false;
    }
    let self_elevated = handle_is_elevated(unsafe { GetCurrentProcess() }).unwrap_or(false);
    if self_elevated {
        return false;
    }
    let fg_proc = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, fg_pid) };
    if fg_proc.is_null() {
        return true;
    }
    let _fg_guard = HandleGuard(fg_proc);
    handle_is_elevated(fg_proc).unwrap_or(true)
}

fn virtual_desktop_bounds() -> (i32, i32, i32, i32) {
    let ox = unsafe { GetSystemMetrics(SM_XVIRTUALSCREEN) };
    let oy = unsafe { GetSystemMetrics(SM_YVIRTUALSCREEN) };
    let w = unsafe { GetSystemMetrics(SM_CXVIRTUALSCREEN) };
    let h = unsafe { GetSystemMetrics(SM_CYVIRTUALSCREEN) };
    (ox, oy, w, h)
}

struct EnumMonitorState {
    displays: Vec<DisplayDescriptor>,
    next_id: u32,
}

unsafe extern "system" fn enum_monitor_cb(
    hmonitor: HMONITOR,
    _hdc: HDC,
    _clip: *mut RECT,
    lparam: LPARAM,
) -> i32 {
    let state = unsafe { &mut *(lparam as *mut EnumMonitorState) };
    let mut info: MONITORINFOEXW = unsafe { std::mem::zeroed() };
    info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
    let ok = unsafe {
        GetMonitorInfoW(
            hmonitor,
            &mut info as *mut MONITORINFOEXW as *mut MONITORINFO,
        )
    };
    if ok == 0 {
        return 1;
    }
    let rc = info.monitorInfo.rcMonitor;
    let pixel_w = (rc.right - rc.left).max(0) as u32;
    let pixel_h = (rc.bottom - rc.top).max(0) as u32;
    if pixel_w == 0 || pixel_h == 0 {
        return 1;
    }
    let mut dpi_x: u32 = 96;
    let mut dpi_y: u32 = 96;
    let hr = unsafe { GetDpiForMonitor(hmonitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) };
    let scale = if hr >= 0 && dpi_x > 0 {
        f64::from(dpi_x) / 96.0
    } else {
        1.0
    };
    let name = utf16_slice_to_string(&info.szDevice);
    let display_name = if name.is_empty() {
        format!("DISPLAY{}", state.next_id)
    } else {
        name
    };
    let is_primary = (info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY) != 0;
    let display_id = DisplayId(state.next_id);
    state.next_id = state.next_id.saturating_add(1);
    state.displays.push(DisplayDescriptor {
        display_id,
        name: display_name,
        is_primary,
        bounds: GlobalCgRect {
            x: f64::from(rc.left),
            y: f64::from(rc.top),
            width: f64::from(pixel_w),
            height: f64::from(pixel_h),
        },
        pixel_width: pixel_w,
        pixel_height: pixel_h,
        scale_factor: scale,
        refresh_hz: None,
    });
    1
}

struct EnumWindowState {
    fg_hwnd: HWND,
    windows: Vec<VisibleWindowInfo>,
}

unsafe extern "system" fn enum_windows_cb(hwnd: HWND, lparam: LPARAM) -> i32 {
    if is_excluded_overlay_hwnd(hwnd) {
        return 1;
    }
    if unsafe { IsWindowVisible(hwnd) } == 0 {
        return 1;
    }
    let mut rc = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    if unsafe { GetWindowRect(hwnd, &mut rc) } == 0 {
        return 1;
    }
    let w = rc.right - rc.left;
    let h = rc.bottom - rc.top;
    if w <= 0 || h <= 0 {
        return 1;
    }
    let state = unsafe { &mut *(lparam as *mut EnumWindowState) };
    let title = window_text(hwnd);
    let mut pid: u32 = 0;
    unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
    let (owner_name, bundle_id) = process_image_name(pid);
    let private_browsing = is_private_window_title(&title);
    state.windows.push(VisibleWindowInfo {
        window_id: hwnd as usize as u64,
        owner_name,
        bundle_id,
        title,
        layer: 0,
        alpha: 1.0,
        bounds: GlobalCgRect {
            x: f64::from(rc.left),
            y: f64::from(rc.top),
            width: f64::from(w),
            height: f64::from(h),
        },
        is_frontmost: hwnd == state.fg_hwnd,
        private_browsing,
    });
    1
}

fn capture_gdi_rgb24(src_x: i32, src_y: i32, src_w: u32, src_h: u32) -> Result<Zeroizing<Vec<u8>>, ActionError> {
    if src_w == 0 || src_h == 0 {
        return Err(ActionError::OutOfBounds);
    }
    let screen_dc = unsafe { GetDC(std::ptr::null_mut()) };
    if screen_dc.is_null() {
        return Err(ActionError::Platform {
            message: "GetDC failed".to_string(),
        });
    }
    let _screen_guard = ScreenDcGuard(screen_dc);

    let mem_dc = unsafe { CreateCompatibleDC(screen_dc) };
    if mem_dc.is_null() {
        return Err(ActionError::Platform {
            message: "CreateCompatibleDC failed".to_string(),
        });
    }
    let _mem_guard = MemDcGuard(mem_dc);

    let hbm: HBITMAP = unsafe { CreateCompatibleBitmap(screen_dc, src_w as i32, src_h as i32) };
    if hbm.is_null() {
        return Err(ActionError::Platform {
            message: "CreateCompatibleBitmap failed".to_string(),
        });
    }
    let _bm_guard = GdiObjGuard(hbm);

    let prev = unsafe { SelectObject(mem_dc, hbm) };
    let blit_ok = unsafe {
        BitBlt(
            mem_dc,
            0,
            0,
            src_w as i32,
            src_h as i32,
            screen_dc,
            src_x,
            src_y,
            SRCCOPY | CAPTUREBLT,
        )
    };
    if blit_ok == 0 {
        unsafe {
            SelectObject(mem_dc, prev);
        }
        return Err(ActionError::Platform {
            message: "BitBlt screen capture failed".to_string(),
        });
    }

    let bgra_len = (src_w as usize)
        .checked_mul(src_h as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| ActionError::Platform {
            message: "gdi capture buffer overflow".to_string(),
        })?;
    let mut bgra = Zeroizing::new(vec![0u8; bgra_len]);
    let mut bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: src_w as i32,
            biHeight: -(src_h as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            biSizeImage: 0,
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        },
        bmiColors: [unsafe { std::mem::zeroed() }],
    };

    let scanlines = unsafe {
        GetDIBits(
            mem_dc,
            hbm,
            0,
            src_h,
            bgra.as_mut_ptr() as *mut core::ffi::c_void,
            &mut bmi,
            DIB_RGB_COLORS,
        )
    };
    unsafe {
        SelectObject(mem_dc, prev);
    }
    if scanlines <= 0 {
        return Err(ActionError::Platform {
            message: "GetDIBits failed".to_string(),
        });
    }

    let rgb_len = (src_w as usize)
        .checked_mul(src_h as usize)
        .and_then(|px| px.checked_mul(3))
        .ok_or_else(|| ActionError::Platform {
            message: "rgb24 buffer overflow".to_string(),
        })?;
    let mut rgb = Zeroizing::new(vec![0u8; rgb_len]);
    for (src_px, dst_px) in bgra
        .as_chunks::<4>()
        .0
        .iter()
        .zip(rgb.as_chunks_mut::<3>().0.iter_mut())
    {
        dst_px[0] = src_px[2];
        dst_px[1] = src_px[1];
        dst_px[2] = src_px[0];
    }
    Ok(rgb)
}

pub struct WindowsDesktopObserver;

impl DesktopObserver for WindowsDesktopObserver {
    fn window_system(&self) -> WindowSystem {
        WindowSystem::Win32Session1
    }

    fn probe_permissions(&self) -> PermissionPosture {
        let elevated_blocked = is_foreground_uipi_blocked();
        PermissionPosture {
            screen_recording: PermissionState::Granted,
            accessibility: PermissionState::Granted,
            post_input: PermissionState::Granted,
            listen_input: PermissionState::Granted,
            portal_remote_desktop: PermissionState::NotApplicable,
            elevated_uipi_restricted: elevated_blocked,
            secure_event_input_active: false,
        }
    }

    fn list_displays(&self) -> Result<Vec<DisplayDescriptor>, ActionError> {
        let mut state = EnumMonitorState {
            displays: Vec::new(),
            next_id: 1,
        };
        let ok = unsafe {
            EnumDisplayMonitors(
                std::ptr::null_mut(),
                std::ptr::null(),
                Some(enum_monitor_cb),
                &mut state as *mut EnumMonitorState as LPARAM,
            )
        };
        if ok == 0 {
            return Err(ActionError::Platform {
                message: "EnumDisplayMonitors failed".to_string(),
            });
        }
        Ok(state.displays)
    }

    fn visible_windows(&self) -> Result<Vec<VisibleWindowInfo>, ActionError> {
        let mut state = EnumWindowState {
            fg_hwnd: unsafe { GetForegroundWindow() },
            windows: Vec::new(),
        };
        let ok = unsafe {
            EnumWindows(
                Some(enum_windows_cb),
                &mut state as *mut EnumWindowState as LPARAM,
            )
        };
        if ok == 0 {
            return Err(ActionError::Platform {
                message: "EnumWindows failed".to_string(),
            });
        }
        Ok(state.windows)
    }

    fn focused_element(&self) -> Result<FocusedElementInfo, ActionError> {
        let fg = unsafe { GetForegroundWindow() };
        if fg.is_null() {
            return Err(ActionError::Platform {
                message: "no foreground window".to_string(),
            });
        }
        let title = window_text(fg);
        let mut pid: u32 = 0;
        let fg_thread = unsafe { GetWindowThreadProcessId(fg, &mut pid) };
        let (app_name, bundle_id) = process_image_name(pid);
        let mut gui = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        let has_gui = fg_thread != 0 && unsafe { GetGUIThreadInfo(fg_thread, &mut gui) } != 0;
        let hwnd_focus = if has_gui && !gui.hwndFocus.is_null() {
            gui.hwndFocus
        } else {
            fg
        };
        let has_caret = has_gui && !gui.hwndCaret.is_null();
        let class_name = window_class_name(hwnd_focus);
        let style = unsafe { GetWindowLongW(hwnd_focus, GWL_STYLE) } as u32;
        let mut dlg_res: usize = 0;
        let dlg_ok = unsafe {
            SendMessageTimeoutW(
                hwnd_focus,
                WM_GETDLGCODE,
                0,
                0,
                SMTO_ABORTIFHUNG,
                100,
                &mut dlg_res,
            )
        };
        let dlg_code = if dlg_ok != 0 { dlg_res as u32 } else { 0 };
        let (role, editability, is_password_field) =
            classify_win32_focus_editability(&class_name, style, has_caret, dlg_code);
        let mut rc = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        let element_bounds = if unsafe { GetWindowRect(hwnd_focus, &mut rc) } != 0
            && rc.right > rc.left
            && rc.bottom > rc.top
        {
            Some(GlobalCgRect {
                x: f64::from(rc.left),
                y: f64::from(rc.top),
                width: f64::from(rc.right - rc.left),
                height: f64::from(rc.bottom - rc.top),
            })
        } else {
            None
        };
        let private_browsing = is_private_window_title(&title);
        Ok(FocusedElementInfo {
            app_name,
            bundle_id,
            window_title: title,
            role: Some(role),
            editability,
            value_preview: None,
            secure_input_enabled: is_password_field,
            element_bounds,
            private_browsing,
        })
    }

    fn cursor_position(&self) -> Option<GlobalCgPoint> {
        let mut pt = POINT { x: 0, y: 0 };
        let ok = unsafe { GetCursorPos(&mut pt) };
        if ok == 0 {
            return None;
        }
        Some(GlobalCgPoint {
            x: f64::from(pt.x),
            y: f64::from(pt.y),
        })
    }

    fn keyboard_layout(&self) -> Option<String> {
        let hkl = unsafe { GetKeyboardLayout(0) };
        let lang_id = ((hkl as usize) & 0xFFFF) as u16;
        if lang_id == 0 {
            return None;
        }
        Some(parse_win32_keyboard_layout_id(lang_id))
    }

    fn is_secure_event_input_enabled(&self) -> bool {
        false
    }

    fn capture_region<'a>(
        &'a self,
        display_id: DisplayId,
        source_rect: Option<GlobalCgRect>,
        out_width: u32,
        out_height: u32,
        black_boxes_px: &'a [CapturePixelRect],
    ) -> DesktopFuture<'a, Result<CapturedDesktopImage, ActionError>> {
        let boxes = black_boxes_px.to_vec();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                let displays = WindowsDesktopObserver.list_displays()?;
                let display = displays
                    .into_iter()
                    .find(|d| d.display_id == display_id)
                    .ok_or(ActionError::DisplayUnavailable { display_id })?;
                let is_crop = source_rect.is_some();
                let rect = match source_rect {
                    Some(req) => req
                        .intersect(display.bounds)
                        .ok_or(ActionError::OutOfBounds)?,
                    None => display.bounds,
                };
                let src_x = rect.x.floor() as i32;
                let src_y = rect.y.floor() as i32;
                let src_w = rect.width.ceil().max(1.0) as u32;
                let src_h = rect.height.ceil().max(1.0) as u32;
                let rgb = capture_gdi_rgb24(src_x, src_y, src_w, src_h)?;
                let target_w = out_width.max(1);
                let target_h = out_height.max(1);
                let (cx, cy, cw, ch) = if is_crop {
                    (0, 0, target_w, target_h)
                } else {
                    let tf = FrameTransform::for_letterboxed_overview(
                        display.bounds,
                        target_w,
                        target_h,
                        display.scale_factor.max(1.0),
                    )
                    .map_err(|_| ActionError::Platform {
                        message: "invalid letterbox transform".to_string(),
                    })?;
                    let c = tf.content_rect_in_encoded;
                    (
                        c.x.round().max(0.0) as u32,
                        c.y.round().max(0.0) as u32,
                        c.width.round().max(1.0) as u32,
                        c.height.round().max(1.0) as u32,
                    )
                };
                let mut scaled = scale_letterbox_rgb24(
                    &rgb,
                    Rgb24Size {
                        width: src_w,
                        height: src_h,
                    },
                    Rgb24Size {
                        width: target_w,
                        height: target_h,
                    },
                    CapturePixelRect {
                        x: cx,
                        y: cy,
                        width: cw,
                        height: ch,
                    },
                );
                paint_rgb24_black_boxes(&mut scaled, target_w, target_h, &boxes);
                let jpeg_bytes = encode_baseline_jpeg_rgb24(&scaled, target_w, target_h)?;
                Ok(CapturedDesktopImage {
                    jpeg_bytes,
                    width: target_w,
                    height: target_h,
                })
            })
            .await
            .map_err(|err| ActionError::Platform {
                message: format!("win32 capture task failed: {err}"),
            })?
        })
    }
}

fn send_inputs(inputs: &[INPUT]) -> Result<(), ActionError> {
    if inputs.is_empty() {
        return Ok(());
    }
    let sent = unsafe {
        SendInput(
            inputs.len() as u32,
            inputs.as_ptr(),
            std::mem::size_of::<INPUT>() as i32,
        )
    };
    if sent != inputs.len() as u32 {
        return Err(ActionError::ElevatedTargetBlocked);
    }
    Ok(())
}

fn mouse_input(dx: i32, dy: i32, mouse_data: u32, flags: u32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: mouse_data,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: WINDOWS_SYNTHETIC_EXTRA_INFO,
            },
        },
    }
}

fn key_input(vk: u16, scan: u16, flags: u32) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: WINDOWS_SYNTHETIC_EXTRA_INFO,
            },
        },
    }
}

fn ensure_not_uipi_blocked() -> Result<(), ActionError> {
    if is_foreground_uipi_blocked() {
        return Err(ActionError::ElevatedTargetBlocked);
    }
    Ok(())
}

fn normalized_point(point: GlobalCgPoint) -> Result<(i32, i32), ActionError> {
    let (ox, oy, vw, vh) = virtual_desktop_bounds();
    normalize_win32_virtual_desktop_point(point, ox, oy, vw, vh)
}

fn win32_modifier_vk(key: NamedKey) -> (u16, u32) {
    match key {
        NamedKey::Command => (named_key_to_win32_vk(NamedKey::Command), KEYEVENTF_EXTENDEDKEY),
        NamedKey::Control => (VK_CONTROL, 0),
        NamedKey::Alt => (VK_MENU, 0),
        NamedKey::Shift => (VK_SHIFT, 0),
        other => {
            let vk = named_key_to_win32_vk(other);
            let ext = if win32_vk_is_extended(vk) {
                KEYEVENTF_EXTENDEDKEY
            } else {
                0
            };
            (vk, ext)
        }
    }
}

pub struct WindowsDesktopActuator;

impl DesktopActuator for WindowsDesktopActuator {
    fn move_pointer(&self, point: GlobalCgPoint) -> Result<(), ActionError> {
        ensure_not_uipi_blocked()?;
        let (dx, dy) = normalized_point(point)?;
        let flags = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK;
        send_inputs(&[mouse_input(dx, dy, 0, flags)])
    }

    fn drag_pointer(&self, point: GlobalCgPoint, _button: MouseButton) -> Result<(), ActionError> {
        self.move_pointer(point)
    }

    fn mouse_button(
        &self,
        point: GlobalCgPoint,
        button: MouseButton,
        is_down: bool,
        _click_count: u8,
    ) -> Result<(), ActionError> {
        if is_down {
            ensure_not_uipi_blocked()?;
        }
        let (dx, dy) = normalized_point(point)?;
        let btn_flag = match (button, is_down) {
            (MouseButton::Left, true) => MOUSEEVENTF_LEFTDOWN,
            (MouseButton::Left, false) => MOUSEEVENTF_LEFTUP,
            (MouseButton::Right, true) => MOUSEEVENTF_RIGHTDOWN,
            (MouseButton::Right, false) => MOUSEEVENTF_RIGHTUP,
            (MouseButton::Middle, true) => MOUSEEVENTF_MIDDLEDOWN,
            (MouseButton::Middle, false) => MOUSEEVENTF_MIDDLEUP,
        };
        let flags = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK | btn_flag;
        send_inputs(&[mouse_input(dx, dy, 0, flags)])
    }

    fn scroll(&self, point: GlobalCgPoint, delta_x: i32, delta_y: i32) -> Result<(), ActionError> {
        ensure_not_uipi_blocked()?;
        let (dx, dy) = normalized_point(point)?;
        let mut batch = Vec::with_capacity(3);
        batch.push(mouse_input(
            dx,
            dy,
            0,
            MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
        ));
        if delta_y != 0 {
            let wheel = delta_y.saturating_mul(WHEEL_DELTA as i32);
            batch.push(mouse_input(0, 0, wheel as u32, MOUSEEVENTF_WHEEL));
        }
        if delta_x != 0 {
            let wheel = delta_x.saturating_mul(WHEEL_DELTA as i32);
            batch.push(mouse_input(0, 0, wheel as u32, MOUSEEVENTF_HWHEEL));
        }
        send_inputs(&batch)
    }

    fn key_event(
        &self,
        key: NamedKey,
        modifiers: KeyModifiers,
        is_down: bool,
    ) -> Result<(), ActionError> {
        if is_down {
            ensure_not_uipi_blocked()?;
        }
        let vk = named_key_to_win32_vk(key);
        let mut flags = 0u32;
        if win32_vk_is_extended(vk) {
            flags |= KEYEVENTF_EXTENDEDKEY;
        }
        if !is_down {
            flags |= KEYEVENTF_KEYUP;
        }
        let mut batch = Vec::with_capacity(5);
        if is_down {
            for mkey in ordered_modifier_keys_down(modifiers) {
                let (mvk, mflags) = win32_modifier_vk(mkey);
                batch.push(key_input(mvk, 0, mflags));
            }
            batch.push(key_input(vk, 0, flags));
        } else {
            batch.push(key_input(vk, 0, flags));
            for mkey in ordered_modifier_keys_up(modifiers) {
                let (mvk, mflags) = win32_modifier_vk(mkey);
                batch.push(key_input(mvk, 0, mflags | KEYEVENTF_KEYUP));
            }
        }
        send_inputs(&batch)
    }

    fn type_utf16_chunk(&self, units: &[u16]) -> Result<(), ActionError> {
        ensure_not_uipi_blocked()?;
        let mut batch = Vec::with_capacity(units.len() * 2);
        for &unit in units {
            batch.push(key_input(0, unit, KEYEVENTF_UNICODE));
            batch.push(key_input(0, unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP));
        }
        send_inputs(&batch)
    }
}

type OverlayItemsMap = Arc<Mutex<HashMap<(DisplayId, OverlayId), OverlayItem>>>;

fn excluded_overlay_hwnds() -> &'static Mutex<HashSet<usize>> {
    static EXCLUDED: OnceLock<Mutex<HashSet<usize>>> = OnceLock::new();
    EXCLUDED.get_or_init(|| Mutex::new(HashSet::new()))
}

fn register_excluded_overlay_hwnd(hwnd: HWND) {
    if let Ok(mut set) = excluded_overlay_hwnds().lock() {
        set.insert(hwnd as usize);
    }
}

fn unregister_excluded_overlay_hwnd(hwnd: usize) {
    if let Ok(mut set) = excluded_overlay_hwnds().lock() {
        set.remove(&hwnd);
    }
}

fn is_excluded_overlay_hwnd(hwnd: HWND) -> bool {
    excluded_overlay_hwnds()
        .lock()
        .map(|set| set.contains(&(hwnd as usize)))
        .unwrap_or(false)
}

thread_local! {
    static OVERLAY_WINDOW_CTX: RefCell<HashMap<usize, (DisplayDescriptor, OverlayItemsMap)>> =
        RefCell::new(HashMap::new());
}

fn rgb_colorref(r: u8, g: u8, b: u8) -> COLORREF {
    u32::from(r) | (u32::from(g) << 8) | (u32::from(b) << 16)
}

unsafe extern "system" fn overlay_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = unsafe { std::mem::zeroed() };
            let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
            if !hdc.is_null() {
                let bg = unsafe { CreateSolidBrush(OVERLAY_CHROMA_KEY) };
                if !bg.is_null() {
                    let _bg_guard = GdiObjGuard(bg);
                    unsafe {
                        FillRect(hdc, &ps.rcPaint, bg);
                    }
                }
                let snapshot = OVERLAY_WINDOW_CTX.with(|ctx| {
                    let (disp, items_map) = ctx.borrow().get(&(hwnd as usize))?.clone();
                    let items: Vec<OverlayItem> = items_map
                        .lock()
                        .ok()?
                        .iter()
                        .filter(|((did, _), _)| *did == disp.display_id)
                        .map(|(_, item)| item.clone())
                        .collect();
                    Some((disp, items))
                });
                if let Some((disp, items)) = snapshot {
                    paint_overlay_items(hdc, &disp, &items);
                }
                unsafe {
                    EndPaint(hwnd, &ps);
                }
            }
            0
        }
        WM_DESTROY => 0,
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn paint_overlay_items(hdc: HDC, disp: &DisplayDescriptor, items: &[OverlayItem]) {
    let origin_x = disp.bounds.x;
    let origin_y = disp.bounds.y;
    unsafe {
        SetBkMode(hdc, TRANSPARENT as i32);
    }
    let accent_pen = unsafe { CreatePen(PS_SOLID, 3, rgb_colorref(56, 189, 248)) };
    let paused_pen = unsafe { CreatePen(PS_SOLID, 3, rgb_colorref(251, 191, 36)) };
    let accent_brush: HBRUSH = unsafe { CreateSolidBrush(rgb_colorref(56, 189, 248)) };
    let bg_brush: HBRUSH = unsafe { CreateSolidBrush(rgb_colorref(18, 22, 30)) };
    let _ap = GdiObjGuard(accent_pen);
    let _pp = GdiObjGuard(paused_pen);
    let _ab = GdiObjGuard(accent_brush);
    let _bb = GdiObjGuard(bg_brush);
    let hollow = unsafe { GetStockObject(HOLLOW_BRUSH) };

    for item in items {
        match item {
            OverlayItem::ControlIndicator {
                label,
                halt_shortcut,
                paused,
            } => {
                let text = format!("{label} | {halt_shortcut}");
                let mut rc = RECT {
                    left: 16,
                    top: 16,
                    right: 460,
                    bottom: 52,
                };
                unsafe {
                    FillRect(hdc, &rc, bg_brush);
                    let border_pen = if *paused { paused_pen } else { accent_pen };
                    let old_p = SelectObject(hdc, border_pen);
                    let old_b = SelectObject(hdc, hollow);
                    Rectangle(hdc, rc.left, rc.top, rc.right, rc.bottom);
                    SelectObject(hdc, old_b);
                    SelectObject(hdc, old_p);
                    SetTextColor(
                        hdc,
                        if *paused {
                            rgb_colorref(251, 191, 36)
                        } else {
                            rgb_colorref(240, 244, 248)
                        },
                    );
                }
                let wtext = wide_null(&text);
                rc.left += 10;
                rc.top += 8;
                unsafe {
                    DrawTextW(
                        hdc,
                        wtext.as_ptr(),
                        -1,
                        &mut rc,
                        DT_LEFT | DT_TOP | DT_NOPREFIX | DT_WORDBREAK,
                    );
                }
            }
            OverlayItem::Callout { anchor, text } => {
                let lx = (anchor.x - origin_x).round() as i32;
                let ly = (anchor.y - origin_y).round() as i32;
                let mut rc = RECT {
                    left: lx,
                    top: ly,
                    right: lx.saturating_add(280),
                    bottom: ly.saturating_add(44),
                };
                let wtext = wide_null(text);
                unsafe {
                    FillRect(hdc, &rc, bg_brush);
                    FrameRect(hdc, &rc, accent_brush);
                    SetTextColor(hdc, rgb_colorref(248, 250, 252));
                    rc.left += 8;
                    rc.top += 6;
                    DrawTextW(
                        hdc,
                        wtext.as_ptr(),
                        -1,
                        &mut rc,
                        DT_LEFT | DT_TOP | DT_NOPREFIX | DT_WORDBREAK,
                    );
                }
            }
            OverlayItem::HighlightBox { rect, label } => {
                let left = (rect.x - origin_x).round() as i32;
                let top = (rect.y - origin_y).round() as i32;
                let right = (rect.x + rect.width - origin_x).round() as i32;
                let bottom = (rect.y + rect.height - origin_y).round() as i32;
                unsafe {
                    let old_p = SelectObject(hdc, accent_pen);
                    let old_b = SelectObject(hdc, hollow);
                    Rectangle(hdc, left, top, right, bottom);
                    SelectObject(hdc, old_b);
                    SelectObject(hdc, old_p);
                }
                if let Some(lbl) = label {
                    let mut rc = RECT {
                        left,
                        top: top.saturating_sub(24),
                        right: left.saturating_add(220),
                        bottom: top,
                    };
                    let wtext = wide_null(lbl);
                    unsafe {
                        FillRect(hdc, &rc, bg_brush);
                        SetTextColor(hdc, rgb_colorref(248, 250, 252));
                        rc.left += 6;
                        rc.top += 2;
                        DrawTextW(
                            hdc,
                            wtext.as_ptr(),
                            -1,
                            &mut rc,
                            DT_LEFT | DT_TOP | DT_NOPREFIX,
                        );
                    }
                }
            }
            OverlayItem::FreehandStroke {
                points,
                stroke_width,
            } => {
                if points.len() < 2 {
                    continue;
                }
                let width = (*stroke_width).round().clamp(1.0, 12.0) as i32;
                let stroke_pen = unsafe { CreatePen(PS_SOLID, width, rgb_colorref(56, 189, 248)) };
                if stroke_pen.is_null() {
                    continue;
                }
                let _sp = GdiObjGuard(stroke_pen);
                unsafe {
                    let old_p = SelectObject(hdc, stroke_pen);
                    let mut prev_pt = POINT { x: 0, y: 0 };
                    let first = points[0];
                    MoveToEx(
                        hdc,
                        (first.x - origin_x).round() as i32,
                        (first.y - origin_y).round() as i32,
                        &mut prev_pt,
                    );
                    for pt in &points[1..] {
                        LineTo(
                            hdc,
                            (pt.x - origin_x).round() as i32,
                            (pt.y - origin_y).round() as i32,
                        );
                    }
                    SelectObject(hdc, old_p);
                }
            }
        }
    }
}

struct OverlayWorker {
    thread_id: u32,
    thread: Option<JoinHandle<()>>,
    items: OverlayItemsMap,
}

fn ensure_overlay_window_for_display(
    disp: &DisplayDescriptor,
    class_name: &[u16],
    windows: &mut HashMap<DisplayId, usize>,
    items: &OverlayItemsMap,
) {
    if let Some(&hwnd_val) = windows.get(&disp.display_id) {
        unsafe {
            InvalidateRect(hwnd_val as HWND, std::ptr::null(), 1);
            SetWindowPos(
                hwnd_val as HWND,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
        return;
    }
    let hinstance = unsafe { GetModuleHandleW(std::ptr::null()) };
    let title = wide_null("autarky-overlay");
    let ex_style =
        WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
    let hwnd = unsafe {
        CreateWindowExW(
            ex_style,
            class_name.as_ptr(),
            title.as_ptr(),
            WS_POPUP,
            disp.bounds.x.round() as i32,
            disp.bounds.y.round() as i32,
            disp.bounds.width.round().max(1.0) as i32,
            disp.bounds.height.round().max(1.0) as i32,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinstance,
            std::ptr::null(),
        )
    };
    if hwnd.is_null() {
        return;
    }
    register_excluded_overlay_hwnd(hwnd);
    OVERLAY_WINDOW_CTX.with(|ctx| {
        ctx.borrow_mut()
            .insert(hwnd as usize, (disp.clone(), Arc::clone(items)));
    });
    windows.insert(disp.display_id, hwnd as usize);
    unsafe {
        SetLayeredWindowAttributes(hwnd, OVERLAY_CHROMA_KEY, 255, LWA_COLORKEY);
        SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
        ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        InvalidateRect(hwnd, std::ptr::null(), 1);
    }
}

fn sync_overlay_windows(
    class_name: &[u16],
    windows: &mut HashMap<DisplayId, usize>,
    items: &OverlayItemsMap,
) {
    let active_displays: HashSet<DisplayId> = items
        .lock()
        .map(|map| map.keys().map(|(d, _)| *d).collect())
        .unwrap_or_default();
    let known_displays = WindowsDesktopObserver.list_displays().unwrap_or_default();
    let stale_keys: Vec<DisplayId> = windows
        .keys()
        .copied()
        .filter(|d| !active_displays.contains(d))
        .collect();
    for key in stale_keys {
        if let Some(h) = windows.remove(&key) {
            OVERLAY_WINDOW_CTX.with(|ctx| {
                ctx.borrow_mut().remove(&h);
            });
            unsafe {
                DestroyWindow(h as HWND);
            }
            unregister_excluded_overlay_hwnd(h);
        }
    }
    for disp in &known_displays {
        if active_displays.contains(&disp.display_id) {
            ensure_overlay_window_for_display(disp, class_name, windows, items);
        }
    }
}

fn destroy_all_overlay_windows(windows: &mut HashMap<DisplayId, usize>) {
    let hwnds: Vec<usize> = windows.drain().map(|(_, h)| h).collect();
    for h in hwnds {
        OVERLAY_WINDOW_CTX.with(|ctx| {
            ctx.borrow_mut().remove(&h);
        });
        unsafe {
            DestroyWindow(h as HWND);
        }
        unregister_excluded_overlay_hwnd(h);
    }
}

fn spawn_overlay_worker() -> Result<OverlayWorker, ActionError> {
    let items: OverlayItemsMap = Arc::new(Mutex::new(HashMap::new()));
    let items_bg = Arc::clone(&items);
    let ready = Arc::new((Mutex::new(None::<u32>), Condvar::new()));
    let ready_bg = Arc::clone(&ready);
    let thread = std::thread::Builder::new()
        .name("autarky-win32-overlay".to_string())
        .spawn(move || {
            let class_name = wide_null("AutarkyOverlayWindowClass");
            let hinstance = unsafe { GetModuleHandleW(std::ptr::null()) };
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: 0,
                lpfnWndProc: Some(overlay_wnd_proc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: hinstance,
                hIcon: std::ptr::null_mut(),
                hCursor: std::ptr::null_mut(),
                hbrBackground: std::ptr::null_mut(),
                lpszMenuName: std::ptr::null(),
                lpszClassName: class_name.as_ptr(),
                hIconSm: std::ptr::null_mut(),
            };
            let atom = unsafe { RegisterClassExW(&wc) };
            let class_ok =
                atom != 0 || unsafe { GetLastError() } == ERROR_CLASS_ALREADY_EXISTS;
            let mut msg: MSG = unsafe { std::mem::zeroed() };
            unsafe {
                PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_NOREMOVE);
            }
            let tid = unsafe { GetCurrentThreadId() };
            {
                let (lock, cvar) = &*ready_bg;
                if let Ok(mut guard) = lock.lock() {
                    *guard = Some(if class_ok { tid } else { 0 });
                    cvar.notify_all();
                }
            }
            if !class_ok {
                return;
            }
            let mut windows: HashMap<DisplayId, usize> = HashMap::new();
            while unsafe { GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) } > 0 {
                if msg.message == WM_OVERLAY_SYNC {
                    sync_overlay_windows(&class_name, &mut windows, &items_bg);
                } else if msg.message == WM_OVERLAY_DESTROY_ALL {
                    destroy_all_overlay_windows(&mut windows);
                } else {
                    unsafe {
                        TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
            }
            destroy_all_overlay_windows(&mut windows);
        })
        .map_err(|err| ActionError::Platform {
            message: format!("failed to spawn win32 overlay thread: {err}"),
        })?;
    let (lock, cvar) = &*ready;
    let mut guard = lock.lock().map_err(|_| ActionError::Platform {
        message: "win32 overlay ready lock poisoned".to_string(),
    })?;
    while guard.is_none() {
        guard = cvar.wait(guard).map_err(|_| ActionError::Platform {
            message: "win32 overlay wait poisoned".to_string(),
        })?;
    }
    let tid = guard.unwrap_or(0);
    if tid == 0 {
        let _ = thread.join();
        return Err(ActionError::Platform {
            message: "RegisterClassExW failed for win32 overlay".to_string(),
        });
    }
    Ok(OverlayWorker {
        thread_id: tid,
        thread: Some(thread),
        items,
    })
}

pub struct WindowsDesktopOverlay {
    inner: Mutex<Option<OverlayWorker>>,
}

impl WindowsDesktopOverlay {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(None),
        }
    }
}

impl Default for WindowsDesktopOverlay {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for WindowsDesktopOverlay {
    fn drop(&mut self) {
        let worker = self.inner.lock().ok().and_then(|mut g| g.take());
        if let Some(mut worker) = worker {
            if let Ok(mut items) = worker.items.lock() {
                items.clear();
            }
            unsafe {
                PostThreadMessageW(worker.thread_id, WM_OVERLAY_DESTROY_ALL, 0, 0);
                PostThreadMessageW(worker.thread_id, WM_QUIT, 0, 0);
            }
            if let Some(handle) = worker.thread.take() {
                let _ = handle.join();
            }
        }
    }
}

impl DesktopOverlay for WindowsDesktopOverlay {
    fn can_render(&self) -> bool {
        unsafe { !GetModuleHandleW(std::ptr::null()).is_null() }
    }

    fn apply(&self, command: &OverlayCommand) -> Result<(), ActionError> {
        let mut guard = self.inner.lock().map_err(|_| ActionError::Platform {
            message: "win32 overlay state poisoned".to_string(),
        })?;
        match command {
            OverlayCommand::Clear { .. }
            | OverlayCommand::ClearDisplay { .. }
            | OverlayCommand::ClearAll => {
                let Some(worker) = guard.as_ref() else {
                    return Ok(());
                };
                let msg = {
                    let mut items = worker.items.lock().map_err(|_| ActionError::Platform {
                        message: "win32 overlay items poisoned".to_string(),
                    })?;
                    match command {
                        OverlayCommand::Clear { display_id, id } => {
                            items.remove(&(*display_id, id.clone()));
                            WM_OVERLAY_SYNC
                        }
                        OverlayCommand::ClearDisplay { display_id } => {
                            items.retain(|(d, _), _| d != display_id);
                            WM_OVERLAY_SYNC
                        }
                        OverlayCommand::ClearAll => {
                            items.clear();
                            WM_OVERLAY_DESTROY_ALL
                        }
                        OverlayCommand::Upsert { .. } => unreachable!(),
                    }
                };
                unsafe {
                    PostThreadMessageW(worker.thread_id, msg, 0, 0);
                }
                Ok(())
            }
            OverlayCommand::Upsert {
                display_id,
                id,
                item,
            } => {
                if guard.is_none() {
                    *guard = Some(spawn_overlay_worker()?);
                }
                let worker = guard.as_ref().expect("overlay worker initialized");
                {
                    let mut items = worker.items.lock().map_err(|_| ActionError::Platform {
                        message: "win32 overlay items poisoned".to_string(),
                    })?;
                    items.insert((*display_id, id.clone()), item.clone());
                }
                unsafe {
                    PostThreadMessageW(worker.thread_id, WM_OVERLAY_SYNC, 0, 0);
                }
                Ok(())
            }
        }
    }
}

struct HookState {
    takeover_gen: Arc<AtomicU64>,
    kill_switch: KillSwitchLatch,
    ctrl_down: AtomicBool,
    alt_down: AtomicBool,
}

static ACTIVE_HOOK_STATE: AtomicPtr<HookState> = AtomicPtr::new(std::ptr::null_mut());

unsafe extern "system" fn low_level_mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 && lparam != 0 {
        let info = unsafe { &*(lparam as *const MSLLHOOKSTRUCT) };
        if info.dwExtraInfo != WINDOWS_SYNTHETIC_EXTRA_INFO {
            let msg = wparam as u32;
            if matches!(
                msg,
                WM_MOUSEMOVE
                    | WM_LBUTTONDOWN
                    | WM_RBUTTONDOWN
                    | WM_MBUTTONDOWN
                    | WM_MOUSEWHEEL
                    | WM_MOUSEHWHEEL
            ) {
                let ptr = ACTIVE_HOOK_STATE.load(Ordering::Acquire);
                if !ptr.is_null() {
                    let state = unsafe { &*ptr };
                    state.takeover_gen.fetch_add(1, Ordering::AcqRel);
                }
            }
        }
    }
    unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) }
}

unsafe extern "system" fn low_level_key_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 && lparam != 0 {
        let info = unsafe { &*(lparam as *const KBDLLHOOKSTRUCT) };
        if info.dwExtraInfo != WINDOWS_SYNTHETIC_EXTRA_INFO {
            let msg = wparam as u32;
            let is_down = matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN);
            let ptr = ACTIVE_HOOK_STATE.load(Ordering::Acquire);
            if !ptr.is_null() {
                let state = unsafe { &*ptr };
                match info.vkCode as u16 {
                    VK_CONTROL | 0xA2 | 0xA3 => {
                        state.ctrl_down.store(is_down, Ordering::Release);
                    }
                    VK_MENU | 0xA4 | 0xA5 => {
                        state.alt_down.store(is_down, Ordering::Release);
                    }
                    VK_ESCAPE if is_down => {
                        if state.ctrl_down.load(Ordering::Acquire)
                            && state.alt_down.load(Ordering::Acquire)
                        {
                            state.kill_switch.trip(HaltSource::LocalHotkey);
                        }
                        state.takeover_gen.fetch_add(1, Ordering::AcqRel);
                    }
                    _ if is_down => {
                        state.takeover_gen.fetch_add(1, Ordering::AcqRel);
                    }
                    _ => {}
                }
            }
        }
    }
    unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) }
}

pub struct WindowsTakeoverMonitor {
    thread_id: u32,
    thread: Option<JoinHandle<()>>,
}

impl WindowsTakeoverMonitor {
    pub fn start(
        takeover_gen: Arc<AtomicU64>,
        kill_switch: KillSwitchLatch,
    ) -> Result<Self, ActionError> {
        let raw = Box::into_raw(Box::new(HookState {
            takeover_gen,
            kill_switch,
            ctrl_down: AtomicBool::new(false),
            alt_down: AtomicBool::new(false),
        }));
        if ACTIVE_HOOK_STATE
            .compare_exchange(
                std::ptr::null_mut(),
                raw,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_err()
        {
            unsafe {
                drop(Box::from_raw(raw));
            }
            return Err(ActionError::Platform {
                message: "win32 takeover monitor already active".to_string(),
            });
        }
        let ready = Arc::new((Mutex::new(None::<u32>), Condvar::new()));
        let ready_bg = Arc::clone(&ready);
        let thread = match std::thread::Builder::new()
            .name("autarky-win32-hooks".to_string())
            .spawn(move || {
                let hmod = unsafe { GetModuleHandleW(std::ptr::null()) };
                let mouse_hook: HHOOK =
                    unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(low_level_mouse_proc), hmod, 0) };
                let key_hook: HHOOK =
                    unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(low_level_key_proc), hmod, 0) };
                let mut msg: MSG = unsafe { std::mem::zeroed() };
                unsafe {
                    PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_NOREMOVE);
                }
                let tid = unsafe { GetCurrentThreadId() };
                let ok = !mouse_hook.is_null() && !key_hook.is_null();
                {
                    let (lock, cvar) = &*ready_bg;
                    if let Ok(mut guard) = lock.lock() {
                        *guard = Some(if ok { tid } else { 0 });
                        cvar.notify_all();
                    }
                }
                if ok {
                    while unsafe { GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) } > 0 {
                        unsafe {
                            TranslateMessage(&msg);
                            DispatchMessageW(&msg);
                        }
                    }
                }
                if !mouse_hook.is_null() {
                    unsafe {
                        UnhookWindowsHookEx(mouse_hook);
                    }
                }
                if !key_hook.is_null() {
                    unsafe {
                        UnhookWindowsHookEx(key_hook);
                    }
                }
            }) {
            Ok(thread) => thread,
            Err(err) => {
                let prev = ACTIVE_HOOK_STATE.swap(std::ptr::null_mut(), Ordering::AcqRel);
                if !prev.is_null() {
                    unsafe {
                        drop(Box::from_raw(prev));
                    }
                }
                return Err(ActionError::Platform {
                    message: format!("failed to spawn win32 hook thread: {err}"),
                });
            }
        };
        let (lock, cvar) = &*ready;
        let mut guard = match lock.lock() {
            Ok(g) => g,
            Err(_) => {
                let _ = thread.join();
                let prev = ACTIVE_HOOK_STATE.swap(std::ptr::null_mut(), Ordering::AcqRel);
                if !prev.is_null() {
                    unsafe {
                        drop(Box::from_raw(prev));
                    }
                }
                return Err(ActionError::Platform {
                    message: "win32 hook ready lock poisoned".to_string(),
                });
            }
        };
        while guard.is_none() {
            guard = match cvar.wait(guard) {
                Ok(g) => g,
                Err(_) => {
                    let _ = thread.join();
                    let prev = ACTIVE_HOOK_STATE.swap(std::ptr::null_mut(), Ordering::AcqRel);
                    if !prev.is_null() {
                        unsafe {
                            drop(Box::from_raw(prev));
                        }
                    }
                    return Err(ActionError::Platform {
                        message: "win32 hook wait poisoned".to_string(),
                    });
                }
            };
        }
        let thread_id = guard.unwrap_or(0);
        drop(guard);
        if thread_id == 0 {
            let _ = thread.join();
            let prev = ACTIVE_HOOK_STATE.swap(std::ptr::null_mut(), Ordering::AcqRel);
            if !prev.is_null() {
                unsafe {
                    drop(Box::from_raw(prev));
                }
            }
            return Err(ActionError::Platform {
                message: "SetWindowsHookExW failed".to_string(),
            });
        }
        Ok(Self {
            thread_id,
            thread: Some(thread),
        })
    }
}

impl TakeoverMonitor for WindowsTakeoverMonitor {
    fn stop(&self) {
        unsafe {
            PostThreadMessageW(self.thread_id, WM_QUIT, 0, 0);
        }
    }
}

impl Drop for WindowsTakeoverMonitor {
    fn drop(&mut self) {
        self.stop();
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
        let prev = ACTIVE_HOOK_STATE.swap(std::ptr::null_mut(), Ordering::AcqRel);
        if !prev.is_null() {
            unsafe {
                drop(Box::from_raw(prev));
            }
        }
    }
}

pub fn probe_windows_host_ram_and_vram_gib() -> (f32, f32) {
    let mut mem: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    mem.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    let ram_gib = if unsafe { GlobalMemoryStatusEx(&mut mem) } != 0 {
        (mem.ullTotalPhys as f64 / (1024.0 * 1024.0 * 1024.0)) as f32
    } else {
        0.0
    };
    let vram_gib = run_command_output_bounded(
        "nvidia-smi",
        &["--query-gpu=memory.total", "--format=csv,noheader,nounits"],
        NVIDIA_SMI_TIMEOUT,
        true,
    )
    .ok()
    .and_then(|bytes| parse_nvidia_smi_vram_mib(&String::from_utf8_lossy(&bytes)))
    .unwrap_or(0.0);
    (ram_gib, vram_gib)
}
