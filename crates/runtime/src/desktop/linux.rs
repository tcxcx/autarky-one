use crate::desktop::{
    CapturedDesktopImage, DesktopActuator, DesktopFuture, DesktopObserver, DesktopOverlay,
};
use autarky_core::desktop::{
    ActionError, CapturePixelRect, DisplayDescriptor, DisplayId, FocusedElementInfo,
    GlobalCgPoint, GlobalCgRect, KeyModifiers, MouseButton, NamedKey, OverlayCommand,
    PermissionPosture, PermissionState, VisibleWindowInfo, WindowSystem,
};

pub fn detect_window_system() -> WindowSystem {
    if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some()
        || std::env::var_os("WAYLAND_DISPLAY").is_some()
    {
        WindowSystem::WaylandHyprland
    } else if std::env::var_os("DISPLAY").is_some() {
        WindowSystem::X11
    } else {
        WindowSystem::Headless
    }
}

fn has_xdg_desktop_portal() -> bool {
    std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_some()
        && !matches!(detect_window_system(), WindowSystem::Headless)
}

pub struct LinuxDesktopObserver;

impl DesktopObserver for LinuxDesktopObserver {
    fn window_system(&self) -> WindowSystem {
        detect_window_system()
    }

    fn probe_permissions(&self) -> PermissionPosture {
        let ws = detect_window_system();
        let portal = if has_xdg_desktop_portal() {
            PermissionState::Unknown
        } else {
            PermissionState::Denied
        };
        let x11_ok = matches!(ws, WindowSystem::X11);
        PermissionPosture {
            screen_recording: if x11_ok {
                PermissionState::Unknown
            } else {
                portal
            },
            accessibility: PermissionState::Unknown,
            post_input: if x11_ok {
                PermissionState::Unknown
            } else {
                portal
            },
            listen_input: PermissionState::Unknown,
            portal_remote_desktop: portal,
            elevated_uipi_restricted: false,
            secure_event_input_active: false,
        }
    }

    fn list_displays(&self) -> Result<Vec<DisplayDescriptor>, ActionError> {
        Ok(Vec::new())
    }

    fn visible_windows(&self) -> Result<Vec<VisibleWindowInfo>, ActionError> {
        Ok(Vec::new())
    }

    fn focused_element(&self) -> Result<FocusedElementInfo, ActionError> {
        Err(ActionError::Platform {
            message: format!(
                "linux focus inspection unavailable on {:?}",
                detect_window_system()
            ),
        })
    }

    fn cursor_position(&self) -> Option<GlobalCgPoint> {
        None
    }

    fn keyboard_layout(&self) -> Option<String> {
        std::env::var("XKB_DEFAULT_LAYOUT").ok()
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
        let ws = detect_window_system();
        Box::pin(async move {
            match ws {
                WindowSystem::Headless => Err(ActionError::PermissionDenied {
                    permission: "portal_remote_desktop".to_string(),
                }),
                WindowSystem::WaylandHyprland => Err(ActionError::Platform {
                    message: "wayland portal screencast backend not connected".to_string(),
                }),
                WindowSystem::X11 => Err(ActionError::Platform {
                    message: "x11 screen capture backend not connected".to_string(),
                }),
                _ => Err(ActionError::Platform {
                    message: "unsupported linux window system".to_string(),
                }),
            }
        })
    }
}

pub struct LinuxDesktopActuator;

impl LinuxDesktopActuator {
    fn unavailable(&self) -> ActionError {
        match detect_window_system() {
            WindowSystem::Headless => ActionError::PermissionDenied {
                permission: "portal_remote_desktop".to_string(),
            },
            WindowSystem::WaylandHyprland => ActionError::Platform {
                message: "wayland libeis/portal input injection not connected".to_string(),
            },
            WindowSystem::X11 => ActionError::Platform {
                message: "x11 xtest input injection not connected".to_string(),
            },
            _ => ActionError::Platform {
                message: "unsupported linux window system".to_string(),
            },
        }
    }
}

impl DesktopActuator for LinuxDesktopActuator {
    fn move_pointer(&self, _point: GlobalCgPoint) -> Result<(), ActionError> {
        Err(self.unavailable())
    }

    fn drag_pointer(&self, _point: GlobalCgPoint, _button: MouseButton) -> Result<(), ActionError> {
        Err(self.unavailable())
    }

    fn mouse_button(
        &self,
        _point: GlobalCgPoint,
        _button: MouseButton,
        _is_down: bool,
        _click_count: u8,
    ) -> Result<(), ActionError> {
        Err(self.unavailable())
    }

    fn scroll(&self, _point: GlobalCgPoint, _delta_x: i32, _delta_y: i32) -> Result<(), ActionError> {
        Err(self.unavailable())
    }

    fn key_event(
        &self,
        _key: NamedKey,
        _modifiers: KeyModifiers,
        _is_down: bool,
    ) -> Result<(), ActionError> {
        Err(self.unavailable())
    }

    fn type_utf16_chunk(&self, _units: &[u16]) -> Result<(), ActionError> {
        Err(self.unavailable())
    }
}

pub struct LinuxDesktopOverlay;

impl DesktopOverlay for LinuxDesktopOverlay {
    fn can_render(&self) -> bool {
        false
    }

    fn apply(&self, _command: &OverlayCommand) -> Result<(), ActionError> {
        Err(ActionError::Platform {
            message: format!(
                "linux overlay layer-shell/x11 surface unavailable on {:?}",
                detect_window_system()
            ),
        })
    }
}
