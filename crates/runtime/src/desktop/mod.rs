use autarky_core::desktop::{
    ActionError, CapturePixelRect, DesktopAction, DesktopActionResult, DesktopTarget,
    DisplayDescriptor, DisplayId, FocusedElementInfo, GlobalCgPoint, GlobalCgRect, KeyModifiers,
    MouseButton, NamedKey, ObservationMeta, OverlayCommand, PermissionPosture, SessionBootId,
    VisibleWindowInfo, WindowSystem,
};
use autarky_core::secrecy::RedactedFrame;
use rand_core::{OsRng, RngCore};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use zeroize::Zeroizing;

#[cfg(any(test, feature = "test-support"))]
pub mod fake;
#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "macos")]
pub mod macos;
pub mod session;
#[cfg(target_os = "windows")]
pub mod windows;

#[cfg(any(test, feature = "test-support"))]
pub use fake::FakeDesktopHost;
#[cfg(target_os = "linux")]
pub use linux::probe_linux_vram_gib;
pub use session::{HeldInputGuard, LocalDesktopExecutor, SpokeDesktopSession};
#[cfg(feature = "mesh")]
pub use session::MeshDesktopExecutor;
#[cfg(target_os = "windows")]
pub use windows::{probe_windows_host_ram_and_vram_gib, WindowsTakeoverMonitor};

pub type DesktopFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub struct CapturedDesktopImage {
    pub jpeg_bytes: Zeroizing<Vec<u8>>,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ObservedFramePayload {
    pub frame: RedactedFrame,
    pub meta: ObservationMeta,
    pub visible_windows: Vec<VisibleWindowInfo>,
    pub focused_private_browsing: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct DesktopCapabilitiesSnapshot {
    pub window_system: Option<WindowSystem>,
    pub session_boot_id: Option<SessionBootId>,
    pub displays: Vec<DisplayDescriptor>,
    pub can_capture_screen: bool,
    pub can_inject_input: bool,
    pub can_render_overlay: bool,
    pub keyboard_layout: Option<String>,
    pub permissions: PermissionPosture,
}

pub trait DesktopObserver: Send + Sync {
    fn window_system(&self) -> WindowSystem;
    fn probe_permissions(&self) -> PermissionPosture;
    fn list_displays(&self) -> Result<Vec<DisplayDescriptor>, ActionError>;
    fn visible_windows(&self) -> Result<Vec<VisibleWindowInfo>, ActionError>;
    fn focused_element(&self) -> Result<FocusedElementInfo, ActionError>;
    fn cursor_position(&self) -> Option<GlobalCgPoint>;
    fn keyboard_layout(&self) -> Option<String>;
    fn is_secure_event_input_enabled(&self) -> bool;
    fn capture_region<'a>(
        &'a self,
        display_id: DisplayId,
        source_rect: Option<GlobalCgRect>,
        out_width: u32,
        out_height: u32,
        black_boxes_px: &'a [CapturePixelRect],
    ) -> DesktopFuture<'a, Result<CapturedDesktopImage, ActionError>>;
}

pub trait DesktopActuator: Send + Sync {
    fn move_pointer(&self, point: GlobalCgPoint) -> Result<(), ActionError>;
    fn drag_pointer(&self, point: GlobalCgPoint, button: MouseButton) -> Result<(), ActionError>;
    fn mouse_button(
        &self,
        point: GlobalCgPoint,
        button: MouseButton,
        is_down: bool,
        click_count: u8,
    ) -> Result<(), ActionError>;
    fn scroll(&self, point: GlobalCgPoint, delta_x: i32, delta_y: i32) -> Result<(), ActionError>;
    fn key_event(
        &self,
        key: NamedKey,
        modifiers: KeyModifiers,
        is_down: bool,
    ) -> Result<(), ActionError>;
    fn type_utf16_chunk(&self, units: &[u16]) -> Result<(), ActionError>;
}

pub trait DesktopOverlay: Send + Sync {
    fn can_render(&self) -> bool;
    fn apply(&self, command: &OverlayCommand) -> Result<(), ActionError>;
}

pub trait TakeoverMonitor: Send + Sync {
    fn stop(&self);
}

pub trait DesktopExecutor: Send + Sync {
    fn probe_capabilities(
        &self,
    ) -> DesktopFuture<'_, Result<DesktopCapabilitiesSnapshot, ActionError>>;

    fn observe_display<'a>(
        &'a self,
        target: &'a DesktopTarget,
        crop: Option<GlobalCgRect>,
        max_width: u32,
        max_height: u32,
    ) -> DesktopFuture<'a, Result<ObservedFramePayload, ActionError>>;

    fn inspect_focus<'a>(
        &'a self,
        target: &'a DesktopTarget,
    ) -> DesktopFuture<'a, Result<FocusedElementInfo, ActionError>>;

    fn execute_action<'a>(
        &'a self,
        target: &'a DesktopTarget,
        action: DesktopAction,
    ) -> DesktopFuture<'a, Result<DesktopActionResult, ActionError>>;

    fn update_overlay<'a>(
        &'a self,
        target: &'a DesktopTarget,
        command: OverlayCommand,
    ) -> DesktopFuture<'a, Result<(), ActionError>>;
}

pub fn mint_session_boot_id() -> SessionBootId {
    let mut raw = [0u8; 16];
    OsRng.fill_bytes(&mut raw);
    let mut hex = String::with_capacity(32);
    for b in raw {
        hex.push_str(&format!("{b:02x}"));
    }
    SessionBootId::parse(&hex).expect("minted hex session boot id is valid")
}

pub fn unix_time_ms() -> u64 {
    u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
    )
    .unwrap_or(u64::MAX)
}

pub fn is_gui_session() -> bool {
    #[cfg(target_os = "macos")]
    {
        macos::is_gui_session()
    }
    #[cfg(target_os = "linux")]
    {
        !matches!(linux::detect_window_system(), WindowSystem::Headless)
    }
    #[cfg(target_os = "windows")]
    {
        true
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        false
    }
}

pub fn init_macos_app_accessory() {
    #[cfg(target_os = "macos")]
    macos::init_app_accessory();
}

pub fn run_macos_app_loop() {
    #[cfg(target_os = "macos")]
    macos::run_app_loop();
}

pub fn stop_macos_app_loop() {
    #[cfg(target_os = "macos")]
    macos::stop_app_loop();
}

pub fn display_config_generation() -> u64 {
    #[cfg(target_os = "macos")]
    {
        macos::display_config_generation()
    }
    #[cfg(not(target_os = "macos"))]
    {
        0
    }
}

pub fn default_platform_stack() -> (
    Arc<dyn DesktopObserver>,
    Arc<dyn DesktopActuator>,
    Arc<dyn DesktopOverlay>,
) {
    #[cfg(target_os = "macos")]
    {
        (
            Arc::new(macos::MacOsDesktopObserver),
            Arc::new(macos::MacOsDesktopActuator),
            Arc::new(macos::MacOsDesktopOverlay),
        )
    }
    #[cfg(target_os = "linux")]
    {
        (
            Arc::new(linux::LinuxDesktopObserver),
            Arc::new(linux::LinuxDesktopActuator),
            Arc::new(linux::LinuxDesktopOverlay),
        )
    }
    #[cfg(target_os = "windows")]
    {
        (
            Arc::new(windows::WindowsDesktopObserver),
            Arc::new(windows::WindowsDesktopActuator),
            Arc::new(windows::WindowsDesktopOverlay::new()),
        )
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        (
            Arc::new(UnsupportedObserver),
            Arc::new(UnsupportedActuator),
            Arc::new(UnsupportedOverlay),
        )
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
struct UnsupportedObserver;

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
impl DesktopObserver for UnsupportedObserver {
    fn window_system(&self) -> WindowSystem {
        WindowSystem::Headless
    }
    fn probe_permissions(&self) -> PermissionPosture {
        PermissionPosture::default()
    }
    fn list_displays(&self) -> Result<Vec<DisplayDescriptor>, ActionError> {
        Ok(Vec::new())
    }
    fn visible_windows(&self) -> Result<Vec<VisibleWindowInfo>, ActionError> {
        Ok(Vec::new())
    }
    fn focused_element(&self) -> Result<FocusedElementInfo, ActionError> {
        Err(ActionError::Platform {
            message: "unsupported platform".to_string(),
        })
    }
    fn cursor_position(&self) -> Option<GlobalCgPoint> {
        None
    }
    fn keyboard_layout(&self) -> Option<String> {
        None
    }
    fn is_secure_event_input_enabled(&self) -> bool {
        false
    }
    fn capture_region<'a>(
        &'a self,
        _display_id: DisplayId,
        _source_rect: Option<GlobalCgRect>,
        _out_width: u32,
        _out_height: u32,
        _black_boxes_px: &'a [CapturePixelRect],
    ) -> DesktopFuture<'a, Result<CapturedDesktopImage, ActionError>> {
        Box::pin(async {
            Err(ActionError::Platform {
                message: "unsupported platform".to_string(),
            })
        })
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
struct UnsupportedActuator;

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
impl DesktopActuator for UnsupportedActuator {
    fn move_pointer(&self, _point: GlobalCgPoint) -> Result<(), ActionError> {
        Err(ActionError::Platform {
            message: "unsupported platform".to_string(),
        })
    }
    fn drag_pointer(&self, _point: GlobalCgPoint, _button: MouseButton) -> Result<(), ActionError> {
        Err(ActionError::Platform {
            message: "unsupported platform".to_string(),
        })
    }
    fn mouse_button(
        &self,
        _point: GlobalCgPoint,
        _button: MouseButton,
        _is_down: bool,
        _click_count: u8,
    ) -> Result<(), ActionError> {
        Err(ActionError::Platform {
            message: "unsupported platform".to_string(),
        })
    }
    fn scroll(&self, _point: GlobalCgPoint, _dx: i32, _dy: i32) -> Result<(), ActionError> {
        Err(ActionError::Platform {
            message: "unsupported platform".to_string(),
        })
    }
    fn key_event(
        &self,
        _key: NamedKey,
        _modifiers: KeyModifiers,
        _is_down: bool,
    ) -> Result<(), ActionError> {
        Err(ActionError::Platform {
            message: "unsupported platform".to_string(),
        })
    }
    fn type_utf16_chunk(&self, _units: &[u16]) -> Result<(), ActionError> {
        Err(ActionError::Platform {
            message: "unsupported platform".to_string(),
        })
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
struct UnsupportedOverlay;

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
impl DesktopOverlay for UnsupportedOverlay {
    fn can_render(&self) -> bool {
        false
    }
    fn apply(&self, _command: &OverlayCommand) -> Result<(), ActionError> {
        Err(ActionError::Platform {
            message: "unsupported platform".to_string(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::display_config_generation;

    #[test]
    fn display_config_generation_is_monotonic_and_callable() {
        let first = display_config_generation();
        let second = display_config_generation();
        assert!(second >= first);
    }
}
