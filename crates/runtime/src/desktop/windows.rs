use crate::desktop::{
    CapturedDesktopImage, DesktopActuator, DesktopFuture, DesktopObserver, DesktopOverlay,
};
use autarky_core::desktop::{
    ActionError, CapturePixelRect, DisplayDescriptor, DisplayId, FocusedElementInfo,
    GlobalCgPoint, GlobalCgRect, KeyModifiers, MouseButton, NamedKey, OverlayCommand,
    PermissionPosture, PermissionState, VisibleWindowInfo, WindowSystem,
};

pub struct WindowsDesktopObserver;

impl DesktopObserver for WindowsDesktopObserver {
    fn window_system(&self) -> WindowSystem {
        WindowSystem::Win32Session1
    }

    fn probe_permissions(&self) -> PermissionPosture {
        PermissionPosture {
            screen_recording: PermissionState::Unknown,
            accessibility: PermissionState::Unknown,
            post_input: PermissionState::Unknown,
            listen_input: PermissionState::Unknown,
            portal_remote_desktop: PermissionState::NotApplicable,
            elevated_uipi_restricted: true,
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
            message: "win32 uia focus inspection backend not connected".to_string(),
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
                message: "win32 graphics capture backend not connected".to_string(),
            })
        })
    }
}

pub struct WindowsDesktopActuator;

impl DesktopActuator for WindowsDesktopActuator {
    fn move_pointer(&self, _point: GlobalCgPoint) -> Result<(), ActionError> {
        Err(ActionError::Platform {
            message: "win32 sendinput backend not connected".to_string(),
        })
    }

    fn drag_pointer(&self, _point: GlobalCgPoint, _button: MouseButton) -> Result<(), ActionError> {
        Err(ActionError::Platform {
            message: "win32 sendinput backend not connected".to_string(),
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
            message: "win32 sendinput backend not connected".to_string(),
        })
    }

    fn scroll(&self, _point: GlobalCgPoint, _delta_x: i32, _delta_y: i32) -> Result<(), ActionError> {
        Err(ActionError::Platform {
            message: "win32 sendinput backend not connected".to_string(),
        })
    }

    fn key_event(
        &self,
        _key: NamedKey,
        _modifiers: KeyModifiers,
        _is_down: bool,
    ) -> Result<(), ActionError> {
        Err(ActionError::Platform {
            message: "win32 sendinput backend not connected".to_string(),
        })
    }

    fn type_utf16_chunk(&self, _units: &[u16]) -> Result<(), ActionError> {
        Err(ActionError::Platform {
            message: "win32 sendinput unicode backend not connected".to_string(),
        })
    }
}

pub struct WindowsDesktopOverlay;

impl DesktopOverlay for WindowsDesktopOverlay {
    fn can_render(&self) -> bool {
        false
    }

    fn apply(&self, _command: &OverlayCommand) -> Result<(), ActionError> {
        Err(ActionError::Platform {
            message: "win32 layered overlay backend not connected".to_string(),
        })
    }
}
