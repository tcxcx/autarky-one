use crate::desktop::{
    CapturedDesktopImage, DesktopActuator, DesktopFuture, DesktopObserver, DesktopOverlay,
    TakeoverMonitor,
};
use autarky_core::desktop::{
    ActionError, CapturePixelRect, DisplayDescriptor, DisplayId, FocusEditability,
    FocusedElementInfo, GlobalCgPoint, GlobalCgRect, KeyModifiers, MouseButton, NamedKey,
    OverlayCommand, PermissionPosture, PermissionState, VisibleWindowInfo, WindowSystem,
};
use autarky_core::fleet::{HaltSource, KillSwitchLatch};
use serde::Deserialize;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use tokio::sync::oneshot;
use zeroize::Zeroizing;

type CaptureCallback = extern "C" fn(*mut c_void, *const u8, usize, i32);
type TakeoverCallback = extern "C" fn(*mut c_void);
type TapReadyCallback = extern "C" fn(*mut c_void, i32);

extern "C" {
    fn autarky_macos_is_gui_session() -> bool;
    fn autarky_macos_app_init_accessory();
    fn autarky_macos_app_run();
    fn autarky_macos_app_stop();
    fn autarky_macos_display_config_gen() -> u64;
    fn autarky_macos_free_str(ptr: *mut u8, len: usize);
    fn autarky_macos_is_secure_event_input_enabled() -> bool;
    fn autarky_macos_probe_permissions_json(out_ptr: *mut *mut u8, out_len: *mut usize) -> bool;
    fn autarky_macos_list_displays_json(out_ptr: *mut *mut u8, out_len: *mut usize) -> bool;
    fn autarky_macos_visible_windows_json(out_ptr: *mut *mut u8, out_len: *mut usize) -> bool;
    fn autarky_macos_focused_element_json(out_ptr: *mut *mut u8, out_len: *mut usize) -> bool;
    fn autarky_macos_cursor_pos(out_x: *mut f64, out_y: *mut f64) -> bool;
    fn autarky_macos_keyboard_layout_json(out_ptr: *mut *mut u8, out_len: *mut usize) -> bool;
    fn autarky_macos_capture_display(
        display_id: u32,
        has_source_rect: bool,
        src_x: f64,
        src_y: f64,
        src_w: f64,
        src_h: f64,
        out_w: i32,
        out_h: i32,
        jpeg_quality: f64,
        black_boxes_ptr: *const u32,
        black_boxes_count: usize,
        ctx: *mut c_void,
        callback: CaptureCallback,
    );
    fn autarky_macos_hid_move(x: f64, y: f64) -> i32;
    fn autarky_macos_hid_mouse_drag(x: f64, y: f64, button: u8) -> i32;
    fn autarky_macos_hid_mouse_button(
        x: f64,
        y: f64,
        button: u8,
        is_down: bool,
        click_count: i64,
    ) -> i32;
    fn autarky_macos_hid_scroll(x: f64, y: f64, delta_x: i32, delta_y: i32) -> i32;
    fn autarky_macos_hid_key(key_code: u16, flags: u64, is_down: bool) -> i32;
    fn autarky_macos_hid_type_utf16(units: *const u16, len: usize) -> i32;
    fn autarky_macos_overlay_apply_json(json_ptr: *const u8, json_len: usize) -> i32;
    fn autarky_macos_event_tap_create(
        ctx: *mut c_void,
        on_takeover: TakeoverCallback,
        on_hotkey: TakeoverCallback,
    ) -> *mut c_void;
    fn autarky_macos_event_tap_run_handle(
        handle_ptr: *mut c_void,
        ready_ctx: *mut c_void,
        on_ready: TapReadyCallback,
    ) -> i32;
    fn autarky_macos_event_tap_stop_handle(handle_ptr: *mut c_void);
    fn autarky_macos_event_tap_destroy_handle(handle_ptr: *mut c_void);
}

pub fn is_gui_session() -> bool {
    unsafe { autarky_macos_is_gui_session() }
}

pub fn init_app_accessory() {
    unsafe { autarky_macos_app_init_accessory() }
}

pub fn run_app_loop() {
    unsafe { autarky_macos_app_run() }
}

pub fn stop_app_loop() {
    unsafe { autarky_macos_app_stop() }
}

pub fn display_config_generation() -> u64 {
    unsafe { autarky_macos_display_config_gen() }
}

struct OwnedSwiftString {
    ptr: *mut u8,
    len: usize,
}

impl OwnedSwiftString {
    fn as_bytes(&self) -> &[u8] {
        if self.ptr.is_null() || self.len == 0 {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
        }
    }
}

impl Drop for OwnedSwiftString {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe { autarky_macos_free_str(self.ptr, self.len) }
        }
    }
}

fn call_json_fn(
    f: unsafe extern "C" fn(*mut *mut u8, *mut usize) -> bool,
) -> Result<OwnedSwiftString, ActionError> {
    let mut ptr: *mut u8 = std::ptr::null_mut();
    let mut len: usize = 0;
    let ok = unsafe { f(&mut ptr, &mut len) };
    if !ok {
        return Err(ActionError::Platform {
            message: "macos bridge returned json failure".to_string(),
        });
    }
    Ok(OwnedSwiftString { ptr, len })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawPermissions {
    screen_capture: bool,
    accessibility: bool,
    post_event: bool,
    listen_event: bool,
    secure_event_input: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawRect {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawDisplay {
    display_id: u32,
    name: String,
    is_primary: bool,
    bounds: RawRect,
    pixel_width: u32,
    pixel_height: u32,
    scale_factor: f64,
    refresh_hz: Option<u16>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawWindow {
    window_id: u64,
    owner_name: String,
    bundle_id: Option<String>,
    title: String,
    layer: i32,
    alpha: f32,
    bounds: RawRect,
    is_frontmost: bool,
    private_browsing: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawFocusedElement {
    app_name: String,
    bundle_id: Option<String>,
    window_title: String,
    role: Option<String>,
    editability: String,
    value_preview: Option<String>,
    secure_input_enabled: bool,
    element_bounds: Option<RawRect>,
    private_browsing: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawKeyboardLayout {
    input_source_id: Option<String>,
}

struct CaptureContext {
    tx: oneshot::Sender<Result<Zeroizing<Vec<u8>>, ActionError>>,
}

extern "C" fn capture_trampoline(
    ctx: *mut c_void,
    bytes_ptr: *const u8,
    bytes_len: usize,
    err_code: i32,
) {
    let boxed = unsafe { Box::from_raw(ctx as *mut CaptureContext) };
    let res = if err_code != 0 {
        Err(match err_code {
            1 => ActionError::PermissionDenied {
                permission: "screen_recording".to_string(),
            },
            3 => ActionError::Platform {
                message: "display not found in ScreenCaptureKit".to_string(),
            },
            _ => ActionError::Platform {
                message: format!("macos screen capture failed with code {err_code}"),
            },
        })
    } else if bytes_ptr.is_null() || bytes_len == 0 {
        Err(ActionError::Platform {
            message: "macos screen capture returned empty buffer".to_string(),
        })
    } else {
        let slice = unsafe { std::slice::from_raw_parts(bytes_ptr, bytes_len) };
        let mut owned = Zeroizing::new(Vec::with_capacity(bytes_len));
        owned.extend_from_slice(slice);
        Ok(owned)
    };
    let _ = boxed.tx.send(res);
}

pub fn capture_display_in_memory(
    display_id: DisplayId,
    source_rect: Option<GlobalCgRect>,
    out_width: u32,
    out_height: u32,
    jpeg_quality: f64,
    black_boxes_px: &[CapturePixelRect],
) -> DesktopFuture<'static, Result<CapturedDesktopImage, ActionError>> {
    let mut packed: Vec<u32> = Vec::with_capacity(black_boxes_px.len() * 4);
    for r in black_boxes_px {
        packed.push(r.x);
        packed.push(r.y);
        packed.push(r.width);
        packed.push(r.height);
    }
    let (has_sr, sx, sy, sw, sh) = match source_rect {
        Some(r) => (true, r.x, r.y, r.width, r.height),
        None => (false, 0.0, 0.0, 0.0, 0.0),
    };
    let (tx, rx) = oneshot::channel();
    let ctx = Box::into_raw(Box::new(CaptureContext { tx })) as *mut c_void;
    let boxes_ptr = if packed.is_empty() {
        std::ptr::null()
    } else {
        packed.as_ptr()
    };
    unsafe {
        autarky_macos_capture_display(
            display_id.0,
            has_sr,
            sx,
            sy,
            sw,
            sh,
            i32::try_from(out_width.max(1)).unwrap_or(1),
            i32::try_from(out_height.max(1)).unwrap_or(1),
            jpeg_quality,
            boxes_ptr,
            black_boxes_px.len(),
            ctx,
            capture_trampoline,
        );
    }
    drop(packed);
    Box::pin(async move {
        let jpeg_bytes = rx.await.map_err(|_| ActionError::Platform {
            message: "macos screen capture callback dropped".to_string(),
        })??;
        Ok(CapturedDesktopImage {
            jpeg_bytes,
            width: out_width,
            height: out_height,
        })
    })
}

pub struct MacOsDesktopObserver;

impl DesktopObserver for MacOsDesktopObserver {
    fn window_system(&self) -> WindowSystem {
        if is_gui_session() {
            WindowSystem::MacOsAqua
        } else {
            WindowSystem::Headless
        }
    }

    fn probe_permissions(&self) -> PermissionPosture {
        let Ok(raw_str) = call_json_fn(autarky_macos_probe_permissions_json) else {
            return PermissionPosture::default();
        };
        let Ok(raw) = serde_json::from_slice::<RawPermissions>(raw_str.as_bytes()) else {
            return PermissionPosture::default();
        };
        let to_state = |granted: bool| {
            if granted {
                PermissionState::Granted
            } else {
                PermissionState::Denied
            }
        };
        PermissionPosture {
            screen_recording: to_state(raw.screen_capture),
            accessibility: to_state(raw.accessibility),
            post_input: to_state(raw.post_event),
            listen_input: to_state(raw.listen_event),
            portal_remote_desktop: PermissionState::NotApplicable,
            elevated_uipi_restricted: false,
            secure_event_input_active: raw.secure_event_input,
        }
    }

    fn list_displays(&self) -> Result<Vec<DisplayDescriptor>, ActionError> {
        let raw_str = call_json_fn(autarky_macos_list_displays_json)?;
        let raw: Vec<RawDisplay> =
            serde_json::from_slice(raw_str.as_bytes()).map_err(|err| ActionError::Platform {
                message: format!("invalid display json: {err}"),
            })?;
        Ok(raw
            .into_iter()
            .map(|d| DisplayDescriptor {
                display_id: DisplayId(d.display_id),
                name: d.name,
                is_primary: d.is_primary,
                bounds: GlobalCgRect {
                    x: d.bounds.x,
                    y: d.bounds.y,
                    width: d.bounds.width,
                    height: d.bounds.height,
                },
                pixel_width: d.pixel_width,
                pixel_height: d.pixel_height,
                scale_factor: d.scale_factor,
                refresh_hz: d.refresh_hz,
            })
            .collect())
    }

    fn visible_windows(&self) -> Result<Vec<VisibleWindowInfo>, ActionError> {
        let raw_str = call_json_fn(autarky_macos_visible_windows_json)?;
        let raw: Vec<RawWindow> =
            serde_json::from_slice(raw_str.as_bytes()).map_err(|err| ActionError::Platform {
                message: format!("invalid visible windows json: {err}"),
            })?;
        Ok(raw
            .into_iter()
            .map(|w| VisibleWindowInfo {
                window_id: w.window_id,
                owner_name: w.owner_name,
                bundle_id: w.bundle_id,
                title: w.title,
                layer: w.layer,
                alpha: w.alpha,
                bounds: GlobalCgRect {
                    x: w.bounds.x,
                    y: w.bounds.y,
                    width: w.bounds.width,
                    height: w.bounds.height,
                },
                is_frontmost: w.is_frontmost,
                private_browsing: w.private_browsing,
            })
            .collect())
    }

    fn focused_element(&self) -> Result<FocusedElementInfo, ActionError> {
        let raw_str = call_json_fn(autarky_macos_focused_element_json)?;
        let raw: RawFocusedElement =
            serde_json::from_slice(raw_str.as_bytes()).map_err(|err| ActionError::Platform {
                message: format!("invalid focused element json: {err}"),
            })?;
        let editability = match raw.editability.as_str() {
            "editable" => FocusEditability::Editable,
            "non_editable" => FocusEditability::NonEditable,
            _ => FocusEditability::Unknown,
        };
        Ok(FocusedElementInfo {
            app_name: raw.app_name,
            bundle_id: raw.bundle_id,
            window_title: raw.window_title,
            role: raw.role,
            editability,
            value_preview: raw.value_preview,
            secure_input_enabled: raw.secure_input_enabled,
            element_bounds: raw.element_bounds.map(|b| GlobalCgRect {
                x: b.x,
                y: b.y,
                width: b.width,
                height: b.height,
            }),
            private_browsing: raw.private_browsing,
        })
    }

    fn cursor_position(&self) -> Option<GlobalCgPoint> {
        let mut x = 0.0f64;
        let mut y = 0.0f64;
        if unsafe { autarky_macos_cursor_pos(&mut x, &mut y) } {
            Some(GlobalCgPoint { x, y })
        } else {
            None
        }
    }

    fn keyboard_layout(&self) -> Option<String> {
        let raw_str = call_json_fn(autarky_macos_keyboard_layout_json).ok()?;
        let raw: RawKeyboardLayout = serde_json::from_slice(raw_str.as_bytes()).ok()?;
        raw.input_source_id
    }

    fn is_secure_event_input_enabled(&self) -> bool {
        unsafe { autarky_macos_is_secure_event_input_enabled() }
    }

    fn capture_region<'a>(
        &'a self,
        display_id: DisplayId,
        source_rect: Option<GlobalCgRect>,
        out_width: u32,
        out_height: u32,
        black_boxes_px: &'a [CapturePixelRect],
    ) -> DesktopFuture<'a, Result<CapturedDesktopImage, ActionError>> {
        capture_display_in_memory(
            display_id,
            source_rect,
            out_width,
            out_height,
            0.80,
            black_boxes_px,
        )
    }
}

fn map_hid_code(code: i32) -> Result<(), ActionError> {
    match code {
        0 => Ok(()),
        1 => Err(ActionError::PermissionDenied {
            permission: "post_input".to_string(),
        }),
        2 => Err(ActionError::SecureInputActive),
        other => Err(ActionError::Platform {
            message: format!("macos hid call failed with code {other}"),
        }),
    }
}

fn macos_virtual_keycode(key: NamedKey) -> u16 {
    match key {
        NamedKey::Enter => 36,
        NamedKey::Tab => 48,
        NamedKey::Escape => 53,
        NamedKey::Backspace => 51,
        NamedKey::Delete => 117,
        NamedKey::Space => 49,
        NamedKey::Up => 126,
        NamedKey::Down => 125,
        NamedKey::Left => 123,
        NamedKey::Right => 124,
        NamedKey::Home => 115,
        NamedKey::End => 119,
        NamedKey::PageUp => 116,
        NamedKey::PageDown => 121,
        NamedKey::F1 => 122,
        NamedKey::F2 => 120,
        NamedKey::F3 => 99,
        NamedKey::F4 => 118,
        NamedKey::F5 => 96,
        NamedKey::F6 => 97,
        NamedKey::F7 => 98,
        NamedKey::F8 => 100,
        NamedKey::F9 => 101,
        NamedKey::F10 => 109,
        NamedKey::F11 => 103,
        NamedKey::F12 => 111,
        NamedKey::Command => 55,
        NamedKey::Control => 59,
        NamedKey::Alt => 58,
        NamedKey::Shift => 56,
        NamedKey::KeyA => 0,
        NamedKey::KeyB => 11,
        NamedKey::KeyC => 8,
        NamedKey::KeyD => 2,
        NamedKey::KeyE => 14,
        NamedKey::KeyF => 3,
        NamedKey::KeyG => 5,
        NamedKey::KeyH => 4,
        NamedKey::KeyI => 34,
        NamedKey::KeyJ => 38,
        NamedKey::KeyK => 40,
        NamedKey::KeyL => 37,
        NamedKey::KeyM => 46,
        NamedKey::KeyN => 45,
        NamedKey::KeyO => 31,
        NamedKey::KeyP => 35,
        NamedKey::KeyQ => 12,
        NamedKey::KeyR => 15,
        NamedKey::KeyS => 1,
        NamedKey::KeyT => 17,
        NamedKey::KeyU => 32,
        NamedKey::KeyV => 9,
        NamedKey::KeyW => 13,
        NamedKey::KeyX => 7,
        NamedKey::KeyY => 16,
        NamedKey::KeyZ => 6,
        NamedKey::Digit0 => 29,
        NamedKey::Digit1 => 18,
        NamedKey::Digit2 => 19,
        NamedKey::Digit3 => 20,
        NamedKey::Digit4 => 21,
        NamedKey::Digit5 => 23,
        NamedKey::Digit6 => 22,
        NamedKey::Digit7 => 26,
        NamedKey::Digit8 => 28,
        NamedKey::Digit9 => 25,
    }
}

fn macos_modifier_flags(modifiers: KeyModifiers) -> u64 {
    let mut flags = 0u64;
    if modifiers.shift {
        flags |= 1 << 17;
    }
    if modifiers.control {
        flags |= 1 << 18;
    }
    if modifiers.alt {
        flags |= 1 << 19;
    }
    if modifiers.command {
        flags |= 1 << 20;
    }
    flags
}

pub struct MacOsDesktopActuator;

impl DesktopActuator for MacOsDesktopActuator {
    fn move_pointer(&self, point: GlobalCgPoint) -> Result<(), ActionError> {
        map_hid_code(unsafe { autarky_macos_hid_move(point.x, point.y) })
    }

    fn drag_pointer(&self, point: GlobalCgPoint, button: MouseButton) -> Result<(), ActionError> {
        let code = match button {
            MouseButton::Left => 0,
            MouseButton::Right => 1,
            MouseButton::Middle => 2,
        };
        map_hid_code(unsafe { autarky_macos_hid_mouse_drag(point.x, point.y, code) })
    }

    fn mouse_button(
        &self,
        point: GlobalCgPoint,
        button: MouseButton,
        is_down: bool,
        click_count: u8,
    ) -> Result<(), ActionError> {
        let code = match button {
            MouseButton::Left => 0,
            MouseButton::Right => 1,
            MouseButton::Middle => 2,
        };
        map_hid_code(unsafe {
            autarky_macos_hid_mouse_button(
                point.x,
                point.y,
                code,
                is_down,
                i64::from(click_count.max(1)),
            )
        })
    }

    fn scroll(&self, point: GlobalCgPoint, delta_x: i32, delta_y: i32) -> Result<(), ActionError> {
        map_hid_code(unsafe { autarky_macos_hid_scroll(point.x, point.y, delta_x, delta_y) })
    }

    fn key_event(
        &self,
        key: NamedKey,
        modifiers: KeyModifiers,
        is_down: bool,
    ) -> Result<(), ActionError> {
        let key_code = macos_virtual_keycode(key);
        let flags = macos_modifier_flags(modifiers);
        map_hid_code(unsafe { autarky_macos_hid_key(key_code, flags, is_down) })
    }

    fn type_utf16_chunk(&self, units: &[u16]) -> Result<(), ActionError> {
        if units.is_empty() {
            return Ok(());
        }
        map_hid_code(unsafe { autarky_macos_hid_type_utf16(units.as_ptr(), units.len()) })
    }
}

pub struct MacOsDesktopOverlay;

impl DesktopOverlay for MacOsDesktopOverlay {
    fn can_render(&self) -> bool {
        is_gui_session()
    }

    fn apply(&self, command: &OverlayCommand) -> Result<(), ActionError> {
        let encoded = serde_json::to_vec(command).map_err(|err| ActionError::Platform {
            message: format!("overlay serialize failed: {err}"),
        })?;
        let code = unsafe { autarky_macos_overlay_apply_json(encoded.as_ptr(), encoded.len()) };
        match code {
            0 => Ok(()),
            2 => Err(ActionError::Platform {
                message: "overlay unavailable in headless or uninitialized GUI session"
                    .to_string(),
            }),
            other => Err(ActionError::Platform {
                message: format!("overlay apply failed with code {other}"),
            }),
        }
    }
}

struct TapContext {
    takeover_gen: Arc<AtomicU64>,
    kill_switch: KillSwitchLatch,
}

extern "C" fn on_takeover_cb(ctx: *mut c_void) {
    if ctx.is_null() {
        return;
    }
    let state = unsafe { &*(ctx as *const TapContext) };
    state.takeover_gen.fetch_add(1, Ordering::AcqRel);
}

extern "C" fn on_hotkey_cb(ctx: *mut c_void) {
    if ctx.is_null() {
        return;
    }
    let state = unsafe { &*(ctx as *const TapContext) };
    state.kill_switch.trip(HaltSource::LocalHotkey);
    state.takeover_gen.fetch_add(1, Ordering::AcqRel);
}

struct TapReadySignal {
    state: std::sync::Mutex<Option<i32>>,
    cvar: std::sync::Condvar,
}

extern "C" fn on_tap_ready_cb(ctx: *mut c_void, status: i32) {
    if ctx.is_null() {
        return;
    }
    let signal = unsafe { &*(ctx as *const TapReadySignal) };
    if let Ok(mut guard) = signal.state.lock() {
        if guard.is_none() {
            *guard = Some(status);
            signal.cvar.notify_all();
        }
    }
}

struct TapHandlePtr(*mut c_void);

unsafe impl Send for TapHandlePtr {}
unsafe impl Sync for TapHandlePtr {}

pub struct MacOsTakeoverMonitor {
    tap_handle: TapHandlePtr,
    ctx_ptr: *mut TapContext,
    thread: Option<JoinHandle<()>>,
}

unsafe impl Send for MacOsTakeoverMonitor {}
unsafe impl Sync for MacOsTakeoverMonitor {}

impl MacOsTakeoverMonitor {
    pub fn start(
        takeover_gen: Arc<AtomicU64>,
        kill_switch: KillSwitchLatch,
    ) -> Result<Self, ActionError> {
        let perms = MacOsDesktopObserver.probe_permissions();
        if perms.listen_input != PermissionState::Granted {
            return Err(ActionError::PermissionDenied {
                permission: "listen_input".to_string(),
            });
        }
        let ctx_ptr = Box::into_raw(Box::new(TapContext {
            takeover_gen,
            kill_switch,
        }));
        let raw_handle = unsafe {
            autarky_macos_event_tap_create(ctx_ptr as *mut c_void, on_takeover_cb, on_hotkey_cb)
        };
        let tap_handle = TapHandlePtr(raw_handle);
        let ready = Arc::new(TapReadySignal {
            state: std::sync::Mutex::new(None),
            cvar: std::sync::Condvar::new(),
        });
        let ready_thread = Arc::clone(&ready);
        let handle_usize = raw_handle as usize;

        let thread = match std::thread::Builder::new()
            .name("autarky-macos-event-tap".to_string())
            .spawn(move || {
                let code = unsafe {
                    autarky_macos_event_tap_run_handle(
                        handle_usize as *mut c_void,
                        Arc::as_ptr(&ready_thread) as *mut c_void,
                        on_tap_ready_cb,
                    )
                };
                if let Ok(mut guard) = ready_thread.state.lock() {
                    if guard.is_none() {
                        *guard = Some(code);
                        ready_thread.cvar.notify_all();
                    }
                }
            }) {
            Ok(t) => t,
            Err(err) => {
                unsafe {
                    autarky_macos_event_tap_destroy_handle(tap_handle.0);
                    drop(Box::from_raw(ctx_ptr));
                }
                return Err(ActionError::Platform {
                    message: format!("failed to spawn event tap thread: {err}"),
                });
            }
        };

        let status = {
            let mut guard = ready.state.lock().expect("tap ready lock poisoned");
            while guard.is_none() {
                guard = ready.cvar.wait(guard).expect("tap ready wait poisoned");
            }
            guard.unwrap_or(3)
        };
        if status != 0 {
            unsafe { autarky_macos_event_tap_stop_handle(tap_handle.0) };
            let _ = thread.join();
            unsafe {
                autarky_macos_event_tap_destroy_handle(tap_handle.0);
                drop(Box::from_raw(ctx_ptr));
            }
            return Err(match status {
                1 => ActionError::PermissionDenied {
                    permission: "listen_input".to_string(),
                },
                _ => ActionError::Platform {
                    message: format!("macos event tap failed with code {status}"),
                },
            });
        }

        Ok(Self {
            tap_handle,
            ctx_ptr,
            thread: Some(thread),
        })
    }
}

impl TakeoverMonitor for MacOsTakeoverMonitor {
    fn stop(&self) {
        unsafe { autarky_macos_event_tap_stop_handle(self.tap_handle.0) }
    }
}

impl Drop for MacOsTakeoverMonitor {
    fn drop(&mut self) {
        unsafe { autarky_macos_event_tap_stop_handle(self.tap_handle.0) }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
        unsafe {
            autarky_macos_event_tap_destroy_handle(self.tap_handle.0);
            drop(Box::from_raw(self.ctx_ptr));
        }
    }
}
