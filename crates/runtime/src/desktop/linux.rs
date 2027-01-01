use crate::desktop::{
    CapturedDesktopImage, DesktopActuator, DesktopFuture, DesktopObserver, DesktopOverlay,
};
use crate::desktop_cross_os::{
    encode_baseline_jpeg_rgb24, named_key_to_linux_evdev_code, named_key_to_xkb_or_linux_name,
    ordered_modifier_keys_down, ordered_modifier_keys_up, paint_rgb24_black_boxes,
    parse_hyprland_clients_json, parse_hyprland_cursorpos, parse_hyprland_monitors_json,
    parse_linux_drm_vram_bytes, parse_nvidia_smi_vram_mib, parse_ppm_p6_rgb24,
    parse_xrandr_geometry, scale_letterbox_rgb24, ModifierLatch, Rgb24Size,
};
use crate::screen::is_private_window_title;
use autarky_core::desktop::{
    ActionError, CapturePixelRect, DisplayDescriptor, DisplayId, FocusEditability,
    FocusedElementInfo, FrameTransform, GlobalCgPoint, GlobalCgRect, KeyModifiers, MouseButton,
    NamedKey, OverlayCommand, OverlayId, OverlayItem, PermissionPosture, PermissionState,
    VisibleWindowInfo, WindowSystem,
};
use serde::Deserialize;
use std::collections::HashMap;
use std::process::Command;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

const LINUX_CMD_TIMEOUT: Duration = Duration::from_secs(5);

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

fn command_exists(bin: &str) -> bool {
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path).any(|dir| dir.join(bin).is_file())
}

fn run_stdout(bin: &str, args: &[&str]) -> Result<String, ActionError> {
    let output = Command::new(bin).args(args).output().map_err(|err| {
        ActionError::Platform {
            message: format!("{bin} unavailable: {err}"),
        }
    })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(ActionError::Platform {
            message: format!("{bin} failed: {stderr}"),
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

async fn run_bytes_async(bin: &str, args: &[&str]) -> Result<Vec<u8>, ActionError> {
    let mut cmd = tokio::process::Command::new(bin);
    cmd.args(args).kill_on_drop(true);
    let output = tokio::time::timeout(LINUX_CMD_TIMEOUT, cmd.output())
        .await
        .map_err(|_| ActionError::Platform {
            message: format!("{bin} timed out after {LINUX_CMD_TIMEOUT:?}"),
        })?
        .map_err(|err| ActionError::Platform {
            message: format!("{bin} unavailable: {err}"),
        })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(ActionError::Platform {
            message: format!("{bin} failed: {stderr}"),
        });
    }
    Ok(output.stdout)
}

async fn run_stdout_async(bin: &str, args: &[&str]) -> Result<String, ActionError> {
    let bytes = run_bytes_async(bin, args).await?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

#[derive(Deserialize)]
struct HyprActiveWindow {
    #[serde(default)]
    address: String,
    #[serde(default)]
    class: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    at: [i32; 2],
    #[serde(default)]
    size: [i32; 2],
}

fn query_hyprland_active_window() -> Option<HyprActiveWindow> {
    let raw = run_stdout("hyprctl", &["-j", "activewindow"]).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "{}" {
        return None;
    }
    serde_json::from_str(trimmed).ok()
}

fn parse_xrandr_displays(raw: &str) -> Vec<DisplayDescriptor> {
    let mut displays = Vec::new();
    let mut next_id = 1u32;
    for line in raw.lines() {
        if !line.contains(" connected ") {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(name) = parts.next() else {
            continue;
        };
        let is_primary = line.contains(" primary ");
        let geom = parts.find(|tok| {
            tok.contains('x') && (tok.contains('+') || tok.contains('-'))
        });
        let Some((x, y, w, h)) = geom.and_then(parse_xrandr_geometry) else {
            continue;
        };
        displays.push(DisplayDescriptor {
            display_id: DisplayId(next_id),
            name: name.to_string(),
            is_primary,
            bounds: GlobalCgRect {
                x: f64::from(x),
                y: f64::from(y),
                width: f64::from(w),
                height: f64::from(h),
            },
            pixel_width: w,
            pixel_height: h,
            scale_factor: 1.0,
            refresh_hz: None,
        });
        next_id = next_id.saturating_add(1);
    }
    displays
}

fn parse_xdotool_cursor(raw: &str) -> Option<GlobalCgPoint> {
    let mut x = None;
    let mut y = None;
    for line in raw.lines() {
        let trimmed = line.trim();
        if let Some(val) = trimmed.strip_prefix("X=") {
            x = val.parse::<f64>().ok();
        } else if let Some(val) = trimmed.strip_prefix("Y=") {
            y = val.parse::<f64>().ok();
        }
    }
    Some(GlobalCgPoint { x: x?, y: y? })
}

pub struct LinuxDesktopObserver;

impl DesktopObserver for LinuxDesktopObserver {
    fn window_system(&self) -> WindowSystem {
        detect_window_system()
    }

    fn probe_permissions(&self) -> PermissionPosture {
        let ws = detect_window_system();
        let has_portal = has_xdg_desktop_portal();
        let portal_fallback = if has_portal {
            PermissionState::Unknown
        } else {
            PermissionState::Denied
        };
        let (screen_recording, post_input, accessibility, portal) = match ws {
            WindowSystem::WaylandHyprland => {
                let has_grim = command_exists("grim");
                let has_inp = command_exists("ydotool") || command_exists("wtype");
                let has_hyprctl = command_exists("hyprctl");
                let has_native = has_grim || has_inp || has_hyprctl;
                (
                    if has_grim {
                        PermissionState::Granted
                    } else {
                        portal_fallback
                    },
                    if has_inp {
                        PermissionState::Granted
                    } else {
                        portal_fallback
                    },
                    if has_hyprctl {
                        PermissionState::Granted
                    } else {
                        PermissionState::Unknown
                    },
                    if has_native {
                        PermissionState::NotApplicable
                    } else {
                        portal_fallback
                    },
                )
            }
            WindowSystem::X11 => {
                let has_xdotool = command_exists("xdotool");
                let has_xrandr = command_exists("xrandr");
                let has_native = has_xdotool || has_xrandr;
                (
                    PermissionState::Unknown,
                    if has_xdotool {
                        PermissionState::Granted
                    } else {
                        PermissionState::Denied
                    },
                    if has_xdotool {
                        PermissionState::Granted
                    } else {
                        PermissionState::Unknown
                    },
                    if has_native {
                        PermissionState::NotApplicable
                    } else {
                        portal_fallback
                    },
                )
            }
            _ => (
                PermissionState::Denied,
                PermissionState::Denied,
                PermissionState::Denied,
                PermissionState::Denied,
            ),
        };
        PermissionPosture {
            screen_recording,
            accessibility,
            post_input,
            listen_input: PermissionState::Unknown,
            portal_remote_desktop: portal,
            elevated_uipi_restricted: false,
            secure_event_input_active: false,
        }
    }

    fn list_displays(&self) -> Result<Vec<DisplayDescriptor>, ActionError> {
        match detect_window_system() {
            WindowSystem::WaylandHyprland => {
                let raw = run_stdout("hyprctl", &["-j", "monitors"])?;
                parse_hyprland_monitors_json(&raw)
            }
            WindowSystem::X11 => {
                let raw = run_stdout("xrandr", &["--query"])?;
                Ok(parse_xrandr_displays(&raw))
            }
            _ => Ok(Vec::new()),
        }
    }

    fn visible_windows(&self) -> Result<Vec<VisibleWindowInfo>, ActionError> {
        match detect_window_system() {
            WindowSystem::WaylandHyprland => {
                let active_addr = query_hyprland_active_window()
                    .map(|w| w.address)
                    .filter(|a| !a.is_empty());
                let raw = run_stdout("hyprctl", &["-j", "clients"])?;
                parse_hyprland_clients_json(&raw, active_addr.as_deref())
            }
            WindowSystem::X11 => Ok(Vec::new()),
            _ => Ok(Vec::new()),
        }
    }

    fn focused_element(&self) -> Result<FocusedElementInfo, ActionError> {
        match detect_window_system() {
            WindowSystem::WaylandHyprland => {
                let active = query_hyprland_active_window().ok_or_else(|| ActionError::Platform {
                    message: "no active hyprland window".to_string(),
                })?;
                let private_browsing = is_private_window_title(&active.title);
                let element_bounds = (active.size[0] > 0 && active.size[1] > 0).then_some(
                    GlobalCgRect {
                        x: f64::from(active.at[0]),
                        y: f64::from(active.at[1]),
                        width: f64::from(active.size[0]),
                        height: f64::from(active.size[1]),
                    },
                );
                let bundle_id = (!active.class.trim().is_empty()).then(|| active.class.clone());
                Ok(FocusedElementInfo {
                    app_name: active.class,
                    bundle_id,
                    window_title: active.title,
                    role: Some("window".to_string()),
                    editability: FocusEditability::Unknown,
                    value_preview: None,
                    secure_input_enabled: false,
                    element_bounds,
                    private_browsing,
                })
            }
            WindowSystem::X11 => {
                let title = run_stdout("xdotool", &["getactivewindow", "getwindowname"])
                    .map(|s| s.trim().to_string())
                    .map_err(|_| ActionError::PermissionDenied {
                        permission: "x11_xdotool".to_string(),
                    })?;
                let private_browsing = is_private_window_title(&title);
                Ok(FocusedElementInfo {
                    app_name: String::new(),
                    bundle_id: None,
                    window_title: title,
                    role: Some("window".to_string()),
                    editability: FocusEditability::Unknown,
                    value_preview: None,
                    secure_input_enabled: false,
                    element_bounds: None,
                    private_browsing,
                })
            }
            _ => Err(ActionError::PermissionDenied {
                permission: "portal_remote_desktop".to_string(),
            }),
        }
    }

    fn cursor_position(&self) -> Option<GlobalCgPoint> {
        match detect_window_system() {
            WindowSystem::WaylandHyprland => {
                let raw = run_stdout("hyprctl", &["cursorpos"]).ok()?;
                parse_hyprland_cursorpos(&raw)
            }
            WindowSystem::X11 => {
                let raw = run_stdout("xdotool", &["getmouselocation", "--shell"]).ok()?;
                parse_xdotool_cursor(&raw)
            }
            _ => None,
        }
    }

    fn keyboard_layout(&self) -> Option<String> {
        std::env::var("XKB_DEFAULT_LAYOUT").ok()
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
        let ws = detect_window_system();
        let boxes = black_boxes_px.to_vec();
        Box::pin(async move {
            match ws {
                WindowSystem::Headless => Err(ActionError::PermissionDenied {
                    permission: "portal_remote_desktop".to_string(),
                }),
                WindowSystem::WaylandHyprland => {
                    if !command_exists("grim") {
                        return Err(ActionError::PermissionDenied {
                            permission: "grim".to_string(),
                        });
                    }
                    let raw_monitors = run_stdout_async("hyprctl", &["-j", "monitors"]).await?;
                    let displays = parse_hyprland_monitors_json(&raw_monitors)?;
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
                    let gx = rect.x.floor() as i32;
                    let gy = rect.y.floor() as i32;
                    let gw = rect.width.ceil().max(1.0) as u32;
                    let gh = rect.height.ceil().max(1.0) as u32;
                    let geom = format!("{gx},{gy} {gw}x{gh}");
                    let raw_ppm = run_bytes_async("grim", &["-t", "ppm", "-g", &geom, "-"]).await?;
                    tokio::task::spawn_blocking(move || {
                        let (src_w, src_h, rgb) = parse_ppm_p6_rgb24(&raw_ppm)?;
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
                        message: format!("linux capture processing task failed: {err}"),
                    })?
                }
                WindowSystem::X11 => Err(ActionError::Platform {
                    message: "x11 screen capture backend requires portal or compositor helper"
                        .to_string(),
                }),
                _ => Err(ActionError::Platform {
                    message: "unsupported linux window system".to_string(),
                }),
            }
        })
    }
}

fn linux_modifier_latch() -> &'static Mutex<ModifierLatch> {
    static LATCH: OnceLock<Mutex<ModifierLatch>> = OnceLock::new();
    LATCH.get_or_init(|| Mutex::new(ModifierLatch::default()))
}

fn linux_modifier_xkb_name(key: NamedKey) -> &'static str {
    match key {
        NamedKey::Command => "logo",
        NamedKey::Control => "ctrl",
        NamedKey::Alt => "alt",
        NamedKey::Shift => "shift",
        other => named_key_to_xkb_or_linux_name(other),
    }
}

fn linux_xdotool_modifier_name(key: NamedKey) -> &'static str {
    match key {
        NamedKey::Command => "Super_L",
        NamedKey::Control => "Control_L",
        NamedKey::Alt => "Alt_L",
        NamedKey::Shift => "Shift_L",
        other => named_key_to_xkb_or_linux_name(other),
    }
}

fn ydotool_mouse_code(button: MouseButton, is_down: bool) -> &'static str {
    match (button, is_down) {
        (MouseButton::Left, true) => "0x40",
        (MouseButton::Left, false) => "0x80",
        (MouseButton::Right, true) => "0x41",
        (MouseButton::Right, false) => "0x81",
        (MouseButton::Middle, true) => "0x42",
        (MouseButton::Middle, false) => "0x82",
    }
}

fn xdotool_button_num(button: MouseButton) -> &'static str {
    match button {
        MouseButton::Left => "1",
        MouseButton::Middle => "2",
        MouseButton::Right => "3",
    }
}

fn run_status(bin: &str, args: &[String]) -> Result<(), ActionError> {
    let status = Command::new(bin).args(args).status().map_err(|err| {
        ActionError::PermissionDenied {
            permission: format!("{bin}: {err}"),
        }
    })?;
    if !status.success() {
        return Err(ActionError::Platform {
            message: format!("{bin} exited with {status}"),
        });
    }
    Ok(())
}

pub struct LinuxDesktopActuator;

impl LinuxDesktopActuator {
    fn ensure_backend(&self) -> Result<WindowSystem, ActionError> {
        let ws = detect_window_system();
        match ws {
            WindowSystem::WaylandHyprland => {
                if command_exists("ydotool") || command_exists("wtype") {
                    Ok(ws)
                } else {
                    Err(ActionError::PermissionDenied {
                        permission: "portal_remote_desktop".to_string(),
                    })
                }
            }
            WindowSystem::X11 => {
                if command_exists("xdotool") {
                    Ok(ws)
                } else {
                    Err(ActionError::PermissionDenied {
                        permission: "x11_xdotool".to_string(),
                    })
                }
            }
            _ => Err(ActionError::PermissionDenied {
                permission: "portal_remote_desktop".to_string(),
            }),
        }
    }
}

impl DesktopActuator for LinuxDesktopActuator {
    fn move_pointer(&self, point: GlobalCgPoint) -> Result<(), ActionError> {
        let ws = self.ensure_backend()?;
        let x = point.x.round() as i32;
        let y = point.y.round() as i32;
        match ws {
            WindowSystem::WaylandHyprland => {
                if command_exists("hyprctl") {
                    run_status(
                        "hyprctl",
                        &[
                            "--".to_string(),
                            "dispatch".to_string(),
                            "movecursor".to_string(),
                            x.to_string(),
                            y.to_string(),
                        ],
                    )
                } else if command_exists("ydotool") {
                    run_status(
                        "ydotool",
                        &[
                            "mousemove".to_string(),
                            "--absolute".to_string(),
                            "-x".to_string(),
                            x.to_string(),
                            "-y".to_string(),
                            y.to_string(),
                        ],
                    )
                } else {
                    Err(ActionError::PermissionDenied {
                        permission: "ydotool".to_string(),
                    })
                }
            }
            WindowSystem::X11 => run_status(
                "xdotool",
                &[
                    "mousemove".to_string(),
                    "--".to_string(),
                    x.to_string(),
                    y.to_string(),
                ],
            ),
            _ => Err(ActionError::PermissionDenied {
                permission: "portal_remote_desktop".to_string(),
            }),
        }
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
        let ws = self.ensure_backend()?;
        self.move_pointer(point)?;
        match ws {
            WindowSystem::WaylandHyprland => {
                if command_exists("ydotool") {
                    run_status(
                        "ydotool",
                        &[
                            "click".to_string(),
                            ydotool_mouse_code(button, is_down).to_string(),
                        ],
                    )
                } else {
                    Err(ActionError::PermissionDenied {
                        permission: "ydotool".to_string(),
                    })
                }
            }
            WindowSystem::X11 => {
                let op = if is_down { "mousedown" } else { "mouseup" };
                run_status(
                    "xdotool",
                    &[op.to_string(), xdotool_button_num(button).to_string()],
                )
            }
            _ => Err(ActionError::PermissionDenied {
                permission: "portal_remote_desktop".to_string(),
            }),
        }
    }

    fn scroll(&self, point: GlobalCgPoint, delta_x: i32, delta_y: i32) -> Result<(), ActionError> {
        let ws = self.ensure_backend()?;
        self.move_pointer(point)?;
        match ws {
            WindowSystem::WaylandHyprland => {
                if command_exists("ydotool") {
                    run_status(
                        "ydotool",
                        &[
                            "mousemove".to_string(),
                            "--wheel".to_string(),
                            "-x".to_string(),
                            delta_x.to_string(),
                            "-y".to_string(),
                            delta_y.to_string(),
                        ],
                    )
                } else {
                    Err(ActionError::PermissionDenied {
                        permission: "ydotool".to_string(),
                    })
                }
            }
            WindowSystem::X11 => {
                if delta_y != 0 {
                    let btn = if delta_y > 0 { "4" } else { "5" };
                    let count = delta_y.unsigned_abs().max(1);
                    run_status(
                        "xdotool",
                        &[
                            "click".to_string(),
                            "--repeat".to_string(),
                            count.to_string(),
                            btn.to_string(),
                        ],
                    )?;
                }
                if delta_x != 0 {
                    let btn = if delta_x > 0 { "7" } else { "6" };
                    let count = delta_x.unsigned_abs().max(1);
                    run_status(
                        "xdotool",
                        &[
                            "click".to_string(),
                            "--repeat".to_string(),
                            count.to_string(),
                            btn.to_string(),
                        ],
                    )?;
                }
                Ok(())
            }
            _ => Err(ActionError::PermissionDenied {
                permission: "portal_remote_desktop".to_string(),
            }),
        }
    }

    fn key_event(
        &self,
        key: NamedKey,
        modifiers: KeyModifiers,
        is_down: bool,
    ) -> Result<(), ActionError> {
        let ws = self.ensure_backend()?;
        let eff_modifiers = if is_down {
            if let Ok(mut latch) = linux_modifier_latch().lock() {
                latch.record_key_down(key, modifiers);
            }
            modifiers
        } else {
            linux_modifier_latch()
                .lock()
                .map(|mut latch| latch.take_release_modifiers(key, modifiers))
                .unwrap_or(modifiers)
        };
        match ws {
            WindowSystem::WaylandHyprland => {
                if command_exists("ydotool") {
                    let key_code = named_key_to_linux_evdev_code(key);
                    let mut args = vec!["key".to_string()];
                    if is_down {
                        for mkey in ordered_modifier_keys_down(eff_modifiers) {
                            let code = named_key_to_linux_evdev_code(mkey);
                            args.push(format!("{code}:1"));
                        }
                        args.push(format!("{key_code}:1"));
                    } else {
                        args.push(format!("{key_code}:0"));
                        for mkey in ordered_modifier_keys_up(eff_modifiers) {
                            let code = named_key_to_linux_evdev_code(mkey);
                            args.push(format!("{code}:0"));
                        }
                    }
                    run_status("ydotool", &args)
                } else if command_exists("wtype") {
                    let key_name = named_key_to_xkb_or_linux_name(key);
                    let mut args = Vec::new();
                    if is_down {
                        for mkey in ordered_modifier_keys_down(eff_modifiers) {
                            args.push("-M".to_string());
                            args.push(linux_modifier_xkb_name(mkey).to_string());
                        }
                        args.push("-P".to_string());
                        args.push(key_name.to_string());
                    } else {
                        args.push("-p".to_string());
                        args.push(key_name.to_string());
                        for mkey in ordered_modifier_keys_up(eff_modifiers) {
                            args.push("-m".to_string());
                            args.push(linux_modifier_xkb_name(mkey).to_string());
                        }
                    }
                    run_status("wtype", &args)
                } else {
                    Err(ActionError::PermissionDenied {
                        permission: "portal_remote_desktop".to_string(),
                    })
                }
            }
            WindowSystem::X11 => {
                let key_name = named_key_to_xkb_or_linux_name(key);
                if is_down {
                    for mkey in ordered_modifier_keys_down(eff_modifiers) {
                        run_status(
                            "xdotool",
                            &[
                                "keydown".to_string(),
                                linux_xdotool_modifier_name(mkey).to_string(),
                            ],
                        )?;
                    }
                    run_status("xdotool", &["keydown".to_string(), key_name.to_string()])
                } else {
                    let key_res =
                        run_status("xdotool", &["keyup".to_string(), key_name.to_string()]);
                    let mut first_err = key_res.err();
                    for mkey in ordered_modifier_keys_up(eff_modifiers) {
                        if let Err(err) = run_status(
                            "xdotool",
                            &[
                                "keyup".to_string(),
                                linux_xdotool_modifier_name(mkey).to_string(),
                            ],
                        ) {
                            if first_err.is_none() {
                                first_err = Some(err);
                            }
                        }
                    }
                    match first_err {
                        Some(err) => Err(err),
                        None => Ok(()),
                    }
                }
            }
            _ => Err(ActionError::PermissionDenied {
                permission: "portal_remote_desktop".to_string(),
            }),
        }
    }

    fn type_utf16_chunk(&self, units: &[u16]) -> Result<(), ActionError> {
        let ws = self.ensure_backend()?;
        let text = String::from_utf16_lossy(units);
        match ws {
            WindowSystem::WaylandHyprland => {
                if command_exists("wtype") {
                    run_status("wtype", &["--".to_string(), text])
                } else if command_exists("ydotool") {
                    run_status("ydotool", &["type".to_string(), "--".to_string(), text])
                } else {
                    Err(ActionError::PermissionDenied {
                        permission: "portal_remote_desktop".to_string(),
                    })
                }
            }
            WindowSystem::X11 => run_status(
                "xdotool",
                &[
                    "type".to_string(),
                    "--clearmodifiers".to_string(),
                    "--".to_string(),
                    text,
                ],
            ),
            _ => Err(ActionError::PermissionDenied {
                permission: "portal_remote_desktop".to_string(),
            }),
        }
    }
}

fn overlay_items() -> &'static Mutex<HashMap<(DisplayId, OverlayId), OverlayItem>> {
    static ITEMS: OnceLock<Mutex<HashMap<(DisplayId, OverlayId), OverlayItem>>> = OnceLock::new();
    ITEMS.get_or_init(|| Mutex::new(HashMap::new()))
}

pub struct LinuxDesktopOverlay;

impl LinuxDesktopOverlay {
    pub fn snapshot() -> Vec<(DisplayId, OverlayId, OverlayItem)> {
        overlay_items()
            .lock()
            .map(|guard| {
                guard
                    .iter()
                    .map(|((did, oid), item)| (*did, oid.clone(), item.clone()))
                    .collect()
            })
            .unwrap_or_default()
    }
}

impl DesktopOverlay for LinuxDesktopOverlay {
    fn can_render(&self) -> bool {
        false
    }

    fn apply(&self, command: &OverlayCommand) -> Result<(), ActionError> {
        let mut guard = overlay_items().lock().map_err(|_| ActionError::Platform {
            message: "linux overlay state poisoned".to_string(),
        })?;
        match command {
            OverlayCommand::Upsert {
                display_id,
                id,
                item,
            } => {
                guard.insert((*display_id, id.clone()), item.clone());
            }
            OverlayCommand::Clear { display_id, id } => {
                guard.remove(&(*display_id, id.clone()));
            }
            OverlayCommand::ClearDisplay { display_id } => {
                guard.retain(|(d, _), _| d != display_id);
            }
            OverlayCommand::ClearAll => {
                guard.clear();
            }
        }
        Ok(())
    }
}

pub fn probe_linux_vram_gib() -> f32 {
    let mut best = 0.0f32;
    if let Ok(entries) = std::fs::read_dir("/sys/class/drm") {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if !name_str.starts_with("card") || name_str.contains('-') {
                continue;
            }
            let path = entry.path().join("device/mem_info_vram_total");
            if let Ok(raw) = std::fs::read_to_string(path) {
                if let Some(gib) = parse_linux_drm_vram_bytes(&raw) {
                    best = best.max(gib);
                }
            }
        }
    }
    if best > 0.0 {
        return best;
    }
    Command::new("nvidia-smi")
        .args(["--query-gpu=memory.total", "--format=csv,noheader,nounits"])
        .output()
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| parse_nvidia_smi_vram_mib(&String::from_utf8_lossy(&out.stdout)))
        .unwrap_or(0.0)
}
