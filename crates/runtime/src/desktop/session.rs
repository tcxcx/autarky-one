use crate::desktop::{
    mint_session_boot_id, unix_time_ms, DesktopActuator, DesktopCapabilitiesSnapshot,
    DesktopExecutor, DesktopFuture, DesktopObserver, DesktopOverlay, ObservedFramePayload,
};
use autarky_core::desktop::{
    chunk_utf16_no_surrogate_split, compute_redaction_plan, ActionError, CapturePixelRect,
    DesktopAction, DesktopActionResult, DesktopTarget, DisplayDescriptor, DisplayId,
    FocusedElementInfo, FrameTransform, GlobalCgPoint, GlobalCgRect, HeldInput, HeldInputState,
    KeyModifiers, MouseButton, NamedKey, ObservationMeta, OverlayCommand, PermissionState,
    SessionBootId,
};
use autarky_core::fleet::KillSwitchLatch;
use autarky_core::secrecy::{
    BlockedAppSet, CaptureAuditInput, CaptureRedactionOutcome, FrameBudget, RedactedFrame,
    SecretRedactor,
};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

#[cfg(feature = "mesh")]
use crate::mesh::{MeshError, MeshServerHandle, RemoteTaskOutcome, RemoteTaskRequest};
#[cfg(feature = "mesh")]
use autarky_core::fleet::SpokeId;
#[cfg(feature = "mesh")]
use autarky_core::tasks::TaskId;
#[cfg(feature = "mesh")]
use base64::engine::general_purpose::STANDARD;
#[cfg(feature = "mesh")]
use base64::Engine;
#[cfg(feature = "mesh")]
use std::time::Duration;
#[cfg(feature = "mesh")]
use zeroize::Zeroizing;

struct GuardEntry {
    input: HeldInput,
    modifiers: KeyModifiers,
    click_count: u8,
}

pub struct HeldInputGuard<'a> {
    actuator: &'a dyn DesktopActuator,
    last_point: GlobalCgPoint,
    stack: Vec<GuardEntry>,
}

impl<'a> HeldInputGuard<'a> {
    pub fn new(actuator: &'a dyn DesktopActuator, last_point: GlobalCgPoint) -> Self {
        Self {
            actuator,
            last_point,
            stack: Vec::new(),
        }
    }

    pub fn from_existing(
        actuator: &'a dyn DesktopActuator,
        last_point: GlobalCgPoint,
        existing: Vec<HeldInput>,
    ) -> Self {
        Self {
            actuator,
            last_point,
            stack: existing
                .into_iter()
                .map(|input| GuardEntry {
                    input,
                    modifiers: KeyModifiers::default(),
                    click_count: 1,
                })
                .collect(),
        }
    }

    pub fn set_last_point(&mut self, point: GlobalCgPoint) {
        self.last_point = point;
    }

    pub fn push_mouse(
        &mut self,
        button: MouseButton,
        point: GlobalCgPoint,
        click_count: u8,
    ) -> Result<(), ActionError> {
        let count = click_count.max(1);
        self.last_point = point;
        self.actuator.mouse_button(point, button, true, count)?;
        self.stack.push(GuardEntry {
            input: HeldInput::Mouse { button },
            modifiers: KeyModifiers::default(),
            click_count: count,
        });
        Ok(())
    }

    pub fn push_key(&mut self, key: NamedKey, modifiers: KeyModifiers) -> Result<(), ActionError> {
        self.actuator.key_event(key, modifiers, true)?;
        self.stack.push(GuardEntry {
            input: HeldInput::Key { key },
            modifiers,
            click_count: 1,
        });
        Ok(())
    }

    pub fn held_inputs(&self) -> Vec<HeldInput> {
        self.stack.iter().map(|e| e.input).collect()
    }

    pub fn take_remaining(&mut self) -> Vec<HeldInput> {
        self.stack.drain(..).map(|e| e.input).collect()
    }

    pub fn release_all_lifo(&mut self) {
        while let Some(entry) = self.stack.pop() {
            match entry.input {
                HeldInput::Mouse { button } => {
                    let _ = self.actuator.mouse_button(
                        self.last_point,
                        button,
                        false,
                        entry.click_count,
                    );
                }
                HeldInput::Key { key } => {
                    let _ = self.actuator.key_event(key, entry.modifiers, false);
                }
            }
        }
    }
}

impl Drop for HeldInputGuard<'_> {
    fn drop(&mut self) {
        self.release_all_lifo();
    }
}

pub struct SpokeDesktopSession {
    observer: Arc<dyn DesktopObserver>,
    actuator: Arc<dyn DesktopActuator>,
    overlay: Arc<dyn DesktopOverlay>,
    session_boot_id: SessionBootId,
    kill_switch: KillSwitchLatch,
    blocked_apps: BlockedAppSet,
    redactor: Arc<SecretRedactor>,
    takeover_gen: Arc<AtomicU64>,
    frame_seq: AtomicU64,
    active_held: Mutex<Vec<HeldInput>>,
    last_point: Mutex<GlobalCgPoint>,
    hid_lock: tokio::sync::Mutex<()>,
}

impl SpokeDesktopSession {
    pub fn new(
        observer: Arc<dyn DesktopObserver>,
        actuator: Arc<dyn DesktopActuator>,
        overlay: Arc<dyn DesktopOverlay>,
        kill_switch: KillSwitchLatch,
        blocked_apps: BlockedAppSet,
        redactor: Arc<SecretRedactor>,
    ) -> Self {
        Self::with_boot_id(
            observer,
            actuator,
            overlay,
            mint_session_boot_id(),
            kill_switch,
            blocked_apps,
            redactor,
        )
    }

    pub fn with_boot_id(
        observer: Arc<dyn DesktopObserver>,
        actuator: Arc<dyn DesktopActuator>,
        overlay: Arc<dyn DesktopOverlay>,
        session_boot_id: SessionBootId,
        kill_switch: KillSwitchLatch,
        blocked_apps: BlockedAppSet,
        redactor: Arc<SecretRedactor>,
    ) -> Self {
        let initial_cursor = observer
            .cursor_position()
            .unwrap_or(GlobalCgPoint { x: 0.0, y: 0.0 });
        Self {
            observer,
            actuator,
            overlay,
            session_boot_id,
            kill_switch,
            blocked_apps,
            redactor,
            takeover_gen: Arc::new(AtomicU64::new(0)),
            frame_seq: AtomicU64::new(0),
            active_held: Mutex::new(Vec::new()),
            last_point: Mutex::new(initial_cursor),
            hid_lock: tokio::sync::Mutex::new(()),
        }
    }

    pub fn session_boot_id(&self) -> &SessionBootId {
        &self.session_boot_id
    }

    pub fn takeover_counter(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.takeover_gen)
    }

    pub fn bump_takeover(&self) -> u64 {
        self.takeover_gen.fetch_add(1, Ordering::AcqRel) + 1
    }

    pub fn kill_switch(&self) -> &KillSwitchLatch {
        &self.kill_switch
    }

    pub fn held_state(&self) -> HeldInputState {
        let held = self
            .active_held
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default();
        HeldInputState { held }
    }

    pub fn release_all_held_now(&self) -> HeldInputState {
        let held = self
            .active_held
            .lock()
            .map(|mut g| std::mem::take(&mut *g))
            .unwrap_or_default();
        let last = self
            .last_point
            .lock()
            .map(|g| *g)
            .unwrap_or(GlobalCgPoint { x: 0.0, y: 0.0 });
        let mut guard = HeldInputGuard::from_existing(self.actuator.as_ref(), last, held);
        guard.release_all_lifo();
        HeldInputState { held: Vec::new() }
    }

    fn verify_boot_id(&self, target: &DesktopTarget) -> Result<(), ActionError> {
        if target.session_boot_id != self.session_boot_id {
            return Err(ActionError::SessionBootIdMismatch {
                expected: self.session_boot_id.as_str().to_string(),
                actual: target.session_boot_id.as_str().to_string(),
            });
        }
        Ok(())
    }

    fn find_display(&self, display_id: DisplayId) -> Result<DisplayDescriptor, ActionError> {
        let displays = self.observer.list_displays()?;
        displays
            .into_iter()
            .find(|d| d.display_id == display_id)
            .ok_or(ActionError::DisplayUnavailable { display_id })
    }

    pub fn probe_capabilities(&self) -> DesktopCapabilitiesSnapshot {
        let permissions = self.observer.probe_permissions();
        let displays = self.observer.list_displays().unwrap_or_default();
        let can_capture_screen = permissions.screen_recording == PermissionState::Granted
            && permissions.portal_remote_desktop != PermissionState::Denied;
        let can_inject_input = permissions.post_input == PermissionState::Granted
            && permissions.listen_input != PermissionState::Denied
            && permissions.portal_remote_desktop != PermissionState::Denied
            && !permissions.secure_event_input_active
            && !permissions.elevated_uipi_restricted;
        let can_render_overlay = self.overlay.can_render();
        DesktopCapabilitiesSnapshot {
            window_system: Some(self.observer.window_system()),
            session_boot_id: Some(self.session_boot_id.clone()),
            displays,
            can_capture_screen,
            can_inject_input,
            can_render_overlay,
            keyboard_layout: self.observer.keyboard_layout(),
            permissions,
        }
    }

    pub fn inspect_focus(&self, target: &DesktopTarget) -> Result<FocusedElementInfo, ActionError> {
        self.verify_boot_id(target)?;
        let permissions = self.observer.probe_permissions();
        if permissions.portal_remote_desktop == PermissionState::Denied {
            return Err(ActionError::PermissionDenied {
                permission: "portal_remote_desktop".to_string(),
            });
        }
        if permissions.accessibility == PermissionState::Denied {
            return Err(ActionError::PermissionDenied {
                permission: "accessibility".to_string(),
            });
        }
        let _display = self.find_display(target.display_id)?;
        let mut info = self.observer.focused_element()?;
        info.secure_input_enabled =
            info.secure_input_enabled || self.observer.is_secure_event_input_enabled();
        Ok(info)
    }

    pub async fn observe_display(
        &self,
        target: &DesktopTarget,
        crop: Option<GlobalCgRect>,
        max_width: u32,
        max_height: u32,
    ) -> Result<ObservedFramePayload, ActionError> {
        self.verify_boot_id(target)?;
        if self.kill_switch.is_halted() {
            return Err(ActionError::Halted);
        }
        let permissions = self.observer.probe_permissions();
        if permissions.portal_remote_desktop == PermissionState::Denied {
            return Err(ActionError::PermissionDenied {
                permission: "portal_remote_desktop".to_string(),
            });
        }
        if permissions.screen_recording == PermissionState::Denied {
            return Err(ActionError::PermissionDenied {
                permission: "screen_recording".to_string(),
            });
        }
        let display = self.find_display(target.display_id)?;
        let is_crop = crop.is_some();
        let (budget, eff_max_w, eff_max_h) = if is_crop {
            let mw = if max_width == 0 {
                RedactedFrame::MAX_DESKTOP_WIDTH
            } else {
                max_width.min(RedactedFrame::MAX_DESKTOP_WIDTH)
            };
            let mh = if max_height == 0 {
                RedactedFrame::MAX_DESKTOP_HEIGHT
            } else {
                max_height.min(RedactedFrame::MAX_DESKTOP_HEIGHT)
            };
            (FrameBudget::DesktopObservation, mw, mh)
        } else {
            let mw = if max_width == 0 {
                RedactedFrame::MAX_WIDTH
            } else {
                max_width.min(RedactedFrame::MAX_WIDTH)
            };
            let mh = if max_height == 0 {
                RedactedFrame::MAX_HEIGHT
            } else {
                max_height.min(RedactedFrame::MAX_HEIGHT)
            };
            (FrameBudget::TriageOverview, mw, mh)
        };

        let source_rect = match crop {
            Some(req) => req
                .intersect(display.bounds)
                .ok_or(ActionError::OutOfBounds)?,
            None => display.bounds,
        };
        let (out_w, out_h) =
            compute_output_dimensions(source_rect, display.scale_factor, eff_max_w, eff_max_h);
        let transform = if is_crop {
            FrameTransform::for_crop(
                display.bounds,
                source_rect,
                out_w,
                out_h,
                display.scale_factor,
            )
        } else {
            FrameTransform::for_letterboxed_overview(
                display.bounds,
                out_w,
                out_h,
                display.scale_factor,
            )
        }
        .map_err(|_| ActionError::Platform {
            message: "invalid frame transform".to_string(),
        })?;

        let visible_windows: Vec<_> = self
            .observer
            .visible_windows()?
            .into_iter()
            .filter(|w| w.layer >= 0 && (!w.alpha.is_finite() || w.alpha > 0.0))
            .collect();
        let focused_window = visible_windows.iter().find(|w| w.is_frontmost).cloned();
        let focused_info = self.observer.focused_element().ok();
        let focused_private_browsing = focused_info
            .as_ref()
            .is_some_and(|f| f.private_browsing);

        let plan = compute_redaction_plan(
            &transform,
            focused_window.as_ref(),
            &visible_windows,
            &self.blocked_apps,
        );
        if plan.whole_frame_blocked {
            return Err(ActionError::PrivacyBlocked {
                rule: plan
                    .blocking_rule
                    .unwrap_or_else(|| "blocked_window".to_string()),
            });
        }
        if focused_private_browsing {
            return Err(ActionError::PrivacyBlocked {
                rule: "private_browsing".to_string(),
            });
        }
        if let Some(ref f) = focused_info {
            if BlockedAppSet::is_os_auth_sheet(&f.app_name, f.bundle_id.as_deref()) {
                return Err(ActionError::PrivacyBlocked {
                    rule: "os_auth_sheet".to_string(),
                });
            }
            if let Some(rule) = self.blocked_apps.matched_rule_with_bundle(
                &f.app_name,
                f.bundle_id.as_deref(),
                &f.window_title,
            ) {
                return Err(ActionError::PrivacyBlocked { rule });
            }
        }

        let black_boxes_px: Vec<CapturePixelRect> = plan.regions.iter().map(|r| r.rect).collect();
        let mut captured = self
            .observer
            .capture_region(
                target.display_id,
                crop.map(|_| source_rect),
                out_w,
                out_h,
                &black_boxes_px,
            )
            .await?;

        let captured_at_ms = unix_time_ms();
        let active_proc = focused_window
            .as_ref()
            .map(|w| w.owner_name.as_str())
            .or_else(|| focused_info.as_ref().map(|f| f.app_name.as_str()))
            .unwrap_or("");
        let active_bundle = focused_window
            .as_ref()
            .and_then(|w| w.bundle_id.as_deref())
            .or_else(|| focused_info.as_ref().and_then(|f| f.bundle_id.as_deref()));
        let active_title = focused_window
            .as_ref()
            .map(|w| w.title.as_str())
            .or_else(|| focused_info.as_ref().map(|f| f.window_title.as_str()))
            .unwrap_or("");

        let audit = CaptureAuditInput {
            active_process: active_proc,
            active_bundle_id: active_bundle,
            active_window_title: active_title,
            private_browsing: focused_private_browsing,
            visible_windows: &visible_windows,
            transform: Some(&transform),
            redacted_regions: &plan.regions,
            budget,
        };
        let raw_bytes = std::mem::take(&mut *captured.jpeg_bytes);
        let frame = match self.redactor.redact_window_capture(
            &audit,
            captured.width,
            captured.height,
            raw_bytes,
            captured_at_ms,
        ) {
            CaptureRedactionOutcome::Allowed(frame) => frame,
            CaptureRedactionOutcome::Blocked { matched_rule } => {
                return Err(ActionError::PrivacyBlocked { rule: matched_rule });
            }
            CaptureRedactionOutcome::RejectedOversized { width, height } => {
                return Err(ActionError::Platform {
                    message: format!("captured frame {width}x{height} exceeded budget"),
                });
            }
        };

        let frame_seq = self.frame_seq.fetch_add(1, Ordering::AcqRel) + 1;
        let visible_windows_count = u16::try_from(visible_windows.len()).unwrap_or(u16::MAX);
        let meta = ObservationMeta {
            frame_seq,
            target: target.clone(),
            captured_at_ms,
            cursor_os: self.observer.cursor_position(),
            transform,
            focused_window,
            visible_windows_count,
            redacted_regions: plan.regions,
            is_crop,
        };

        Ok(ObservedFramePayload {
            frame,
            meta,
            visible_windows,
            focused_private_browsing,
        })
    }

    pub async fn execute_action(
        &self,
        target: &DesktopTarget,
        action: DesktopAction,
    ) -> Result<DesktopActionResult, ActionError> {
        self.verify_boot_id(target)?;

        if matches!(action, DesktopAction::ReleaseAllHeld) {
            let held_state = self.release_all_held_now();
            return Ok(DesktopActionResult {
                ok: true,
                error: None,
                post_cursor: self.observer.cursor_position(),
                executed_at_ms: unix_time_ms(),
                held_state,
            });
        }

        let _hid_guard = self.hid_lock.lock().await;
        if self.kill_switch.is_halted() {
            let held_state = self.release_all_held_now();
            return Ok(self.error_result(ActionError::Halted, held_state));
        }

        let permissions = self.observer.probe_permissions();
        if permissions.portal_remote_desktop == PermissionState::Denied {
            let held_state = self.release_all_held_now();
            return Ok(self.error_result(
                ActionError::PermissionDenied {
                    permission: "portal_remote_desktop".to_string(),
                },
                held_state,
            ));
        }
        if permissions.post_input == PermissionState::Denied {
            let held_state = self.release_all_held_now();
            return Ok(self.error_result(
                ActionError::PermissionDenied {
                    permission: "post_input".to_string(),
                },
                held_state,
            ));
        }
        if permissions.listen_input == PermissionState::Denied {
            let held_state = self.release_all_held_now();
            return Ok(self.error_result(
                ActionError::PermissionDenied {
                    permission: "listen_input".to_string(),
                },
                held_state,
            ));
        }

        let display = self.find_display(target.display_id)?;
        let start_gen = self.takeover_gen.load(Ordering::Acquire);
        let result = self.dispatch_action_sync(display.bounds, action, start_gen);

        let executed_at_ms = unix_time_ms();
        let post_cursor = self.observer.cursor_position();
        match result {
            Ok(()) => Ok(DesktopActionResult {
                ok: true,
                error: None,
                post_cursor,
                executed_at_ms,
                held_state: self.held_state(),
            }),
            Err(err) => {
                let held_state = if matches!(
                    err,
                    ActionError::Halted
                        | ActionError::UserTakeover
                        | ActionError::PermissionDenied { .. }
                ) {
                    self.release_all_held_now()
                } else {
                    self.held_state()
                };
                Ok(DesktopActionResult {
                    ok: false,
                    error: Some(err),
                    post_cursor,
                    executed_at_ms,
                    held_state,
                })
            }
        }
    }

    fn dispatch_action_sync(
        &self,
        bounds: GlobalCgRect,
        action: DesktopAction,
        start_gen: u64,
    ) -> Result<(), ActionError> {
        let check_abort = |is_keyboard: bool| -> Result<(), ActionError> {
            if self.kill_switch.is_halted() {
                return Err(ActionError::Halted);
            }
            if self.takeover_gen.load(Ordering::Acquire) != start_gen {
                return Err(ActionError::UserTakeover);
            }
            if is_keyboard && self.observer.is_secure_event_input_enabled() {
                return Err(ActionError::SecureInputActive);
            }
            Ok(())
        };

        let check_point = |pt: GlobalCgPoint| -> Result<(), ActionError> {
            if !bounds.contains_point(pt) {
                return Err(ActionError::OutOfBounds);
            }
            Ok(())
        };

        match action {
            DesktopAction::MovePointer { point } => {
                check_point(point)?;
                check_abort(false)?;
                self.actuator.move_pointer(point)?;
                self.record_last_point(point);
                Ok(())
            }
            DesktopAction::Click {
                point,
                button,
                count,
            } => {
                check_point(point)?;
                check_abort(false)?;
                self.record_last_point(point);
                let mut guard = HeldInputGuard::new(self.actuator.as_ref(), point);
                let clicks = count.max(1);
                for idx in 1..=clicks {
                    check_abort(false)?;
                    guard.push_mouse(button, point, idx)?;
                    guard.release_all_lifo();
                    if idx < clicks {
                        check_abort(false)?;
                    }
                }
                Ok(())
            }
            DesktopAction::MouseDown { point, button } => {
                check_point(point)?;
                check_abort(false)?;
                self.actuator.mouse_button(point, button, true, 1)?;
                self.record_last_point(point);
                self.push_persistent_held(HeldInput::Mouse { button });
                Ok(())
            }
            DesktopAction::MouseUp { point, button } => {
                check_point(point)?;
                self.actuator.mouse_button(point, button, false, 1)?;
                self.record_last_point(point);
                self.remove_persistent_held(HeldInput::Mouse { button });
                Ok(())
            }
            DesktopAction::Drag {
                from,
                to,
                button,
                steps,
            } => {
                check_point(from)?;
                check_point(to)?;
                check_abort(false)?;
                self.actuator.move_pointer(from)?;
                self.record_last_point(from);
                let mut guard = HeldInputGuard::new(self.actuator.as_ref(), from);
                guard.push_mouse(button, from, 1)?;
                let total_steps = u32::from(steps.max(1));
                for step in 1..=total_steps {
                    if let Err(err) = check_abort(false) {
                        drop(guard);
                        self.release_all_held_now();
                        return Err(err);
                    }
                    let t = f64::from(step) / f64::from(total_steps);
                    let pt = GlobalCgPoint {
                        x: from.x + (to.x - from.x) * t,
                        y: from.y + (to.y - from.y) * t,
                    };
                    if let Err(err) = self.actuator.drag_pointer(pt, button) {
                        drop(guard);
                        self.release_all_held_now();
                        return Err(err);
                    }
                    guard.set_last_point(pt);
                    self.record_last_point(pt);
                }
                guard.release_all_lifo();
                Ok(())
            }
            DesktopAction::Scroll {
                point,
                delta_x,
                delta_y,
            } => {
                check_point(point)?;
                check_abort(false)?;
                self.actuator.scroll(point, delta_x, delta_y)?;
                self.record_last_point(point);
                Ok(())
            }
            DesktopAction::KeyPress { key, modifiers } => {
                check_abort(true)?;
                let last = self.current_last_point();
                let mut guard = HeldInputGuard::new(self.actuator.as_ref(), last);
                guard.push_key(key, modifiers)?;
                guard.release_all_lifo();
                Ok(())
            }
            DesktopAction::KeyDown { key } => {
                check_abort(true)?;
                self.actuator.key_event(key, KeyModifiers::default(), true)?;
                self.push_persistent_held(HeldInput::Key { key });
                Ok(())
            }
            DesktopAction::KeyUp { key } => {
                self.actuator
                    .key_event(key, KeyModifiers::default(), false)?;
                self.remove_persistent_held(HeldInput::Key { key });
                Ok(())
            }
            DesktopAction::TypeText { text } => {
                check_abort(true)?;
                let chunks = chunk_utf16_no_surrogate_split(&text, 20);
                for chunk in chunks {
                    check_abort(true)?;
                    self.actuator.type_utf16_chunk(&chunk)?;
                }
                Ok(())
            }
            DesktopAction::ReleaseAllHeld => {
                self.release_all_held_now();
                Ok(())
            }
        }
    }

    pub fn update_overlay(
        &self,
        target: &DesktopTarget,
        command: &OverlayCommand,
    ) -> Result<(), ActionError> {
        self.verify_boot_id(target)?;
        self.overlay.apply(command)
    }

    fn record_last_point(&self, point: GlobalCgPoint) {
        if let Ok(mut guard) = self.last_point.lock() {
            *guard = point;
        }
    }

    fn current_last_point(&self) -> GlobalCgPoint {
        self.last_point
            .lock()
            .map(|g| *g)
            .unwrap_or(GlobalCgPoint { x: 0.0, y: 0.0 })
    }

    fn push_persistent_held(&self, input: HeldInput) {
        if let Ok(mut guard) = self.active_held.lock() {
            guard.push(input);
        }
    }

    fn remove_persistent_held(&self, input: HeldInput) {
        if let Ok(mut guard) = self.active_held.lock() {
            if let Some(pos) = guard.iter().rposition(|item| *item == input) {
                guard.remove(pos);
            }
        }
    }

    fn error_result(&self, error: ActionError, held_state: HeldInputState) -> DesktopActionResult {
        DesktopActionResult {
            ok: false,
            error: Some(error),
            post_cursor: self.observer.cursor_position(),
            executed_at_ms: unix_time_ms(),
            held_state,
        }
    }
}

impl Drop for SpokeDesktopSession {
    fn drop(&mut self) {
        let _ = self.release_all_held_now();
    }
}

fn compute_output_dimensions(
    source_rect: GlobalCgRect,
    scale_factor: f64,
    max_width: u32,
    max_height: u32,
) -> (u32, u32) {
    let sw = source_rect.width.max(1.0);
    let sh = source_rect.height.max(1.0);
    let sf = if scale_factor.is_finite() && scale_factor > 0.0 {
        scale_factor
    } else {
        1.0
    };
    let native_w = sw * sf;
    let native_h = sh * sf;
    let fit = (f64::from(max_width.max(1)) / native_w)
        .min(f64::from(max_height.max(1)) / native_h)
        .min(1.0);
    let w = (native_w * fit).round().clamp(1.0, f64::from(max_width.max(1))) as u32;
    let h = (native_h * fit).round().clamp(1.0, f64::from(max_height.max(1))) as u32;
    (w, h)
}

pub struct LocalDesktopExecutor {
    session: Arc<SpokeDesktopSession>,
}

impl LocalDesktopExecutor {
    pub fn new(session: Arc<SpokeDesktopSession>) -> Self {
        Self { session }
    }

    pub fn session(&self) -> &Arc<SpokeDesktopSession> {
        &self.session
    }
}

impl DesktopExecutor for LocalDesktopExecutor {
    fn probe_capabilities(
        &self,
    ) -> DesktopFuture<'_, Result<DesktopCapabilitiesSnapshot, ActionError>> {
        Box::pin(async move { Ok(self.session.probe_capabilities()) })
    }

    fn observe_display<'a>(
        &'a self,
        target: &'a DesktopTarget,
        crop: Option<GlobalCgRect>,
        max_width: u32,
        max_height: u32,
    ) -> DesktopFuture<'a, Result<ObservedFramePayload, ActionError>> {
        Box::pin(async move {
            self.session
                .observe_display(target, crop, max_width, max_height)
                .await
        })
    }

    fn inspect_focus<'a>(
        &'a self,
        target: &'a DesktopTarget,
    ) -> DesktopFuture<'a, Result<FocusedElementInfo, ActionError>> {
        Box::pin(async move { self.session.inspect_focus(target) })
    }

    fn execute_action<'a>(
        &'a self,
        target: &'a DesktopTarget,
        action: DesktopAction,
    ) -> DesktopFuture<'a, Result<DesktopActionResult, ActionError>> {
        Box::pin(async move { self.session.execute_action(target, action).await })
    }

    fn update_overlay<'a>(
        &'a self,
        target: &'a DesktopTarget,
        command: OverlayCommand,
    ) -> DesktopFuture<'a, Result<(), ActionError>> {
        Box::pin(async move { self.session.update_overlay(target, &command) })
    }
}

#[cfg(feature = "mesh")]
pub struct MeshDesktopExecutor {
    mesh: Arc<MeshServerHandle>,
    spoke_id: SpokeId,
    timeout: Duration,
    redactor: Arc<SecretRedactor>,
    next_task_id: AtomicU64,
}

#[cfg(feature = "mesh")]
impl MeshDesktopExecutor {
    pub fn new(
        mesh: Arc<MeshServerHandle>,
        spoke_id: SpokeId,
        timeout: Duration,
        redactor: Arc<SecretRedactor>,
    ) -> Self {
        Self {
            mesh,
            spoke_id,
            timeout,
            redactor,
            next_task_id: AtomicU64::new(900_000),
        }
    }

    fn alloc_task_id(&self) -> TaskId {
        TaskId(self.next_task_id.fetch_add(1, Ordering::Relaxed) + 1)
    }

    fn map_mesh_err(err: MeshError) -> ActionError {
        ActionError::Platform {
            message: err.to_string(),
        }
    }
}

#[cfg(feature = "mesh")]
impl DesktopExecutor for MeshDesktopExecutor {
    fn probe_capabilities(
        &self,
    ) -> DesktopFuture<'_, Result<DesktopCapabilitiesSnapshot, ActionError>> {
        Box::pin(async move {
            let task_id = self.alloc_task_id();
            let outcome = self
                .mesh
                .dispatch_task(
                    &self.spoke_id,
                    task_id,
                    RemoteTaskRequest::ProbeCapabilities,
                    None,
                    self.timeout,
                )
                .await
                .map_err(Self::map_mesh_err)?;
            match outcome {
                RemoteTaskOutcome::CapabilitiesProbed { capabilities } => {
                    Ok(DesktopCapabilitiesSnapshot {
                        window_system: capabilities.window_system,
                        session_boot_id: capabilities.session_boot_id,
                        displays: capabilities.displays,
                        can_capture_screen: capabilities.can_capture_screen,
                        can_inject_input: capabilities.can_inject_input,
                        can_render_overlay: capabilities.can_render_overlay,
                        keyboard_layout: capabilities.keyboard_layout,
                        permissions: capabilities.permissions,
                    })
                }
                RemoteTaskOutcome::Halted => Err(ActionError::Halted),
                RemoteTaskOutcome::Failed { error } => {
                    Err(ActionError::Platform { message: error })
                }
                other => Err(ActionError::Platform {
                    message: format!("unexpected probe outcome: {other:?}"),
                }),
            }
        })
    }

    fn observe_display<'a>(
        &'a self,
        target: &'a DesktopTarget,
        crop: Option<GlobalCgRect>,
        max_width: u32,
        max_height: u32,
    ) -> DesktopFuture<'a, Result<ObservedFramePayload, ActionError>> {
        Box::pin(async move {
            if target.spoke_id != self.spoke_id {
                return Err(ActionError::Platform {
                    message: "desktop target spoke_id mismatch".to_string(),
                });
            }
            let task_id = self.alloc_task_id();
            let outcome = self
                .mesh
                .dispatch_task(
                    &self.spoke_id,
                    task_id,
                    RemoteTaskRequest::ObserveDisplay {
                        target: target.clone(),
                        crop,
                        max_width,
                        max_height,
                    },
                    None,
                    self.timeout,
                )
                .await
                .map_err(Self::map_mesh_err)?;
            match outcome {
                RemoteTaskOutcome::DesktopObserved {
                    meta,
                    jpeg_base64,
                    visible_windows,
                    focused_private_browsing,
                } => {
                    if meta.target != *target {
                        return Err(ActionError::SessionBootIdMismatch {
                            expected: target.session_boot_id.as_str().to_string(),
                            actual: meta.target.session_boot_id.as_str().to_string(),
                        });
                    }
                    let mut decoded = Zeroizing::new(
                        STANDARD
                            .decode(jpeg_base64.as_bytes())
                            .map_err(|_| ActionError::Platform {
                                message: "invalid remote desktop jpeg base64".to_string(),
                            })?,
                    );
                    match crate::screen::parse_jpeg_dimensions(&decoded) {
                        Some((jw, jh))
                            if jw == meta.transform.encoded_width
                                && jh == meta.transform.encoded_height => {}
                        Some((jw, jh)) => {
                            return Err(ActionError::Platform {
                                message: format!(
                                    "remote jpeg dimensions {jw}x{jh} mismatch transform {}x{}",
                                    meta.transform.encoded_width, meta.transform.encoded_height
                                ),
                            });
                        }
                        None => {
                            return Err(ActionError::Platform {
                                message: "remote jpeg missing valid SOF dimensions".to_string(),
                            });
                        }
                    }
                    let active_proc = meta
                        .focused_window
                        .as_ref()
                        .map(|w| w.owner_name.as_str())
                        .unwrap_or("");
                    let active_bundle = meta
                        .focused_window
                        .as_ref()
                        .and_then(|w| w.bundle_id.as_deref());
                    let active_title = meta
                        .focused_window
                        .as_ref()
                        .map(|w| w.title.as_str())
                        .unwrap_or("");
                    let budget = if meta.is_crop {
                        FrameBudget::DesktopObservation
                    } else {
                        FrameBudget::TriageOverview
                    };
                    let audit = CaptureAuditInput {
                        active_process: active_proc,
                        active_bundle_id: active_bundle,
                        active_window_title: active_title,
                        private_browsing: focused_private_browsing,
                        visible_windows: &visible_windows,
                        transform: Some(&meta.transform),
                        redacted_regions: &meta.redacted_regions,
                        budget,
                    };
                    let raw = std::mem::take(&mut *decoded);
                    let frame = match self.redactor.redact_window_capture(
                        &audit,
                        meta.transform.encoded_width,
                        meta.transform.encoded_height,
                        raw,
                        meta.captured_at_ms,
                    ) {
                        CaptureRedactionOutcome::Allowed(frame) => frame,
                        CaptureRedactionOutcome::Blocked { matched_rule } => {
                            return Err(ActionError::PrivacyBlocked { rule: matched_rule });
                        }
                        CaptureRedactionOutcome::RejectedOversized { width, height } => {
                            return Err(ActionError::Platform {
                                message: format!(
                                    "remote frame {width}x{height} exceeded budget"
                                ),
                            });
                        }
                    };
                    Ok(ObservedFramePayload {
                        frame,
                        meta: *meta,
                        visible_windows,
                        focused_private_browsing,
                    })
                }
                RemoteTaskOutcome::Halted => Err(ActionError::Halted),
                RemoteTaskOutcome::Failed { error } => {
                    Err(ActionError::Platform { message: error })
                }
                other => Err(ActionError::Platform {
                    message: format!("unexpected observe outcome: {other:?}"),
                }),
            }
        })
    }

    fn inspect_focus<'a>(
        &'a self,
        target: &'a DesktopTarget,
    ) -> DesktopFuture<'a, Result<FocusedElementInfo, ActionError>> {
        Box::pin(async move {
            if target.spoke_id != self.spoke_id {
                return Err(ActionError::Platform {
                    message: "desktop target spoke_id mismatch".to_string(),
                });
            }
            let task_id = self.alloc_task_id();
            let outcome = self
                .mesh
                .dispatch_task(
                    &self.spoke_id,
                    task_id,
                    RemoteTaskRequest::InspectFocus {
                        target: target.clone(),
                    },
                    None,
                    self.timeout,
                )
                .await
                .map_err(Self::map_mesh_err)?;
            match outcome {
                RemoteTaskOutcome::FocusInspected { focused } => Ok(focused),
                RemoteTaskOutcome::Halted => Err(ActionError::Halted),
                RemoteTaskOutcome::Failed { error } => {
                    Err(ActionError::Platform { message: error })
                }
                other => Err(ActionError::Platform {
                    message: format!("unexpected inspect_focus outcome: {other:?}"),
                }),
            }
        })
    }

    fn execute_action<'a>(
        &'a self,
        target: &'a DesktopTarget,
        action: DesktopAction,
    ) -> DesktopFuture<'a, Result<DesktopActionResult, ActionError>> {
        Box::pin(async move {
            if target.spoke_id != self.spoke_id {
                return Err(ActionError::Platform {
                    message: "desktop target spoke_id mismatch".to_string(),
                });
            }
            let task_id = self.alloc_task_id();
            let outcome = self
                .mesh
                .dispatch_task(
                    &self.spoke_id,
                    task_id,
                    RemoteTaskRequest::ExecuteDesktopAction {
                        target: target.clone(),
                        action,
                    },
                    None,
                    self.timeout,
                )
                .await
                .map_err(Self::map_mesh_err)?;
            match outcome {
                RemoteTaskOutcome::DesktopActionCompleted { result } => Ok(result),
                RemoteTaskOutcome::Halted => Err(ActionError::Halted),
                RemoteTaskOutcome::Failed { error } => {
                    Err(ActionError::Platform { message: error })
                }
                other => Err(ActionError::Platform {
                    message: format!("unexpected execute_action outcome: {other:?}"),
                }),
            }
        })
    }

    fn update_overlay<'a>(
        &'a self,
        target: &'a DesktopTarget,
        command: OverlayCommand,
    ) -> DesktopFuture<'a, Result<(), ActionError>> {
        Box::pin(async move {
            if target.spoke_id != self.spoke_id {
                return Err(ActionError::Platform {
                    message: "desktop target spoke_id mismatch".to_string(),
                });
            }
            let task_id = self.alloc_task_id();
            let outcome = self
                .mesh
                .dispatch_task(
                    &self.spoke_id,
                    task_id,
                    RemoteTaskRequest::UpdateOverlay {
                        target: target.clone(),
                        command,
                    },
                    None,
                    self.timeout,
                )
                .await
                .map_err(Self::map_mesh_err)?;
            match outcome {
                RemoteTaskOutcome::OverlayUpdated => Ok(()),
                RemoteTaskOutcome::Halted => Err(ActionError::Halted),
                RemoteTaskOutcome::Failed { error } => {
                    Err(ActionError::Platform { message: error })
                }
                other => Err(ActionError::Platform {
                    message: format!("unexpected update_overlay outcome: {other:?}"),
                }),
            }
        })
    }
}
