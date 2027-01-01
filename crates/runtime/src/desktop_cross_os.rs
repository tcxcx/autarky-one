use crate::screen::is_private_window_title;
use autarky_core::desktop::{
    ActionError, CapturePixelRect, DisplayDescriptor, DisplayId, FocusEditability, GlobalCgPoint,
    GlobalCgRect, KeyModifiers, NamedKey, VisibleWindowInfo,
};
use serde::Deserialize;
use std::io::{ErrorKind, Read};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

pub const WINDOWS_SYNTHETIC_EXTRA_INFO: usize = 0x4155_5441;

pub fn normalize_win32_virtual_desktop_point(
    pt: GlobalCgPoint,
    virtual_origin_x: i32,
    virtual_origin_y: i32,
    virtual_width: i32,
    virtual_height: i32,
) -> Result<(i32, i32), ActionError> {
    if virtual_width <= 0 || virtual_height <= 0 {
        return Err(ActionError::Platform {
            message: "invalid win32 virtual desktop dimensions".to_string(),
        });
    }
    if !pt.x.is_finite() || !pt.y.is_finite() {
        return Err(ActionError::OutOfBounds);
    }
    let ox = f64::from(virtual_origin_x);
    let oy = f64::from(virtual_origin_y);
    let max_x = (i64::from(virtual_origin_x) + i64::from(virtual_width)) as f64;
    let max_y = (i64::from(virtual_origin_y) + i64::from(virtual_height)) as f64;
    if pt.x < ox || pt.x > max_x || pt.y < oy || pt.y > max_y {
        return Err(ActionError::OutOfBounds);
    }
    let span_x = f64::from((virtual_width - 1).max(1));
    let span_y = f64::from((virtual_height - 1).max(1));
    let norm_x = (((pt.x - ox) * 65_535.0) / span_x)
        .round()
        .clamp(0.0, 65_535.0) as i32;
    let norm_y = (((pt.y - oy) * 65_535.0) / span_y)
        .round()
        .clamp(0.0, 65_535.0) as i32;
    Ok((norm_x, norm_y))
}

pub fn named_key_to_win32_vk(key: NamedKey) -> u16 {
    match key {
        NamedKey::Enter => 0x0D,
        NamedKey::Tab => 0x09,
        NamedKey::Escape => 0x1B,
        NamedKey::Backspace => 0x08,
        NamedKey::Delete => 0x2E,
        NamedKey::Space => 0x20,
        NamedKey::Up => 0x26,
        NamedKey::Down => 0x28,
        NamedKey::Left => 0x25,
        NamedKey::Right => 0x27,
        NamedKey::Home => 0x24,
        NamedKey::End => 0x23,
        NamedKey::PageUp => 0x21,
        NamedKey::PageDown => 0x22,
        NamedKey::F1 => 0x70,
        NamedKey::F2 => 0x71,
        NamedKey::F3 => 0x72,
        NamedKey::F4 => 0x73,
        NamedKey::F5 => 0x74,
        NamedKey::F6 => 0x75,
        NamedKey::F7 => 0x76,
        NamedKey::F8 => 0x77,
        NamedKey::F9 => 0x78,
        NamedKey::F10 => 0x79,
        NamedKey::F11 => 0x7A,
        NamedKey::F12 => 0x7B,
        NamedKey::Command => 0x5B,
        NamedKey::Control => 0x11,
        NamedKey::Alt => 0x12,
        NamedKey::Shift => 0x10,
        NamedKey::KeyA => 0x41,
        NamedKey::KeyB => 0x42,
        NamedKey::KeyC => 0x43,
        NamedKey::KeyD => 0x44,
        NamedKey::KeyE => 0x45,
        NamedKey::KeyF => 0x46,
        NamedKey::KeyG => 0x47,
        NamedKey::KeyH => 0x48,
        NamedKey::KeyI => 0x49,
        NamedKey::KeyJ => 0x4A,
        NamedKey::KeyK => 0x4B,
        NamedKey::KeyL => 0x4C,
        NamedKey::KeyM => 0x4D,
        NamedKey::KeyN => 0x4E,
        NamedKey::KeyO => 0x4F,
        NamedKey::KeyP => 0x50,
        NamedKey::KeyQ => 0x51,
        NamedKey::KeyR => 0x52,
        NamedKey::KeyS => 0x53,
        NamedKey::KeyT => 0x54,
        NamedKey::KeyU => 0x55,
        NamedKey::KeyV => 0x56,
        NamedKey::KeyW => 0x57,
        NamedKey::KeyX => 0x58,
        NamedKey::KeyY => 0x59,
        NamedKey::KeyZ => 0x5A,
        NamedKey::Digit0 => 0x30,
        NamedKey::Digit1 => 0x31,
        NamedKey::Digit2 => 0x32,
        NamedKey::Digit3 => 0x33,
        NamedKey::Digit4 => 0x34,
        NamedKey::Digit5 => 0x35,
        NamedKey::Digit6 => 0x36,
        NamedKey::Digit7 => 0x37,
        NamedKey::Digit8 => 0x38,
        NamedKey::Digit9 => 0x39,
    }
}

pub fn win32_vk_is_extended(vk: u16) -> bool {
    matches!(
        vk,
        0x21..=0x28 | 0x2E | 0x5B | 0x5C
    )
}

pub fn parse_win32_keyboard_layout_id(hkl_low_word: u16) -> String {
    match hkl_low_word {
        0x0409 => "en-US".to_string(),
        0x0809 => "en-GB".to_string(),
        0x0C0A | 0x040A => "es-ES".to_string(),
        0x080A => "es-MX".to_string(),
        0x040C => "fr-FR".to_string(),
        0x0407 => "de-DE".to_string(),
        0x0410 => "it-IT".to_string(),
        0x0416 => "pt-BR".to_string(),
        0x0816 => "pt-PT".to_string(),
        0x0411 => "ja-JP".to_string(),
        0x0804 => "zh-CN".to_string(),
        0x0404 => "zh-TW".to_string(),
        0x0412 => "ko-KR".to_string(),
        other => format!("win32-lang-{other:04x}"),
    }
}

pub fn parse_nvidia_smi_vram_mib(stdout: &str) -> Option<f32> {
    let mut best_mib: Option<f64> = None;
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let first = trimmed.split(',').next().unwrap_or(trimmed).trim();
        let Ok(mib) = first.parse::<f64>() else {
            continue;
        };
        if mib.is_finite() && mib > 0.0 {
            best_mib = Some(best_mib.map_or(mib, |cur| cur.max(mib)));
        }
    }
    best_mib.map(|mib| (mib / 1024.0) as f32)
}

pub fn parse_linux_drm_vram_bytes(raw: &str) -> Option<f32> {
    let bytes = raw.trim().parse::<u64>().ok()?;
    if bytes == 0 {
        return None;
    }
    Some((bytes as f64 / (1024.0 * 1024.0 * 1024.0)) as f32)
}

pub fn paint_rgb24_black_boxes(
    rgb: &mut [u8],
    width: u32,
    height: u32,
    black_boxes: &[CapturePixelRect],
) {
    let Some(row_bytes) = (width as usize).checked_mul(3) else {
        return;
    };
    if row_bytes == 0 || height == 0 {
        return;
    }
    for rect in black_boxes {
        let x0 = rect.x.min(width) as usize;
        let y0 = rect.y.min(height) as usize;
        let x1 = rect.right().min(u64::from(width)) as usize;
        let y1 = rect.bottom().min(u64::from(height)) as usize;
        if x1 <= x0 || y1 <= y0 {
            continue;
        }
        let start_col = match x0.checked_mul(3) {
            Some(v) => v,
            None => continue,
        };
        let end_col = match x1.checked_mul(3) {
            Some(v) => v,
            None => continue,
        };
        for y in y0..y1 {
            let Some(row_start) = y.checked_mul(row_bytes) else {
                break;
            };
            let Some(slice_start) = row_start.checked_add(start_col) else {
                continue;
            };
            let Some(slice_end) = row_start.checked_add(end_col) else {
                continue;
            };
            if slice_start >= rgb.len() {
                break;
            }
            let clamped_end = slice_end.min(rgb.len());
            rgb[slice_start..clamped_end].fill(0);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgb24Size {
    pub width: u32,
    pub height: u32,
}

pub fn scale_letterbox_rgb24(
    src: &[u8],
    src_size: Rgb24Size,
    dst_size: Rgb24Size,
    content: CapturePixelRect,
) -> Zeroizing<Vec<u8>> {
    let src_w = src_size.width;
    let src_h = src_size.height;
    let dst_w = dst_size.width;
    let dst_h = dst_size.height;
    let content_x = content.x;
    let content_y = content.y;
    let content_w = content.width;
    let content_h = content.height;
    let dst_len = (dst_w as usize)
        .checked_mul(dst_h as usize)
        .and_then(|px| px.checked_mul(3))
        .unwrap_or(0);
    let mut dst = Zeroizing::new(vec![0u8; dst_len]);
    let expected_src = (src_w as usize)
        .checked_mul(src_h as usize)
        .and_then(|px| px.checked_mul(3));
    if src_w == 0
        || src_h == 0
        || dst_w == 0
        || dst_h == 0
        || content_w == 0
        || content_h == 0
        || expected_src.is_none_or(|len| src.len() < len)
    {
        return dst;
    }

    let x_start = content_x.min(dst_w);
    let y_start = content_y.min(dst_h);
    let x_end = (u64::from(content_x) + u64::from(content_w)).min(u64::from(dst_w)) as u32;
    let y_end = (u64::from(content_y) + u64::from(content_h)).min(u64::from(dst_h)) as u32;
    if x_end <= x_start || y_end <= y_start {
        return dst;
    }

    let src_max_x = (src_w - 1) as f64;
    let src_max_y = (src_h - 1) as f64;
    let cw = f64::from(content_w);
    let ch = f64::from(content_h);
    let src_stride = src_w as usize * 3;
    let dst_stride = dst_w as usize * 3;

    for dy in y_start..y_end {
        let v = if content_h > 1 {
            ((f64::from(dy - content_y) + 0.5) / ch * f64::from(src_h) - 0.5).clamp(0.0, src_max_y)
        } else {
            0.0
        };
        let sy0 = v.floor() as usize;
        let sy1 = (sy0 + 1).min(src_h as usize - 1);
        let fy = v - sy0 as f64;
        let row0 = sy0 * src_stride;
        let row1 = sy1 * src_stride;
        let dst_row = dy as usize * dst_stride;

        for dx in x_start..x_end {
            let u = if content_w > 1 {
                ((f64::from(dx - content_x) + 0.5) / cw * f64::from(src_w) - 0.5)
                    .clamp(0.0, src_max_x)
            } else {
                0.0
            };
            let sx0 = u.floor() as usize;
            let sx1 = (sx0 + 1).min(src_w as usize - 1);
            let fx = u - sx0 as f64;
            let c00 = row0 + sx0 * 3;
            let c10 = row0 + sx1 * 3;
            let c01 = row1 + sx0 * 3;
            let c11 = row1 + sx1 * 3;
            let dst_idx = dst_row + dx as usize * 3;

            let w00 = (1.0 - fx) * (1.0 - fy);
            let w10 = fx * (1.0 - fy);
            let w01 = (1.0 - fx) * fy;
            let w11 = fx * fy;
            for ch_idx in 0..3 {
                let val = f64::from(src[c00 + ch_idx]) * w00
                    + f64::from(src[c10 + ch_idx]) * w10
                    + f64::from(src[c01 + ch_idx]) * w01
                    + f64::from(src[c11 + ch_idx]) * w11;
                dst[dst_idx + ch_idx] = val.round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    dst
}

const JPEG_ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27,
    20, 13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58,
    59, 52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

const STD_LUMINANCE_QUANT: [u16; 64] = [
    16, 11, 10, 16, 24, 40, 51, 61, 12, 12, 14, 19, 26, 58, 60, 55, 14, 13, 16, 24, 40, 57, 69,
    56, 14, 17, 22, 29, 51, 87, 80, 62, 18, 22, 37, 56, 68, 109, 103, 77, 24, 35, 55, 64, 81, 104,
    113, 92, 49, 64, 78, 87, 103, 121, 120, 101, 72, 92, 95, 98, 112, 100, 103, 99,
];

const STD_CHROMINANCE_QUANT: [u16; 64] = [
    17, 18, 24, 47, 99, 99, 99, 99, 18, 21, 26, 66, 99, 99, 99, 99, 24, 26, 56, 99, 99, 99, 99,
    99, 47, 66, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99,
];

const STD_DC_LUM_BITS: [u8; 16] = [0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0];
const STD_DC_LUM_VALS: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];

const STD_DC_CHR_BITS: [u8; 16] = [0, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0];
const STD_DC_CHR_VALS: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];

const STD_AC_LUM_BITS: [u8; 16] = [0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 0x7d];
const STD_AC_LUM_VALS: [u8; 162] = [
    0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51, 0x61,
    0x07, 0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xa1, 0x08, 0x23, 0x42, 0xb1, 0xc1, 0x15, 0x52,
    0xd1, 0xf0, 0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0a, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x25,
    0x26, 0x27, 0x28, 0x29, 0x2a, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3a, 0x43, 0x44, 0x45,
    0x46, 0x47, 0x48, 0x49, 0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x63, 0x64,
    0x65, 0x66, 0x67, 0x68, 0x69, 0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x83,
    0x84, 0x85, 0x86, 0x87, 0x88, 0x89, 0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99,
    0x9a, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6,
    0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3, 0xc4, 0xc5, 0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3,
    0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda, 0xe1, 0xe2, 0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8,
    0xe9, 0xea, 0xf1, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8, 0xf9, 0xfa,
];

const STD_AC_CHR_BITS: [u8; 16] = [0, 2, 1, 2, 4, 4, 3, 4, 7, 5, 4, 4, 0, 1, 2, 0x77];
const STD_AC_CHR_VALS: [u8; 162] = [
    0x00, 0x01, 0x02, 0x03, 0x11, 0x04, 0x05, 0x21, 0x31, 0x06, 0x12, 0x41, 0x51, 0x07, 0x61,
    0x71, 0x13, 0x22, 0x32, 0x81, 0x08, 0x14, 0x42, 0x91, 0xa1, 0xb1, 0xc1, 0x09, 0x23, 0x33,
    0x52, 0xf0, 0x15, 0x62, 0x72, 0xd1, 0x0a, 0x16, 0x24, 0x34, 0xe1, 0x25, 0xf1, 0x17, 0x18,
    0x19, 0x1a, 0x26, 0x27, 0x28, 0x29, 0x2a, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3a, 0x43, 0x44,
    0x45, 0x46, 0x47, 0x48, 0x49, 0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x63,
    0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a,
    0x82, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89, 0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97,
    0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4,
    0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3, 0xc4, 0xc5, 0xc6, 0xc7, 0xc8, 0xc9, 0xca,
    0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda, 0xe2, 0xe3, 0xe4, 0xe5, 0xe6, 0xe7,
    0xe8, 0xe9, 0xea, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8, 0xf9, 0xfa,
];

fn build_huffman_table(bits: &[u8; 16], vals: &[u8]) -> [(u16, u8); 256] {
    let mut table = [(0u16, 0u8); 256];
    let mut code: u32 = 0;
    let mut idx = 0usize;
    for (len_idx, &count) in bits.iter().enumerate() {
        let len = (len_idx + 1) as u8;
        for _ in 0..count {
            if idx < vals.len() {
                table[vals[idx] as usize] = (code as u16, len);
                idx += 1;
            }
            code += 1;
        }
        code <<= 1;
    }
    table
}

fn scale_quant_table(base: &[u16; 64], quality: u16) -> [u8; 64] {
    let q = quality.clamp(1, 100);
    let scale = if q < 50 { 5000 / q } else { 200 - 2 * q };
    let mut out = [0u8; 64];
    for (i, &val) in base.iter().enumerate() {
        let scaled = ((u32::from(val) * u32::from(scale) + 50) / 100).clamp(1, 255);
        out[i] = scaled as u8;
    }
    out
}

fn build_cos_table() -> [[f64; 8]; 8] {
    let mut table = [[0.0f64; 8]; 8];
    let pi = std::f64::consts::PI;
    for (u, row) in table.iter_mut().enumerate() {
        let cu = if u == 0 {
            std::f64::consts::FRAC_1_SQRT_2
        } else {
            1.0
        };
        for (x, cell) in row.iter_mut().enumerate() {
            *cell = 0.5 * cu * (((2 * x + 1) * u) as f64 * pi / 16.0).cos();
        }
    }
    table
}

fn fdct_quant_zigzag(block: &[f64; 64], quant_natural: &[u8; 64], cos: &[[f64; 8]; 8]) -> [i16; 64] {
    let mut temp = [0.0f64; 64];
    for y in 0..8 {
        let row = y * 8;
        for u in 0..8 {
            let mut sum = 0.0;
            for x in 0..8 {
                sum += block[row + x] * cos[u][x];
            }
            temp[row + u] = sum;
        }
    }
    let mut dct = [0.0f64; 64];
    for u in 0..8 {
        for v in 0..8 {
            let mut sum = 0.0;
            for y in 0..8 {
                sum += temp[y * 8 + u] * cos[v][y];
            }
            dct[v * 8 + u] = sum;
        }
    }
    let mut out = [0i16; 64];
    for (zz, &nat) in JPEG_ZIGZAG.iter().enumerate() {
        let q = f64::from(quant_natural[nat].max(1));
        out[zz] = (dct[nat] / q).round().clamp(-2047.0, 2047.0) as i16;
    }
    out
}

fn jpeg_category_and_bits(val: i16) -> (u8, u16) {
    if val == 0 {
        return (0, 0);
    }
    let abs = val.unsigned_abs();
    let cat = 16u8 - (abs.leading_zeros() as u8);
    let bits = if val > 0 {
        abs
    } else {
        abs ^ ((1u16 << cat) - 1)
    };
    (cat, bits)
}

struct JpegBitWriter {
    buf: Vec<u8>,
    bit_buf: u64,
    bit_count: u8,
}

impl JpegBitWriter {
    fn new(buf: Vec<u8>) -> Self {
        Self {
            buf,
            bit_buf: 0,
            bit_count: 0,
        }
    }

    fn write_bits(&mut self, bits: u16, len: u8) {
        if len == 0 {
            return;
        }
        self.bit_buf = (self.bit_buf << len) | u64::from(bits);
        self.bit_count += len;
        while self.bit_count >= 8 {
            self.bit_count -= 8;
            let byte = (self.bit_buf >> self.bit_count) as u8;
            self.buf.push(byte);
            if byte == 0xFF {
                self.buf.push(0x00);
            }
        }
    }

    fn flush(mut self) -> Vec<u8> {
        if self.bit_count > 0 {
            let pad = 8 - self.bit_count;
            let mask = (1u16 << pad) - 1;
            self.write_bits(mask, pad);
        }
        self.buf
    }
}

fn encode_block(
    writer: &mut JpegBitWriter,
    coeffs: &[i16; 64],
    prev_dc: &mut i16,
    dc_table: &[(u16, u8); 256],
    ac_table: &[(u16, u8); 256],
) {
    let diff = coeffs[0] - *prev_dc;
    *prev_dc = coeffs[0];
    let (dc_cat, dc_bits) = jpeg_category_and_bits(diff);
    let (dc_code, dc_len) = dc_table[dc_cat as usize];
    writer.write_bits(dc_code, dc_len);
    writer.write_bits(dc_bits, dc_cat);

    let mut zero_run = 0u8;
    for &c in &coeffs[1..] {
        if c == 0 {
            zero_run += 1;
            continue;
        }
        while zero_run >= 16 {
            let (zrl_code, zrl_len) = ac_table[0xF0];
            writer.write_bits(zrl_code, zrl_len);
            zero_run -= 16;
        }
        let (cat, bits) = jpeg_category_and_bits(c);
        let sym = (zero_run << 4) | cat;
        let (code, len) = ac_table[sym as usize];
        writer.write_bits(code, len);
        writer.write_bits(bits, cat);
        zero_run = 0;
    }
    if zero_run > 0 {
        let (eob_code, eob_len) = ac_table[0x00];
        writer.write_bits(eob_code, eob_len);
    }
}

fn write_dqt(out: &mut Vec<u8>, id: u8, quant_natural: &[u8; 64]) {
    out.extend_from_slice(&[0xFF, 0xDB, 0x00, 67, id]);
    for &nat in &JPEG_ZIGZAG {
        out.push(quant_natural[nat]);
    }
}

fn write_dht(out: &mut Vec<u8>, tc_th: u8, bits: &[u8; 16], vals: &[u8]) {
    let len = 2 + 1 + 16 + vals.len() as u16;
    out.extend_from_slice(&[0xFF, 0xC4]);
    out.extend_from_slice(&len.to_be_bytes());
    out.push(tc_th);
    out.extend_from_slice(bits);
    out.extend_from_slice(vals);
}

pub fn encode_baseline_jpeg_rgb24(
    rgb: &[u8],
    width: u32,
    height: u32,
) -> Result<Zeroizing<Vec<u8>>, ActionError> {
    if width == 0 || height == 0 || width > u32::from(u16::MAX) || height > u32::from(u16::MAX) {
        return Err(ActionError::Platform {
            message: format!("invalid jpeg dimensions {width}x{height}"),
        });
    }
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(3))
        .ok_or_else(|| ActionError::Platform {
            message: "jpeg buffer size overflow".to_string(),
        })?;
    if rgb.len() < expected {
        return Err(ActionError::Platform {
            message: format!(
                "rgb24 buffer truncated: got {} bytes, expected {expected}",
                rgb.len()
            ),
        });
    }

    let q_lum = scale_quant_table(&STD_LUMINANCE_QUANT, 80);
    let q_chr = scale_quant_table(&STD_CHROMINANCE_QUANT, 80);
    let dc_lum = build_huffman_table(&STD_DC_LUM_BITS, &STD_DC_LUM_VALS);
    let dc_chr = build_huffman_table(&STD_DC_CHR_BITS, &STD_DC_CHR_VALS);
    let ac_lum = build_huffman_table(&STD_AC_LUM_BITS, &STD_AC_LUM_VALS);
    let ac_chr = build_huffman_table(&STD_AC_CHR_BITS, &STD_AC_CHR_VALS);
    let cos = build_cos_table();

    let mut out = Vec::with_capacity((expected / 6).max(512));
    out.extend_from_slice(&[0xFF, 0xD8]);
    out.extend_from_slice(&[
        0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F', 0x00, 0x01, 0x01, 0x00, 0x00, 0x01, 0x00,
        0x01, 0x00, 0x00,
    ]);
    write_dqt(&mut out, 0, &q_lum);
    write_dqt(&mut out, 1, &q_chr);

    out.extend_from_slice(&[0xFF, 0xC0, 0x00, 17, 8]);
    out.extend_from_slice(&(height as u16).to_be_bytes());
    out.extend_from_slice(&(width as u16).to_be_bytes());
    out.extend_from_slice(&[3, 1, 0x11, 0, 2, 0x11, 1, 3, 0x11, 1]);

    write_dht(&mut out, 0x00, &STD_DC_LUM_BITS, &STD_DC_LUM_VALS);
    write_dht(&mut out, 0x10, &STD_AC_LUM_BITS, &STD_AC_LUM_VALS);
    write_dht(&mut out, 0x01, &STD_DC_CHR_BITS, &STD_DC_CHR_VALS);
    write_dht(&mut out, 0x11, &STD_AC_CHR_BITS, &STD_AC_CHR_VALS);

    out.extend_from_slice(&[
        0xFF, 0xDA, 0x00, 12, 3, 1, 0x00, 2, 0x11, 3, 0x11, 0x00, 0x3F, 0x00,
    ]);

    let mut writer = JpegBitWriter::new(out);
    let mut prev_y = 0i16;
    let mut prev_cb = 0i16;
    let mut prev_cr = 0i16;
    let mut y_block = [0.0f64; 64];
    let mut cb_block = [0.0f64; 64];
    let mut cr_block = [0.0f64; 64];
    let stride = width as usize * 3;
    let max_x = width as usize - 1;
    let max_y = height as usize - 1;

    let mut by = 0usize;
    while by < height as usize {
        let mut bx = 0usize;
        while bx < width as usize {
            for dy in 0..8 {
                let sy = (by + dy).min(max_y);
                let row = sy * stride;
                for dx in 0..8 {
                    let sx = (bx + dx).min(max_x);
                    let px = row + sx * 3;
                    let r = f64::from(rgb[px]);
                    let g = f64::from(rgb[px + 1]);
                    let b = f64::from(rgb[px + 2]);
                    let idx = dy * 8 + dx;
                    y_block[idx] = 0.299 * r + 0.587 * g + 0.114 * b - 128.0;
                    cb_block[idx] = -0.168_736 * r - 0.331_264 * g + 0.5 * b;
                    cr_block[idx] = 0.5 * r - 0.418_688 * g - 0.081_312 * b;
                }
            }
            let cy = fdct_quant_zigzag(&y_block, &q_lum, &cos);
            let ccb = fdct_quant_zigzag(&cb_block, &q_chr, &cos);
            let ccr = fdct_quant_zigzag(&cr_block, &q_chr, &cos);
            encode_block(&mut writer, &cy, &mut prev_y, &dc_lum, &ac_lum);
            encode_block(&mut writer, &ccb, &mut prev_cb, &dc_chr, &ac_chr);
            encode_block(&mut writer, &ccr, &mut prev_cr, &dc_chr, &ac_chr);
            bx += 8;
        }
        by += 8;
    }

    let mut encoded = writer.flush();
    encoded.extend_from_slice(&[0xFF, 0xD9]);
    Ok(Zeroizing::new(encoded))
}

fn next_ppm_token(bytes: &[u8], pos: &mut usize) -> Option<String> {
    loop {
        while *pos < bytes.len() && bytes[*pos].is_ascii_whitespace() {
            *pos += 1;
        }
        if *pos < bytes.len() && bytes[*pos] == b'#' {
            while *pos < bytes.len() && bytes[*pos] != b'\n' {
                *pos += 1;
            }
            continue;
        }
        break;
    }
    if *pos >= bytes.len() {
        return None;
    }
    let start = *pos;
    while *pos < bytes.len() && !bytes[*pos].is_ascii_whitespace() && bytes[*pos] != b'#' {
        *pos += 1;
    }
    std::str::from_utf8(&bytes[start..*pos])
        .ok()
        .map(str::to_string)
}

pub fn parse_ppm_p6_rgb24(bytes: &[u8]) -> Result<(u32, u32, Zeroizing<Vec<u8>>), ActionError> {
    let mut pos = 0usize;
    let magic = next_ppm_token(bytes, &mut pos).ok_or_else(|| ActionError::Platform {
        message: "ppm header missing magic".to_string(),
    })?;
    if magic != "P6" {
        return Err(ActionError::Platform {
            message: format!("unsupported ppm magic {magic}"),
        });
    }
    let width_tok = next_ppm_token(bytes, &mut pos).ok_or_else(|| ActionError::Platform {
        message: "ppm header missing width".to_string(),
    })?;
    let height_tok = next_ppm_token(bytes, &mut pos).ok_or_else(|| ActionError::Platform {
        message: "ppm header missing height".to_string(),
    })?;
    let maxval_tok = next_ppm_token(bytes, &mut pos).ok_or_else(|| ActionError::Platform {
        message: "ppm header missing maxval".to_string(),
    })?;
    let width = width_tok
        .parse::<u32>()
        .ok()
        .filter(|&w| w > 0)
        .ok_or_else(|| ActionError::Platform {
            message: format!("invalid ppm width {width_tok}"),
        })?;
    let height = height_tok
        .parse::<u32>()
        .ok()
        .filter(|&h| h > 0)
        .ok_or_else(|| ActionError::Platform {
            message: format!("invalid ppm height {height_tok}"),
        })?;
    let maxval = maxval_tok.parse::<u32>().ok().unwrap_or(0);
    if maxval != 255 {
        return Err(ActionError::Platform {
            message: format!("unsupported ppm maxval {maxval}"),
        });
    }
    if pos >= bytes.len() || !bytes[pos].is_ascii_whitespace() {
        return Err(ActionError::Platform {
            message: "ppm header missing whitespace before pixel data".to_string(),
        });
    }
    pos += 1;
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(3))
        .ok_or_else(|| ActionError::Platform {
            message: "ppm pixel buffer overflow".to_string(),
        })?;
    let remaining = bytes.len().saturating_sub(pos);
    if remaining < expected {
        return Err(ActionError::Platform {
            message: format!("ppm pixel data truncated: got {remaining}, expected {expected}"),
        });
    }
    let pixels = Zeroizing::new(bytes[pos..pos + expected].to_vec());
    Ok((width, height, pixels))
}

#[derive(Deserialize)]
struct HyprMonitorJson {
    id: u32,
    name: String,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    scale: f64,
    #[serde(rename = "refreshRate", default)]
    refresh_rate: Option<f64>,
    #[serde(default)]
    focused: bool,
    #[serde(default)]
    transform: u8,
}

pub fn parse_hyprland_monitors_json(raw: &str) -> Result<Vec<DisplayDescriptor>, ActionError> {
    let parsed: Vec<HyprMonitorJson> =
        serde_json::from_str(raw).map_err(|err| ActionError::Platform {
            message: format!("invalid hyprland monitors json: {err}"),
        })?;
    let mut out = Vec::with_capacity(parsed.len());
    for m in parsed {
        let scale = if m.scale.is_finite() && m.scale > 0.0 {
            m.scale
        } else {
            1.0
        };
        let (pixel_width, pixel_height) = if m.transform % 2 == 1 {
            (m.height, m.width)
        } else {
            (m.width, m.height)
        };
        if pixel_width == 0 || pixel_height == 0 {
            continue;
        }
        let logical_w = f64::from(pixel_width) / scale;
        let logical_h = f64::from(pixel_height) / scale;
        let refresh_hz = m
            .refresh_rate
            .filter(|r| r.is_finite() && *r > 0.0)
            .map(|r| r.round().clamp(1.0, f64::from(u16::MAX)) as u16);
        out.push(DisplayDescriptor {
            display_id: DisplayId(m.id),
            name: m.name,
            is_primary: m.focused,
            bounds: GlobalCgRect {
                x: f64::from(m.x),
                y: f64::from(m.y),
                width: logical_w,
                height: logical_h,
            },
            pixel_width,
            pixel_height,
            scale_factor: scale,
            refresh_hz,
        });
    }
    Ok(out)
}

#[derive(Deserialize)]
struct HyprClientJson {
    address: String,
    at: [i32; 2],
    size: [i32; 2],
    class: String,
    title: String,
    #[serde(default = "default_true")]
    mapped: bool,
    #[serde(default)]
    hidden: bool,
    #[serde(default)]
    floating: bool,
}

fn default_true() -> bool {
    true
}

fn parse_window_address_u64(addr: &str) -> u64 {
    let trimmed = addr.trim();
    let hex = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .unwrap_or(trimmed);
    if let Ok(id) = u64::from_str_radix(hex, 16) {
        return id;
    }
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in trimmed.bytes() {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

pub fn parse_hyprland_clients_json(
    raw: &str,
    active_address: Option<&str>,
) -> Result<Vec<VisibleWindowInfo>, ActionError> {
    let parsed: Vec<HyprClientJson> =
        serde_json::from_str(raw).map_err(|err| ActionError::Platform {
            message: format!("invalid hyprland clients json: {err}"),
        })?;
    let mut out = Vec::with_capacity(parsed.len());
    for c in parsed {
        let is_frontmost =
            active_address.is_some_and(|active| active.trim().eq_ignore_ascii_case(c.address.trim()));
        let bundle_id = (!c.class.trim().is_empty()).then(|| c.class.clone());
        let alpha = if c.mapped && !c.hidden { 1.0 } else { 0.0 };
        let layer = if c.floating { 1 } else { 0 };
        let width = f64::from(c.size[0].max(0));
        let height = f64::from(c.size[1].max(0));
        let private_browsing = is_private_window_title(&c.title);
        out.push(VisibleWindowInfo {
            window_id: parse_window_address_u64(&c.address),
            owner_name: c.class,
            bundle_id,
            title: c.title,
            layer,
            alpha,
            bounds: GlobalCgRect {
                x: f64::from(c.at[0]),
                y: f64::from(c.at[1]),
                width,
                height,
            },
            is_frontmost,
            private_browsing,
        });
    }
    Ok(out)
}

pub fn parse_hyprland_cursorpos(raw: &str) -> Option<GlobalCgPoint> {
    let (x_str, y_str) = raw.trim().split_once(',')?;
    let x = x_str.trim().parse::<f64>().ok()?;
    let y = y_str.trim().parse::<f64>().ok()?;
    if !x.is_finite() || !y.is_finite() {
        return None;
    }
    Some(GlobalCgPoint { x, y })
}

pub fn named_key_to_xkb_or_linux_name(key: NamedKey) -> &'static str {
    match key {
        NamedKey::Enter => "Return",
        NamedKey::Tab => "Tab",
        NamedKey::Escape => "Escape",
        NamedKey::Backspace => "BackSpace",
        NamedKey::Delete => "Delete",
        NamedKey::Space => "space",
        NamedKey::Up => "Up",
        NamedKey::Down => "Down",
        NamedKey::Left => "Left",
        NamedKey::Right => "Right",
        NamedKey::Home => "Home",
        NamedKey::End => "End",
        NamedKey::PageUp => "Prior",
        NamedKey::PageDown => "Next",
        NamedKey::F1 => "F1",
        NamedKey::F2 => "F2",
        NamedKey::F3 => "F3",
        NamedKey::F4 => "F4",
        NamedKey::F5 => "F5",
        NamedKey::F6 => "F6",
        NamedKey::F7 => "F7",
        NamedKey::F8 => "F8",
        NamedKey::F9 => "F9",
        NamedKey::F10 => "F10",
        NamedKey::F11 => "F11",
        NamedKey::F12 => "F12",
        NamedKey::Command => "Super_L",
        NamedKey::Control => "Control_L",
        NamedKey::Alt => "Alt_L",
        NamedKey::Shift => "Shift_L",
        NamedKey::KeyA => "a",
        NamedKey::KeyB => "b",
        NamedKey::KeyC => "c",
        NamedKey::KeyD => "d",
        NamedKey::KeyE => "e",
        NamedKey::KeyF => "f",
        NamedKey::KeyG => "g",
        NamedKey::KeyH => "h",
        NamedKey::KeyI => "i",
        NamedKey::KeyJ => "j",
        NamedKey::KeyK => "k",
        NamedKey::KeyL => "l",
        NamedKey::KeyM => "m",
        NamedKey::KeyN => "n",
        NamedKey::KeyO => "o",
        NamedKey::KeyP => "p",
        NamedKey::KeyQ => "q",
        NamedKey::KeyR => "r",
        NamedKey::KeyS => "s",
        NamedKey::KeyT => "t",
        NamedKey::KeyU => "u",
        NamedKey::KeyV => "v",
        NamedKey::KeyW => "w",
        NamedKey::KeyX => "x",
        NamedKey::KeyY => "y",
        NamedKey::KeyZ => "z",
        NamedKey::Digit0 => "0",
        NamedKey::Digit1 => "1",
        NamedKey::Digit2 => "2",
        NamedKey::Digit3 => "3",
        NamedKey::Digit4 => "4",
        NamedKey::Digit5 => "5",
        NamedKey::Digit6 => "6",
        NamedKey::Digit7 => "7",
        NamedKey::Digit8 => "8",
        NamedKey::Digit9 => "9",
    }
}

pub fn named_key_to_linux_evdev_code(key: NamedKey) -> u16 {
    match key {
        NamedKey::Escape => 1,
        NamedKey::Digit1 => 2,
        NamedKey::Digit2 => 3,
        NamedKey::Digit3 => 4,
        NamedKey::Digit4 => 5,
        NamedKey::Digit5 => 6,
        NamedKey::Digit6 => 7,
        NamedKey::Digit7 => 8,
        NamedKey::Digit8 => 9,
        NamedKey::Digit9 => 10,
        NamedKey::Digit0 => 11,
        NamedKey::Backspace => 14,
        NamedKey::Tab => 15,
        NamedKey::KeyQ => 16,
        NamedKey::KeyW => 17,
        NamedKey::KeyE => 18,
        NamedKey::KeyR => 19,
        NamedKey::KeyT => 20,
        NamedKey::KeyY => 21,
        NamedKey::KeyU => 22,
        NamedKey::KeyI => 23,
        NamedKey::KeyO => 24,
        NamedKey::KeyP => 25,
        NamedKey::Enter => 28,
        NamedKey::Control => 29,
        NamedKey::KeyA => 30,
        NamedKey::KeyS => 31,
        NamedKey::KeyD => 32,
        NamedKey::KeyF => 33,
        NamedKey::KeyG => 34,
        NamedKey::KeyH => 35,
        NamedKey::KeyJ => 36,
        NamedKey::KeyK => 37,
        NamedKey::KeyL => 38,
        NamedKey::Shift => 42,
        NamedKey::KeyZ => 44,
        NamedKey::KeyX => 45,
        NamedKey::KeyC => 46,
        NamedKey::KeyV => 47,
        NamedKey::KeyB => 48,
        NamedKey::KeyN => 49,
        NamedKey::KeyM => 50,
        NamedKey::Alt => 56,
        NamedKey::Space => 57,
        NamedKey::F1 => 59,
        NamedKey::F2 => 60,
        NamedKey::F3 => 61,
        NamedKey::F4 => 62,
        NamedKey::F5 => 63,
        NamedKey::F6 => 64,
        NamedKey::F7 => 65,
        NamedKey::F8 => 66,
        NamedKey::F9 => 67,
        NamedKey::F10 => 68,
        NamedKey::F11 => 87,
        NamedKey::F12 => 88,
        NamedKey::Home => 102,
        NamedKey::Up => 103,
        NamedKey::PageUp => 104,
        NamedKey::Left => 105,
        NamedKey::Right => 106,
        NamedKey::End => 107,
        NamedKey::Down => 108,
        NamedKey::PageDown => 109,
        NamedKey::Delete => 111,
        NamedKey::Command => 125,
    }
}

pub fn classify_win32_focus_editability(
    class_name: &str,
    style: u32,
    has_caret: bool,
    dlg_code: u32,
) -> (String, FocusEditability, bool) {
    const ES_PASSWORD: u32 = 0x0020;
    const ES_READONLY: u32 = 0x0800;
    const DLGC_HASSETSEL: u32 = 0x0008;
    const DLGC_WANTCHARS: u32 = 0x0080;

    let lower = class_name.trim().to_ascii_lowercase();
    let is_edit_like = lower == "edit" || lower.starts_with("richedit");
    if is_edit_like && (style & ES_PASSWORD) != 0 {
        return ("secure_text_field".to_string(), FocusEditability::NonEditable, true);
    }
    if is_edit_like && (style & ES_READONLY) != 0 {
        return ("text_field".to_string(), FocusEditability::NonEditable, false);
    }
    if is_edit_like || lower == "scintilla" || lower == "combobox" {
        return ("text_field".to_string(), FocusEditability::Editable, false);
    }
    if matches!(
        lower.as_str(),
        "consolewindowclass"
            | "cascadia_hosting_window_class"
            | "mintty"
            | "wezterm"
            | "alacritty"
            | "org.wezfurlong.wezterm"
    ) {
        return ("terminal".to_string(), FocusEditability::Editable, false);
    }
    if matches!(
        lower.as_str(),
        "shell_traywnd"
            | "progman"
            | "workerw"
            | "button"
            | "static"
            | "syslistview32"
            | "systreeview32"
            | "toolbarwindow32"
    ) {
        return ("window".to_string(), FocusEditability::NonEditable, false);
    }
    let want_chars_mask = DLGC_WANTCHARS | DLGC_HASSETSEL;
    if has_caret || (dlg_code & want_chars_mask) == want_chars_mask {
        return ("text_field".to_string(), FocusEditability::Editable, false);
    }
    ("window".to_string(), FocusEditability::Unknown, false)
}

pub fn classify_linux_focus_editability(
    app_class: &str,
    window_title: &str,
) -> (String, FocusEditability, bool) {
    let cls = app_class.trim().to_ascii_lowercase();
    if matches!(
        cls.as_str(),
        "hyprlock"
            | "swaylock"
            | "gtklock"
            | "pinentry"
            | "polkit-gnome-authentication-agent-1"
            | "gcr-prompter"
            | "lxqt-policykit-agent"
    ) || cls.starts_with("pinentry-")
    {
        return ("auth_prompt".to_string(), FocusEditability::NonEditable, true);
    }
    if cls.is_empty() {
        let title = window_title.trim().to_ascii_lowercase();
        if title == "pinentry"
            || title.contains("authentication required")
            || title.contains("unlock login keyring")
        {
            return ("auth_prompt".to_string(), FocusEditability::NonEditable, true);
        }
    }
    if matches!(
        cls.as_str(),
        "alacritty"
            | "kitty"
            | "foot"
            | "wezterm"
            | "org.wezfurlong.wezterm"
            | "ghostty"
            | "com.mitchellh.ghostty"
            | "konsole"
            | "gnome-terminal"
            | "org.gnome.terminal"
            | "xterm"
            | "urxvt"
            | "st"
            | "rio"
            | "tilix"
            | "terminator"
    ) {
        return ("terminal".to_string(), FocusEditability::Editable, false);
    }
    if matches!(
        cls.as_str(),
        "waybar" | "wofi" | "rofi" | "eww" | "dunst" | "mako" | "swaync"
    ) {
        return ("window".to_string(), FocusEditability::NonEditable, false);
    }
    ("window".to_string(), FocusEditability::Unknown, false)
}

pub fn run_command_output_bounded(
    bin: &str,
    args: &[&str],
    timeout: Duration,
    capture_stdout: bool,
) -> Result<Vec<u8>, ActionError> {
    let mut cmd = Command::new(bin);
    cmd.args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(if capture_stdout {
            Stdio::piped()
        } else {
            Stdio::null()
        });
    let mut child = cmd.spawn().map_err(|err| match err.kind() {
        ErrorKind::NotFound | ErrorKind::PermissionDenied => ActionError::PermissionDenied {
            permission: format!("{bin}: {err}"),
        },
        _ => ActionError::Platform {
            message: format!("{bin}: {err}"),
        },
    })?;
    let reader = if capture_stdout {
        child.stdout.take().map(|mut stdout| {
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                let _ = stdout.read_to_end(&mut buf);
                buf
            })
        })
    } else {
        None
    };
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(ActionError::Platform {
                        message: format!("{bin} timed out after {}ms", timeout.as_millis()),
                    });
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(ActionError::Platform {
                    message: format!("{bin}: {err}"),
                });
            }
        }
    };
    let stdout = match reader {
        Some(handle) => handle.join().unwrap_or_default(),
        None => Vec::new(),
    };
    if !status.success() {
        return Err(ActionError::Platform {
            message: format!("{bin} exited with {status}"),
        });
    }
    Ok(stdout)
}

pub fn ordered_modifier_keys_down(modifiers: KeyModifiers) -> Vec<NamedKey> {
    let mut keys = Vec::with_capacity(4);
    if modifiers.command {
        keys.push(NamedKey::Command);
    }
    if modifiers.control {
        keys.push(NamedKey::Control);
    }
    if modifiers.alt {
        keys.push(NamedKey::Alt);
    }
    if modifiers.shift {
        keys.push(NamedKey::Shift);
    }
    keys
}

pub fn ordered_modifier_keys_up(modifiers: KeyModifiers) -> Vec<NamedKey> {
    let mut keys = ordered_modifier_keys_down(modifiers);
    keys.reverse();
    keys
}

fn parse_signed_offset(bytes: &[u8], pos: &mut usize) -> Option<i32> {
    if *pos >= bytes.len() {
        return None;
    }
    let sign = match bytes[*pos] {
        b'+' => {
            *pos += 1;
            if *pos < bytes.len() && bytes[*pos] == b'-' {
                *pos += 1;
                -1i64
            } else {
                1i64
            }
        }
        b'-' => {
            *pos += 1;
            -1i64
        }
        _ => return None,
    };
    let start = *pos;
    while *pos < bytes.len() && bytes[*pos].is_ascii_digit() {
        *pos += 1;
    }
    if *pos == start {
        return None;
    }
    let mag = std::str::from_utf8(&bytes[start..*pos])
        .ok()?
        .parse::<i64>()
        .ok()?;
    i32::try_from(sign * mag).ok()
}

pub fn parse_xrandr_geometry(geom: &str) -> Option<(i32, i32, u32, u32)> {
    let bytes = geom.trim().as_bytes();
    let x_pos = bytes.iter().position(|&b| b == b'x')?;
    let w = std::str::from_utf8(&bytes[..x_pos])
        .ok()?
        .parse::<u32>()
        .ok()?;
    let mut pos = x_pos + 1;
    let h_start = pos;
    while pos < bytes.len() && bytes[pos].is_ascii_digit() {
        pos += 1;
    }
    if pos == h_start {
        return None;
    }
    let h = std::str::from_utf8(&bytes[h_start..pos])
        .ok()?
        .parse::<u32>()
        .ok()?;
    if w == 0 || h == 0 {
        return None;
    }
    let ox = parse_signed_offset(bytes, &mut pos)?;
    let oy = parse_signed_offset(bytes, &mut pos)?;
    if pos != bytes.len() {
        return None;
    }
    Some((ox, oy, w, h))
}
