use autarky_core::desktop::{
    ActionError, CapturePixelRect, DisplayId, FocusEditability, GlobalCgPoint, GlobalCgRect,
    KeyModifiers, MouseButton, NamedKey,
};
use autarky_runtime::desktop::{DesktopActuator, HeldInputGuard};
use autarky_runtime::desktop_cross_os::{
    classify_linux_focus_editability, classify_win32_focus_editability,
    encode_baseline_jpeg_rgb24, named_key_to_linux_evdev_code, named_key_to_win32_vk,
    named_key_to_xkb_or_linux_name, normalize_win32_virtual_desktop_point,
    ordered_modifier_keys_down, ordered_modifier_keys_up, paint_rgb24_black_boxes,
    parse_hyprland_clients_json, parse_hyprland_cursorpos, parse_hyprland_monitors_json,
    parse_linux_drm_vram_bytes, parse_nvidia_smi_vram_mib, parse_ppm_p6_rgb24,
    parse_win32_keyboard_layout_id, parse_xrandr_geometry, run_command_output_bounded,
    scale_letterbox_rgb24, win32_vk_is_extended, Rgb24Size, WINDOWS_SYNTHETIC_EXTRA_INFO,
};
use autarky_runtime::screen::parse_jpeg_dimensions;
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const ALL_NAMED_KEYS: [NamedKey; 66] = [
    NamedKey::Enter,
    NamedKey::Tab,
    NamedKey::Escape,
    NamedKey::Backspace,
    NamedKey::Delete,
    NamedKey::Space,
    NamedKey::Up,
    NamedKey::Down,
    NamedKey::Left,
    NamedKey::Right,
    NamedKey::Home,
    NamedKey::End,
    NamedKey::PageUp,
    NamedKey::PageDown,
    NamedKey::F1,
    NamedKey::F2,
    NamedKey::F3,
    NamedKey::F4,
    NamedKey::F5,
    NamedKey::F6,
    NamedKey::F7,
    NamedKey::F8,
    NamedKey::F9,
    NamedKey::F10,
    NamedKey::F11,
    NamedKey::F12,
    NamedKey::Command,
    NamedKey::Control,
    NamedKey::Alt,
    NamedKey::Shift,
    NamedKey::KeyA,
    NamedKey::KeyB,
    NamedKey::KeyC,
    NamedKey::KeyD,
    NamedKey::KeyE,
    NamedKey::KeyF,
    NamedKey::KeyG,
    NamedKey::KeyH,
    NamedKey::KeyI,
    NamedKey::KeyJ,
    NamedKey::KeyK,
    NamedKey::KeyL,
    NamedKey::KeyM,
    NamedKey::KeyN,
    NamedKey::KeyO,
    NamedKey::KeyP,
    NamedKey::KeyQ,
    NamedKey::KeyR,
    NamedKey::KeyS,
    NamedKey::KeyT,
    NamedKey::KeyU,
    NamedKey::KeyV,
    NamedKey::KeyW,
    NamedKey::KeyX,
    NamedKey::KeyY,
    NamedKey::KeyZ,
    NamedKey::Digit0,
    NamedKey::Digit1,
    NamedKey::Digit2,
    NamedKey::Digit3,
    NamedKey::Digit4,
    NamedKey::Digit5,
    NamedKey::Digit6,
    NamedKey::Digit7,
    NamedKey::Digit8,
    NamedKey::Digit9,
];

#[test]
fn win32_virtual_desktop_normalization_handles_negative_origins_and_rejects_invalid() {
    assert_eq!(WINDOWS_SYNTHETIC_EXTRA_INFO, 0x4155_5441);

    let (x0, y0) = normalize_win32_virtual_desktop_point(
        GlobalCgPoint {
            x: -1920.0,
            y: -1080.0,
        },
        -1920,
        -1080,
        3840,
        2160,
    )
    .expect("origin point");
    assert_eq!((x0, y0), (0, 0));

    let (xm, ym) = normalize_win32_virtual_desktop_point(
        GlobalCgPoint { x: 0.0, y: 0.0 },
        -1920,
        -1080,
        3840,
        2160,
    )
    .expect("primary origin");
    assert_eq!(xm, 32_776);
    assert_eq!(ym, 32_783);

    let (x1, y1) = normalize_win32_virtual_desktop_point(
        GlobalCgPoint {
            x: 1919.0,
            y: 1079.0,
        },
        -1920,
        -1080,
        3840,
        2160,
    )
    .expect("far corner");
    assert_eq!((x1, y1), (65_535, 65_535));

    let (xc, yc) = normalize_win32_virtual_desktop_point(
        GlobalCgPoint {
            x: 1920.0,
            y: 1080.0,
        },
        -1920,
        -1080,
        3840,
        2160,
    )
    .expect("inclusive outer edge clamps to 65535");
    assert_eq!((xc, yc), (65_535, 65_535));

    assert_eq!(
        normalize_win32_virtual_desktop_point(
            GlobalCgPoint {
                x: -1921.0,
                y: 0.0
            },
            -1920,
            -1080,
            3840,
            2160,
        ),
        Err(ActionError::OutOfBounds)
    );
    assert_eq!(
        normalize_win32_virtual_desktop_point(
            GlobalCgPoint {
                x: f64::NAN,
                y: 0.0
            },
            0,
            0,
            1920,
            1080,
        ),
        Err(ActionError::OutOfBounds)
    );
    assert!(normalize_win32_virtual_desktop_point(
        GlobalCgPoint { x: 0.0, y: 0.0 },
        0,
        0,
        0,
        1080,
    )
    .is_err());
    assert!(normalize_win32_virtual_desktop_point(
        GlobalCgPoint { x: 0.0, y: 0.0 },
        0,
        0,
        1920,
        -10,
    )
    .is_err());
}

#[test]
fn win32_key_and_layout_mappings_are_complete_and_unique() {
    let mut vks = HashSet::new();
    for key in ALL_NAMED_KEYS {
        let vk = named_key_to_win32_vk(key);
        assert!(vk > 0, "vk must be nonzero for {key:?}");
        assert!(vks.insert(vk), "duplicate vk {vk:#x} for {key:?}");
    }
    assert_eq!(vks.len(), 66);
    assert_eq!(named_key_to_win32_vk(NamedKey::Enter), 0x0D);
    assert_eq!(named_key_to_win32_vk(NamedKey::Tab), 0x09);
    assert_eq!(named_key_to_win32_vk(NamedKey::Escape), 0x1B);
    assert_eq!(named_key_to_win32_vk(NamedKey::Backspace), 0x08);
    assert_eq!(named_key_to_win32_vk(NamedKey::Delete), 0x2E);
    assert_eq!(named_key_to_win32_vk(NamedKey::Space), 0x20);
    assert_eq!(named_key_to_win32_vk(NamedKey::F1), 0x70);
    assert_eq!(named_key_to_win32_vk(NamedKey::F12), 0x7B);
    assert_eq!(named_key_to_win32_vk(NamedKey::Command), 0x5B);
    assert_eq!(named_key_to_win32_vk(NamedKey::Control), 0x11);
    assert_eq!(named_key_to_win32_vk(NamedKey::Alt), 0x12);
    assert_eq!(named_key_to_win32_vk(NamedKey::Shift), 0x10);
    assert_eq!(named_key_to_win32_vk(NamedKey::KeyA), 0x41);
    assert_eq!(named_key_to_win32_vk(NamedKey::KeyZ), 0x5A);
    assert_eq!(named_key_to_win32_vk(NamedKey::Digit0), 0x30);
    assert_eq!(named_key_to_win32_vk(NamedKey::Digit9), 0x39);
    assert!(win32_vk_is_extended(named_key_to_win32_vk(NamedKey::Delete)));
    assert!(win32_vk_is_extended(named_key_to_win32_vk(NamedKey::Left)));
    assert!(!win32_vk_is_extended(named_key_to_win32_vk(NamedKey::KeyA)));

    assert_eq!(parse_win32_keyboard_layout_id(0x0409), "en-US");
    assert_eq!(parse_win32_keyboard_layout_id(0x0C0A), "es-ES");
    assert_eq!(parse_win32_keyboard_layout_id(0x040A), "es-ES");
    assert_eq!(parse_win32_keyboard_layout_id(0x040C), "fr-FR");
    assert_eq!(parse_win32_keyboard_layout_id(0x0407), "de-DE");
    assert_eq!(parse_win32_keyboard_layout_id(0x0419), "win32-lang-0419");
}

#[test]
fn linux_key_mappings_are_complete_and_unique() {
    let mut names = HashSet::new();
    let mut codes = HashSet::new();
    for key in ALL_NAMED_KEYS {
        let name = named_key_to_xkb_or_linux_name(key);
        assert!(!name.is_empty());
        assert!(names.insert(name), "duplicate xkb name {name}");
        let code = named_key_to_linux_evdev_code(key);
        assert!(code > 0);
        assert!(codes.insert(code), "duplicate evdev code {code}");
    }
    assert_eq!(names.len(), 66);
    assert_eq!(codes.len(), 66);
    assert_eq!(named_key_to_xkb_or_linux_name(NamedKey::Enter), "Return");
    assert_eq!(named_key_to_xkb_or_linux_name(NamedKey::Command), "Super_L");
    assert_eq!(named_key_to_linux_evdev_code(NamedKey::Enter), 28);
    assert_eq!(named_key_to_linux_evdev_code(NamedKey::Command), 125);
    assert_eq!(named_key_to_linux_evdev_code(NamedKey::Escape), 1);
}

#[test]
fn vram_parsers_handle_nvidia_smi_multi_gpu_and_drm_sysfs() {
    assert_eq!(parse_nvidia_smi_vram_mib("8192\n"), Some(8.0));
    assert_eq!(
        parse_nvidia_smi_vram_mib("4096\n24576\n[N/A]\n\n"),
        Some(24.0)
    );
    assert_eq!(parse_nvidia_smi_vram_mib("N/A\n0\n-5\n"), None);
    assert_eq!(parse_linux_drm_vram_bytes("8589934592\n"), Some(8.0));
    assert_eq!(parse_linux_drm_vram_bytes("0\n"), None);
    assert_eq!(parse_linux_drm_vram_bytes("not-a-number"), None);
}

#[test]
fn hyprland_monitors_clients_and_cursor_parsers_handle_fractional_scales() {
    let monitors_json = r#"[
        {
            "id": 0,
            "name": "DP-1",
            "x": 0,
            "y": 0,
            "width": 2560,
            "height": 1440,
            "scale": 1.25,
            "refreshRate": 143.99,
            "focused": true,
            "transform": 0
        },
        {
            "id": 1,
            "name": "DP-2",
            "x": -1280,
            "y": -200,
            "width": 1920,
            "height": 1080,
            "scale": 1.5,
            "refreshRate": 60.0,
            "focused": false,
            "transform": 1
        },
        {
            "id": 2,
            "name": "eDP-1",
            "x": 2048,
            "y": 0,
            "width": 3024,
            "height": 1964,
            "scale": 2.0,
            "refreshRate": 120.0,
            "focused": false,
            "transform": 0
        }
    ]"#;
    let displays = parse_hyprland_monitors_json(monitors_json).expect("monitors");
    assert_eq!(displays.len(), 3);
    assert_eq!(displays[0].display_id, DisplayId(0));
    assert!(displays[0].is_primary);
    assert!((displays[0].bounds.width - 2048.0).abs() < 1e-6);
    assert!((displays[0].bounds.height - 1152.0).abs() < 1e-6);
    assert_eq!(displays[0].refresh_hz, Some(144));

    assert_eq!(displays[1].display_id, DisplayId(1));
    assert!(!displays[1].is_primary);
    assert_eq!(displays[1].bounds.x, -1280.0);
    assert_eq!(displays[1].bounds.y, -200.0);
    assert_eq!(displays[1].pixel_width, 1080);
    assert_eq!(displays[1].pixel_height, 1920);
    assert!((displays[1].bounds.width - 720.0).abs() < 1e-6);
    assert!((displays[1].bounds.height - 1280.0).abs() < 1e-6);

    assert!((displays[2].bounds.width - 1512.0).abs() < 1e-6);
    assert!((displays[2].bounds.height - 982.0).abs() < 1e-6);

    let clients_json = r#"[
        {
            "address": "0x55a1b2c3",
            "at": [100, 50],
            "size": [900, 700],
            "class": "org.mozilla.firefox",
            "title": "Docs — Mozilla Firefox (Private Browsing)",
            "mapped": true,
            "hidden": false,
            "floating": true
        },
        {
            "address": "0x55a1b2c4",
            "at": [0, 0],
            "size": [800, 600],
            "class": "kitty",
            "title": "shell",
            "mapped": true,
            "hidden": true,
            "floating": false
        }
    ]"#;
    let windows =
        parse_hyprland_clients_json(clients_json, Some("0x55A1B2C3")).expect("clients");
    assert_eq!(windows.len(), 2);
    assert_eq!(windows[0].window_id, 0x55a1_b2c3);
    assert!(windows[0].is_frontmost);
    assert!(windows[0].private_browsing);
    assert_eq!(windows[0].layer, 1);
    assert_eq!(windows[0].alpha, 1.0);
    assert_eq!(
        windows[0].bounds,
        GlobalCgRect {
            x: 100.0,
            y: 50.0,
            width: 900.0,
            height: 700.0
        }
    );
    assert!(!windows[1].is_frontmost);
    assert!(!windows[1].private_browsing);
    assert_eq!(windows[1].layer, 0);
    assert_eq!(windows[1].alpha, 0.0);

    assert_eq!(
        parse_hyprland_cursorpos("1234, -567\n"),
        Some(GlobalCgPoint {
            x: 1234.0,
            y: -567.0
        })
    );
    assert_eq!(parse_hyprland_cursorpos("bad input"), None);
}

#[test]
fn ppm_p6_parser_handles_comments_and_rejects_bad_inputs() {
    let mut raw = b"P6\n# grim capture\n2 2\n# maxval\n255\n".to_vec();
    let pixels = [255u8, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255];
    raw.extend_from_slice(&pixels);
    let (w, h, out) = parse_ppm_p6_rgb24(&raw).expect("valid ppm");
    assert_eq!((w, h), (2, 2));
    assert_eq!(&out[..], &pixels);

    assert!(parse_ppm_p6_rgb24(b"P3\n1 1\n255\n0 0 0").is_err());
    assert!(parse_ppm_p6_rgb24(b"P6\n2 2\n65535\n0000").is_err());
    assert!(parse_ppm_p6_rgb24(b"P6\n2 2\n255\n\x01\x02\x03").is_err());
}

#[test]
fn letterbox_redaction_and_baseline_jpeg_encoder_round_trip() {
    let src_w = 16u32;
    let src_h = 8u32;
    let mut src = vec![0u8; (src_w * src_h * 3) as usize];
    for px in src.as_chunks_mut::<3>().0 {
        px[0] = 220;
        px[1] = 140;
        px[2] = 60;
    }

    let mut dst = scale_letterbox_rgb24(
        &src,
        Rgb24Size {
            width: src_w,
            height: src_h,
        },
        Rgb24Size {
            width: 32,
            height: 32,
        },
        CapturePixelRect {
            x: 0,
            y: 8,
            width: 32,
            height: 16,
        },
    );
    assert_eq!(dst.len(), 32 * 32 * 3);
    assert_eq!(&dst[0..3], &[0, 0, 0]);
    let bottom_idx = (31 * 32 + 16) * 3;
    assert_eq!(&dst[bottom_idx..bottom_idx + 3], &[0, 0, 0]);
    let center_idx = (16 * 32 + 16) * 3;
    assert_eq!(&dst[center_idx..center_idx + 3], &[220, 140, 60]);

    paint_rgb24_black_boxes(
        &mut dst,
        32,
        32,
        &[
            CapturePixelRect {
                x: 12,
                y: 12,
                width: 8,
                height: 8,
            },
            CapturePixelRect {
                x: 30,
                y: 30,
                width: 100,
                height: 100,
            },
        ],
    );
    for y in 12..20usize {
        for x in 12..20usize {
            let idx = (y * 32 + x) * 3;
            assert_eq!(&dst[idx..idx + 3], &[0, 0, 0]);
        }
    }

    let jpeg = encode_baseline_jpeg_rgb24(&dst, 32, 32).expect("jpeg encode");
    assert!(jpeg.len() > 200);
    assert_eq!(&jpeg[0..2], &[0xFF, 0xD8]);
    assert_eq!(&jpeg[jpeg.len() - 2..], &[0xFF, 0xD9]);
    let has_sof0 = jpeg.windows(2).any(|w| w == [0xFF, 0xC0]);
    assert!(has_sof0, "expected SOF0 baseline marker");
    assert_eq!(parse_jpeg_dimensions(&jpeg), Some((32, 32)));

    let odd = vec![128u8; 19 * 13 * 3];
    let odd_jpeg = encode_baseline_jpeg_rgb24(&odd, 19, 13).expect("odd jpeg encode");
    assert_eq!(parse_jpeg_dimensions(&odd_jpeg), Some((19, 13)));
}

#[derive(Default)]
struct RecordingKeyActuator {
    events: Arc<Mutex<Vec<(NamedKey, KeyModifiers, bool)>>>,
}

impl DesktopActuator for RecordingKeyActuator {
    fn move_pointer(&self, _point: GlobalCgPoint) -> Result<(), ActionError> {
        Ok(())
    }

    fn drag_pointer(&self, _point: GlobalCgPoint, _button: MouseButton) -> Result<(), ActionError> {
        Ok(())
    }

    fn mouse_button(
        &self,
        _point: GlobalCgPoint,
        _button: MouseButton,
        _is_down: bool,
        _click_count: u8,
    ) -> Result<(), ActionError> {
        Ok(())
    }

    fn scroll(&self, _point: GlobalCgPoint, _dx: i32, _dy: i32) -> Result<(), ActionError> {
        Ok(())
    }

    fn key_event(
        &self,
        key: NamedKey,
        modifiers: KeyModifiers,
        is_down: bool,
    ) -> Result<(), ActionError> {
        self.events
            .lock()
            .expect("recording actuator lock")
            .push((key, modifiers, is_down));
        Ok(())
    }

    fn type_utf16_chunk(&self, _units: &[u16]) -> Result<(), ActionError> {
        Ok(())
    }
}

#[test]
fn ordered_modifiers_and_held_input_guard_release_exact_modifiers() {
    let mods = KeyModifiers {
        command: true,
        control: true,
        alt: false,
        shift: true,
    };
    assert_eq!(
        ordered_modifier_keys_down(mods),
        vec![NamedKey::Command, NamedKey::Control, NamedKey::Shift]
    );
    assert_eq!(
        ordered_modifier_keys_up(mods),
        vec![NamedKey::Shift, NamedKey::Control, NamedKey::Command]
    );

    let actuator = RecordingKeyActuator::default();
    let alt_mod = KeyModifiers {
        alt: true,
        ..KeyModifiers::default()
    };
    {
        let mut guard = HeldInputGuard::new(&actuator, GlobalCgPoint { x: 0.0, y: 0.0 });
        guard.push_key(NamedKey::KeyC, mods).expect("key c down");
        guard
            .push_key(NamedKey::KeyV, alt_mod)
            .expect("key v down");
    }
    let recorded = actuator.events.lock().expect("events").clone();
    assert_eq!(
        recorded,
        vec![
            (NamedKey::KeyC, mods, true),
            (NamedKey::KeyV, alt_mod, true),
            (NamedKey::KeyV, alt_mod, false),
            (NamedKey::KeyC, mods, false),
        ]
    );
}

#[test]
fn win32_and_linux_focus_editability_classifiers_cover_known_and_fail_closed_cases() {
    assert_eq!(
        classify_win32_focus_editability("Edit", 0x0020, true, 0),
        ("secure_text_field".to_string(), FocusEditability::NonEditable, true)
    );
    assert_eq!(
        classify_win32_focus_editability("RichEdit20W", 0x0800, false, 0),
        ("text_field".to_string(), FocusEditability::NonEditable, false)
    );
    assert_eq!(
        classify_win32_focus_editability("Edit", 0, false, 0),
        ("text_field".to_string(), FocusEditability::Editable, false)
    );
    assert_eq!(
        classify_win32_focus_editability("Scintilla", 0, false, 0),
        ("text_field".to_string(), FocusEditability::Editable, false)
    );
    assert_eq!(
        classify_win32_focus_editability("CASCADIA_HOSTING_WINDOW_CLASS", 0, false, 0),
        ("terminal".to_string(), FocusEditability::Editable, false)
    );
    assert_eq!(
        classify_win32_focus_editability("Shell_TrayWnd", 0, false, 0),
        ("window".to_string(), FocusEditability::NonEditable, false)
    );
    assert_eq!(
        classify_win32_focus_editability("CustomView", 0, true, 0),
        ("text_field".to_string(), FocusEditability::Editable, false)
    );
    assert_eq!(
        classify_win32_focus_editability("CustomView", 0, false, 0x0088),
        ("text_field".to_string(), FocusEditability::Editable, false)
    );
    assert_eq!(
        classify_win32_focus_editability("Chrome_WidgetWin_1", 0, false, 0),
        ("window".to_string(), FocusEditability::Unknown, false)
    );

    assert_eq!(
        classify_linux_focus_editability("hyprlock", ""),
        ("auth_prompt".to_string(), FocusEditability::NonEditable, true)
    );
    assert_eq!(
        classify_linux_focus_editability("pinentry-gtk-2", ""),
        ("auth_prompt".to_string(), FocusEditability::NonEditable, true)
    );
    assert_eq!(
        classify_linux_focus_editability("", "Authentication Required"),
        ("auth_prompt".to_string(), FocusEditability::NonEditable, true)
    );
    assert_eq!(
        classify_linux_focus_editability("Alacritty", "zsh"),
        ("terminal".to_string(), FocusEditability::Editable, false)
    );
    assert_eq!(
        classify_linux_focus_editability("com.mitchellh.ghostty", "shell"),
        ("terminal".to_string(), FocusEditability::Editable, false)
    );
    assert_eq!(
        classify_linux_focus_editability("waybar", ""),
        ("window".to_string(), FocusEditability::NonEditable, false)
    );
    assert_eq!(
        classify_linux_focus_editability("firefox", "kitty docs"),
        ("window".to_string(), FocusEditability::Unknown, false)
    );
}

#[cfg(unix)]
#[test]
fn run_command_output_bounded_handles_success_exit_missing_and_timeout() {
    let ok = run_command_output_bounded("sh", &["-c", "printf hello"], Duration::from_secs(2), true)
        .expect("bounded ok");
    assert_eq!(ok, b"hello");

    let discarded =
        run_command_output_bounded("sh", &["-c", "printf ignored"], Duration::from_secs(2), false)
            .expect("bounded discard");
    assert!(discarded.is_empty());

    let nonzero = run_command_output_bounded("sh", &["-c", "exit 7"], Duration::from_secs(2), true)
        .expect_err("nonzero must fail");
    assert!(matches!(nonzero, ActionError::Platform { .. }));

    let missing = run_command_output_bounded(
        "autarky-nonexistent-binary-check",
        &[],
        Duration::from_secs(1),
        true,
    )
    .expect_err("missing must fail");
    assert!(matches!(missing, ActionError::PermissionDenied { .. }));

    let timed_out =
        run_command_output_bounded("sleep", &["5"], Duration::from_millis(80), false)
            .expect_err("timeout must kill child");
    assert!(matches!(timed_out, ActionError::Platform { .. }));
}

#[test]
fn hyprland_filters_zero_sized_monitors_and_xrandr_parses_signed_offsets() {
    let raw = r#"[
        {
            "id": 0,
            "name": "DP-1",
            "x": 0,
            "y": 0,
            "width": 1920,
            "height": 1080,
            "scale": 1.0,
            "focused": true
        },
        {
            "id": 1,
            "name": "HEADLESS-1",
            "x": 0,
            "y": 0,
            "width": 0,
            "height": 1080,
            "scale": 1.0,
            "focused": false
        },
        {
            "id": 2,
            "name": "HEADLESS-2",
            "x": 0,
            "y": 0,
            "width": 1920,
            "height": 0,
            "scale": 1.0,
            "focused": false
        }
    ]"#;
    let displays = parse_hyprland_monitors_json(raw).expect("monitors");
    assert_eq!(displays.len(), 1);
    assert_eq!(displays[0].name, "DP-1");

    assert_eq!(
        parse_xrandr_geometry("1920x1080+0+0"),
        Some((0, 0, 1920, 1080))
    );
    assert_eq!(
        parse_xrandr_geometry("1920x1080-1920+0"),
        Some((-1920, 0, 1920, 1080))
    );
    assert_eq!(
        parse_xrandr_geometry("1050x1680-1050-1050"),
        Some((-1050, -1050, 1050, 1680))
    );
    assert_eq!(
        parse_xrandr_geometry("2560x1440+-2560+300"),
        Some((-2560, 300, 2560, 1440))
    );
    assert_eq!(parse_xrandr_geometry("0x1080+0+0"), None);
    assert_eq!(parse_xrandr_geometry("1920x1080"), None);
    assert_eq!(parse_xrandr_geometry("1920x1080+0+0extra"), None);
}
