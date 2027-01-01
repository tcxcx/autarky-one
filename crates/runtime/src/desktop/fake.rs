use crate::desktop::{
    CapturedDesktopImage, DesktopActuator, DesktopFuture, DesktopObserver, DesktopOverlay,
};
use autarky_core::desktop::{
    ActionError, CapturePixelRect, DisplayDescriptor, DisplayId, FocusEditability,
    FocusedElementInfo, GlobalCgPoint, GlobalCgRect, KeyModifiers, MouseButton, NamedKey,
    OverlayCommand, PermissionPosture, PermissionState, VisibleWindowInfo, WindowSystem,
};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use zeroize::Zeroizing;

#[derive(Clone, Debug, PartialEq)]
pub enum FakeInputEvent {
    Move {
        point: GlobalCgPoint,
    },
    DragMove {
        point: GlobalCgPoint,
        button: MouseButton,
    },
    MouseButton {
        point: GlobalCgPoint,
        button: MouseButton,
        is_down: bool,
        click_count: u8,
    },
    Scroll {
        point: GlobalCgPoint,
        delta_x: i32,
        delta_y: i32,
    },
    Key {
        key: NamedKey,
        modifiers: KeyModifiers,
        is_down: bool,
    },
    TypeUtf16 {
        units: Vec<u16>,
    },
}

#[derive(Clone, Debug)]
pub struct FakeCaptureRecord {
    pub display_id: DisplayId,
    pub source_rect: Option<GlobalCgRect>,
    pub out_width: u32,
    pub out_height: u32,
    pub black_boxes_px: Vec<CapturePixelRect>,
}

pub struct FakeDesktopState {
    pub displays: Vec<DisplayDescriptor>,
    pub windows: Vec<VisibleWindowInfo>,
    pub focused: FocusedElementInfo,
    pub cursor: GlobalCgPoint,
    pub keyboard_layout: Option<String>,
    pub permissions: PermissionPosture,
    pub events: Vec<FakeInputEvent>,
    pub captures: Vec<FakeCaptureRecord>,
    pub overlays: Vec<OverlayCommand>,
    pub capture_jpeg: Vec<u8>,
    pub fail_after_move_count: Option<usize>,
    pub move_count: usize,
    pub bump_takeover_on_move: Option<(usize, Arc<AtomicU64>)>,
    pub panic_on_move: Option<usize>,
    pub trip_kill_switch_on_move: Option<(usize, autarky_core::fleet::KillSwitchLatch)>,
}

impl Default for FakeDesktopState {
    fn default() -> Self {
        Self {
            displays: vec![
                DisplayDescriptor {
                    display_id: DisplayId(1),
                    name: "Built-in".to_string(),
                    is_primary: true,
                    bounds: GlobalCgRect {
                        x: 0.0,
                        y: 0.0,
                        width: 1512.0,
                        height: 982.0,
                    },
                    pixel_width: 3024,
                    pixel_height: 1964,
                    scale_factor: 2.0,
                    refresh_hz: Some(120),
                },
                DisplayDescriptor {
                    display_id: DisplayId(3),
                    name: "Secondary".to_string(),
                    is_primary: false,
                    bounds: GlobalCgRect {
                        x: -1050.0,
                        y: -1050.0,
                        width: 1050.0,
                        height: 1680.0,
                    },
                    pixel_width: 1050,
                    pixel_height: 1680,
                    scale_factor: 1.0,
                    refresh_hz: Some(60),
                },
            ],
            windows: vec![VisibleWindowInfo {
                window_id: 1,
                owner_name: "Terminal".to_string(),
                bundle_id: Some("com.apple.Terminal".to_string()),
                title: "workspace".to_string(),
                layer: 0,
                alpha: 1.0,
                bounds: GlobalCgRect {
                    x: 100.0,
                    y: 100.0,
                    width: 800.0,
                    height: 600.0,
                },
                is_frontmost: true,
                private_browsing: false,
            }],
            focused: FocusedElementInfo {
                app_name: "Terminal".to_string(),
                bundle_id: Some("com.apple.Terminal".to_string()),
                window_title: "workspace".to_string(),
                role: Some("AXTextArea".to_string()),
                editability: FocusEditability::Editable,
                value_preview: Some("hello".to_string()),
                secure_input_enabled: false,
                element_bounds: None,
                private_browsing: false,
            },
            cursor: GlobalCgPoint { x: 200.0, y: 200.0 },
            keyboard_layout: Some("com.apple.keylayout.US".to_string()),
            permissions: PermissionPosture {
                screen_recording: PermissionState::Granted,
                accessibility: PermissionState::Granted,
                post_input: PermissionState::Granted,
                listen_input: PermissionState::Granted,
                portal_remote_desktop: PermissionState::NotApplicable,
                elevated_uipi_restricted: false,
                secure_event_input_active: false,
            },
            events: Vec::new(),
            captures: Vec::new(),
            overlays: Vec::new(),
            capture_jpeg: Vec::new(),
            fail_after_move_count: None,
            move_count: 0,
            bump_takeover_on_move: None,
            panic_on_move: None,
            trip_kill_switch_on_move: None,
        }
    }
}

#[derive(Clone, Default)]
pub struct FakeDesktopHost {
    state: Arc<Mutex<FakeDesktopState>>,
    secure_input: Arc<AtomicBool>,
    overlay_enabled: Arc<AtomicBool>,
}

impl FakeDesktopHost {
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(FakeDesktopState::default())),
            secure_input: Arc::new(AtomicBool::new(false)),
            overlay_enabled: Arc::new(AtomicBool::new(true)),
        }
    }

    pub fn with_state<R>(&self, f: impl FnOnce(&mut FakeDesktopState) -> R) -> R {
        let mut guard = self.state.lock().expect("fake desktop lock poisoned");
        f(&mut guard)
    }

    pub fn set_secure_input(&self, enabled: bool) {
        self.secure_input.store(enabled, Ordering::Release);
        self.with_state(|s| {
            s.permissions.secure_event_input_active = enabled;
            s.focused.secure_input_enabled = enabled;
        });
    }

    pub fn set_overlay_enabled(&self, enabled: bool) {
        self.overlay_enabled.store(enabled, Ordering::Release);
    }

    pub fn events(&self) -> Vec<FakeInputEvent> {
        self.with_state(|s| s.events.clone())
    }

    pub fn captures(&self) -> Vec<FakeCaptureRecord> {
        self.with_state(|s| s.captures.clone())
    }

    pub fn overlays(&self) -> Vec<OverlayCommand> {
        self.with_state(|s| s.overlays.clone())
    }
}

impl DesktopObserver for FakeDesktopHost {
    fn window_system(&self) -> WindowSystem {
        WindowSystem::MacOsAqua
    }

    fn probe_permissions(&self) -> PermissionPosture {
        self.with_state(|s| s.permissions.clone())
    }

    fn list_displays(&self) -> Result<Vec<DisplayDescriptor>, ActionError> {
        let guard = self.state.lock().expect("fake desktop lock poisoned");
        if guard.permissions.portal_remote_desktop == PermissionState::Denied {
            return Err(ActionError::PermissionDenied {
                permission: "portal_remote_desktop".to_string(),
            });
        }
        Ok(guard.displays.clone())
    }

    fn visible_windows(&self) -> Result<Vec<VisibleWindowInfo>, ActionError> {
        let guard = self.state.lock().expect("fake desktop lock poisoned");
        if guard.permissions.screen_recording == PermissionState::Denied {
            return Err(ActionError::PermissionDenied {
                permission: "screen_recording".to_string(),
            });
        }
        Ok(guard.windows.clone())
    }

    fn focused_element(&self) -> Result<FocusedElementInfo, ActionError> {
        let guard = self.state.lock().expect("fake desktop lock poisoned");
        if guard.permissions.accessibility == PermissionState::Denied {
            return Err(ActionError::PermissionDenied {
                permission: "accessibility".to_string(),
            });
        }
        let mut info = guard.focused.clone();
        info.secure_input_enabled = self.secure_input.load(Ordering::Acquire);
        Ok(info)
    }

    fn cursor_position(&self) -> Option<GlobalCgPoint> {
        Some(self.with_state(|s| s.cursor))
    }

    fn keyboard_layout(&self) -> Option<String> {
        self.with_state(|s| s.keyboard_layout.clone())
    }

    fn is_secure_event_input_enabled(&self) -> bool {
        self.secure_input.load(Ordering::Acquire)
    }

    fn capture_region<'a>(
        &'a self,
        display_id: DisplayId,
        source_rect: Option<GlobalCgRect>,
        out_width: u32,
        out_height: u32,
        black_boxes_px: &'a [CapturePixelRect],
    ) -> DesktopFuture<'a, Result<CapturedDesktopImage, ActionError>> {
        let state = Arc::clone(&self.state);
        let boxes = black_boxes_px.to_vec();
        Box::pin(async move {
            let mut guard = state.lock().expect("fake desktop lock poisoned");
            if guard.permissions.screen_recording != PermissionState::Granted {
                return Err(ActionError::PermissionDenied {
                    permission: "screen_recording".to_string(),
                });
            }
            guard.captures.push(FakeCaptureRecord {
                display_id,
                source_rect,
                out_width,
                out_height,
                black_boxes_px: boxes,
            });
            let bytes = if guard.capture_jpeg.is_empty() {
                minimal_sof0_jpeg(out_width, out_height)
            } else {
                guard.capture_jpeg.clone()
            };
            Ok(CapturedDesktopImage {
                jpeg_bytes: Zeroizing::new(bytes),
                width: out_width,
                height: out_height,
            })
        })
    }
}

impl DesktopActuator for FakeDesktopHost {
    fn move_pointer(&self, point: GlobalCgPoint) -> Result<(), ActionError> {
        let (bump, trip, should_panic, should_fail) = {
            let mut guard = self.state.lock().expect("fake desktop lock poisoned");
            if guard.permissions.post_input != PermissionState::Granted {
                return Err(ActionError::PermissionDenied {
                    permission: "post_input".to_string(),
                });
            }
            guard.move_count += 1;
            let idx = guard.move_count;
            let bump = guard
                .bump_takeover_on_move
                .as_ref()
                .filter(|(target, _)| *target == idx)
                .map(|(_, c)| Arc::clone(c));
            let trip = guard
                .trip_kill_switch_on_move
                .as_ref()
                .filter(|(target, _)| *target == idx)
                .map(|(_, ks)| ks.clone());
            let should_panic = guard.panic_on_move == Some(idx);
            let should_fail = guard.fail_after_move_count == Some(idx);
            if !should_panic && !should_fail {
                guard.cursor = point;
                guard.events.push(FakeInputEvent::Move { point });
            }
            (bump, trip, should_panic, should_fail)
        };
        if let Some(counter) = bump {
            counter.fetch_add(1, Ordering::AcqRel);
        }
        if let Some(ks) = trip {
            ks.trip(autarky_core::fleet::HaltSource::LocalHotkey);
        }
        if should_panic {
            panic!("simulated mid-drag panic");
        }
        if should_fail {
            return Err(ActionError::Platform {
                message: "simulated move failure".to_string(),
            });
        }
        Ok(())
    }

    fn drag_pointer(&self, point: GlobalCgPoint, button: MouseButton) -> Result<(), ActionError> {
        let (bump, trip, should_panic, should_fail) = {
            let mut guard = self.state.lock().expect("fake desktop lock poisoned");
            if guard.permissions.post_input != PermissionState::Granted {
                return Err(ActionError::PermissionDenied {
                    permission: "post_input".to_string(),
                });
            }
            guard.move_count += 1;
            let idx = guard.move_count;
            let bump = guard
                .bump_takeover_on_move
                .as_ref()
                .filter(|(target, _)| *target == idx)
                .map(|(_, c)| Arc::clone(c));
            let trip = guard
                .trip_kill_switch_on_move
                .as_ref()
                .filter(|(target, _)| *target == idx)
                .map(|(_, ks)| ks.clone());
            let should_panic = guard.panic_on_move == Some(idx);
            let should_fail = guard.fail_after_move_count == Some(idx);
            if !should_panic && !should_fail {
                guard.cursor = point;
                guard
                    .events
                    .push(FakeInputEvent::DragMove { point, button });
            }
            (bump, trip, should_panic, should_fail)
        };
        if let Some(counter) = bump {
            counter.fetch_add(1, Ordering::AcqRel);
        }
        if let Some(ks) = trip {
            ks.trip(autarky_core::fleet::HaltSource::LocalHotkey);
        }
        if should_panic {
            panic!("simulated mid-drag panic");
        }
        if should_fail {
            return Err(ActionError::Platform {
                message: "simulated move failure".to_string(),
            });
        }
        Ok(())
    }

    fn mouse_button(
        &self,
        point: GlobalCgPoint,
        button: MouseButton,
        is_down: bool,
        click_count: u8,
    ) -> Result<(), ActionError> {
        let mut guard = self.state.lock().expect("fake desktop lock poisoned");
        if guard.permissions.post_input != PermissionState::Granted {
            return Err(ActionError::PermissionDenied {
                permission: "post_input".to_string(),
            });
        }
        guard.cursor = point;
        guard.events.push(FakeInputEvent::MouseButton {
            point,
            button,
            is_down,
            click_count,
        });
        Ok(())
    }

    fn scroll(&self, point: GlobalCgPoint, delta_x: i32, delta_y: i32) -> Result<(), ActionError> {
        let mut guard = self.state.lock().expect("fake desktop lock poisoned");
        if guard.permissions.post_input != PermissionState::Granted {
            return Err(ActionError::PermissionDenied {
                permission: "post_input".to_string(),
            });
        }
        guard.cursor = point;
        guard.events.push(FakeInputEvent::Scroll {
            point,
            delta_x,
            delta_y,
        });
        Ok(())
    }

    fn key_event(
        &self,
        key: NamedKey,
        modifiers: KeyModifiers,
        is_down: bool,
    ) -> Result<(), ActionError> {
        let mut guard = self.state.lock().expect("fake desktop lock poisoned");
        if guard.permissions.post_input != PermissionState::Granted {
            return Err(ActionError::PermissionDenied {
                permission: "post_input".to_string(),
            });
        }
        if is_down && self.secure_input.load(Ordering::Acquire) {
            return Err(ActionError::SecureInputActive);
        }
        guard.events.push(FakeInputEvent::Key {
            key,
            modifiers,
            is_down,
        });
        Ok(())
    }

    fn type_utf16_chunk(&self, units: &[u16]) -> Result<(), ActionError> {
        let mut guard = self.state.lock().expect("fake desktop lock poisoned");
        if guard.permissions.post_input != PermissionState::Granted {
            return Err(ActionError::PermissionDenied {
                permission: "post_input".to_string(),
            });
        }
        if self.secure_input.load(Ordering::Acquire) {
            return Err(ActionError::SecureInputActive);
        }
        guard.events.push(FakeInputEvent::TypeUtf16 {
            units: units.to_vec(),
        });
        Ok(())
    }
}

impl DesktopOverlay for FakeDesktopHost {
    fn can_render(&self) -> bool {
        self.overlay_enabled.load(Ordering::Acquire)
    }

    fn apply(&self, command: &OverlayCommand) -> Result<(), ActionError> {
        if !self.overlay_enabled.load(Ordering::Acquire) {
            return Err(ActionError::Platform {
                message: "overlay disabled".to_string(),
            });
        }
        let mut guard = self.state.lock().expect("fake desktop lock poisoned");
        guard.overlays.push(command.clone());
        Ok(())
    }
}

pub fn minimal_sof0_jpeg(width: u32, height: u32) -> Vec<u8> {
    let w = width.clamp(1, u16::MAX as u32) as u16;
    let h = height.clamp(1, u16::MAX as u32) as u16;
    let [hb, hl] = h.to_be_bytes();
    let [wb, wl] = w.to_be_bytes();
    vec![
        0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F', 0x00, 0x01, 0x01, 0x00, 0x00,
        0x01, 0x00, 0x01, 0x00, 0x00, 0xFF, 0xC0, 0x00, 0x0B, 0x08, hb, hl, wb, wl, 0x01, 0x01,
        0x11, 0x00, 0xFF, 0xD9,
    ]
}
