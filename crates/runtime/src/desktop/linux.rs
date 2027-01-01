use crate::desktop::{
    CapturedDesktopImage, DesktopActuator, DesktopFuture, DesktopObserver, DesktopOverlay,
};
use crate::desktop_cross_os::{
    encode_baseline_jpeg_rgb24, named_key_to_linux_evdev_code, named_key_to_xkb_or_linux_name,
    paint_rgb24_black_boxes, parse_hyprland_clients_json, parse_hyprland_cursorpos,
    parse_hyprland_monitors_json, parse_linux_drm_vram_bytes, parse_nvidia_smi_vram_mib,
    parse_ppm_p6_rgb24, scale_letterbox_rgb24, Rgb24Size,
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

fn run_bytes(bin: &str, args: &[&str]) -> Result<Vec<u8>, ActionError> {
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
    Ok(output.stdout)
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
        let Some(geom_str) = geom else {
            continue;
        };
        let Some((res_part, rest)) = geom_str.split_once('+') else {
            continue;
        };
        let Some((w_str, h_str)) = res_part.split_once('x') else {
            continue;
        };
        let mut offsets = rest.split('+');
        let (Ok(w), Ok(h), Some(x_str), Some(y_str)) = (
            w_str.parse::<u32>(),
            h_str.parse::<u32>(),
            offsets.next(),
            offsets.next(),
        ) else {
            continue;
        };
        let (Ok(x), Ok(y)) = (x_str.parse::<i32>(), y_str.parse::<i32>()) else {
            continue;
        };
        if w == 0 || h == 0 {
            continue;
        }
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
        let portal = if has_xdg_desktop_portal() {
            PermissionState::Unknown
        } else {
            PermissionState::Denied
        };
        let (screen_recording, post_input, accessibility) = match ws {
            WindowSystem::WaylandHyprland => {
                let cap = if command_exists("grim") {
                    PermissionState::Granted
                } else {
                    portal
                };
                let inp = if command_exists("ydotool") || command_exists("wtype") {
                    PermissionState::Granted
                } else {
                    portal
                };
                let acc = if command_exists("hyprctl") {
                    PermissionState::Granted
                } else {
                    PermissionState::Unknown
                };
                (cap, inp, acc)
            }
            WindowSystem::X11 => {
                let inp = if command_exists("xdotool") {
                    PermissionState::Granted
                } else {
                    PermissionState::Denied
                };
                let acc = if command_exists("xdotool") {
                    PermissionState::Granted
                } else {
                    PermissionState::Unknown
                };
                (PermissionState::Unknown, inp, acc)
            }
            _ => (PermissionState::Denied, PermissionState::Denied, PermissionState::Denied),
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
                    let displays = LinuxDesktopObserver.list_displays()?;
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
                    let raw_ppm = run_bytes("grim", &["-t", "ppm", "-g", &geom, "-"])?;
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

fn modifier_evdev_codes(modifiers: KeyModifiers) -> Vec<u16> {
    let mut codes = Vec::with_capacity(4);
    if modifiers.command {
        codes.push(named_key_to_linux_evdev_code(NamedKey::Command));
    }
    if modifiers.control {
        codes.push(named_key_to_linux_evdev_code(NamedKey::Control));
    }
    if modifiers.alt {
        codes.push(named_key_to_linux_evdev_code(NamedKey::Alt));
    }
    if modifiers.shift {
        codes.push(named_key_to_linux_evdev_code(NamedKey::Shift));
    }
    codes
}

fn modifier_xkb_names(modifiers: KeyModifiers) -> Vec<&'static str> {
    let mut names = Vec::with_capacity(4);
    if modifiers.command {
        names.push("logo");
    }
    if modifiers.control {
        names.push("ctrl");
    }
    if modifiers.alt {
        names.push("alt");
    }
    if modifiers.shift {
        names.push("shift");
    }
    names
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
        let _ = self.move_pointer(point);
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
        let _ = self.move_pointer(point);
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
        match ws {
            WindowSystem::WaylandHyprland => {
                if command_exists("ydotool") {
                    let key_code = named_key_to_linux_evdev_code(key);
                    let mods = modifier_evdev_codes(modifiers);
                    let mut args = vec!["key".to_string()];
                    let state = if is_down { "1" } else { "0" };
                    if is_down {
                        for m in mods {
                            args.push(format!("{m}:1"));
                        }
                        args.push(format!("{key_code}:{state}"));
                    } else {
                        args.push(format!("{key_code}:{state}"));
                        for m in mods.into_iter().rev() {
                            args.push(format!("{m}:0"));
                        }
                    }
                    run_status("ydotool", &args)
                } else if command_exists("wtype") {
                    let key_name = named_key_to_xkb_or_linux_name(key);
                    let flag = if is_down { "-P" } else { "-p" };
                    let mut args = Vec::new();
                    for m in modifier_xkb_names(modifiers) {
                        args.push(if is_down { "-M" } else { "-m" }.to_string());
                        args.push(m.to_string());
                    }
                    args.push(flag.to_string());
                    args.push(key_name.to_string());
                    run_status("wtype", &args)
                } else {
                    Err(ActionError::PermissionDenied {
                        permission: "portal_remote_desktop".to_string(),
                    })
                }
            }
            WindowSystem::X11 => {
                let op = if is_down { "keydown" } else { "keyup" };
                let key_name = named_key_to_xkb_or_linux_name(key);
                run_status("xdotool", &[op.to_string(), key_name.to_string()])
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
