use autarky_core::fleet::SerialPortPath;
use serde::{Deserialize, Serialize};
use std::path::Path;
use thiserror::Error;

#[cfg(feature = "secrets")]
use crate::secrets::{with_decrypted_mcu_lease, EncryptedEphemeralLease, LeaseTarget, SecretsError};

pub const MAX_MCU_FRAME_BYTES: usize = 4096;

#[derive(Debug, Error)]
pub enum McuError {
    #[error("serialization error: {0}")]
    Serialization(#[from] serde_json::Error),
    #[error("MCU frame size {size} exceeds maximum {max} bytes")]
    FrameTooLarge { size: usize, max: usize },
    #[cfg(feature = "secrets")]
    #[error("lease error: {0}")]
    Lease(#[from] SecretsError),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McuTransport {
    UsbSerial,
    BleBeacon,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McuDeviceDescriptor {
    pub port: SerialPortPath,
    pub transport: McuTransport,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum McuCommand {
    Ping,
    SetPin { pin: u8, high: bool },
    ProvisionLease { target_id: String, expires_at_ms: u64 },
    RequestTelemetry,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum McuTelemetry {
    Pong,
    PinState { pin: u8, high: bool },
    Reading { sensor: String, value: f64 },
    LeaseApplied { target_id: String },
    Fault { reason: String },
}

#[derive(Debug, Default)]
pub struct McuBridge;

impl McuBridge {
    pub fn scan_usb_serial_ports() -> Vec<McuDeviceDescriptor> {
        Self::scan_usb_serial_dir(Path::new("/dev"))
    }

    pub fn scan_usb_serial_dir(dev_dir: &Path) -> Vec<McuDeviceDescriptor> {
        let Ok(entries) = std::fs::read_dir(dev_dir) else {
            return Vec::new();
        };

        let mut devices = Vec::new();
        for entry in entries.flatten() {
            let file_name = entry.file_name();
            let Some(name) = file_name.to_str() else {
                continue;
            };
            let is_usb_serial = name.starts_with("cu.usb")
                || name.starts_with("ttyUSB")
                || name.starts_with("ttyACM");
            if !is_usb_serial {
                continue;
            }
            let full_path = format!("/dev/{name}");
            let Ok(port) = SerialPortPath::parse(&full_path) else {
                continue;
            };
            devices.push(McuDeviceDescriptor {
                port,
                transport: McuTransport::UsbSerial,
                label: name.to_string(),
            });
        }
        devices.sort_by(|a, b| a.label.cmp(&b.label));
        devices
    }

    pub fn encode_command_line(command: &McuCommand) -> Result<String, McuError> {
        let mut line = serde_json::to_string(command)?;
        line.push('\n');
        if line.len() > MAX_MCU_FRAME_BYTES {
            return Err(McuError::FrameTooLarge {
                size: line.len(),
                max: MAX_MCU_FRAME_BYTES,
            });
        }
        Ok(line)
    }

    pub fn decode_telemetry_line(line: &str) -> Result<McuTelemetry, McuError> {
        let trimmed = line.trim();
        if trimmed.len() > MAX_MCU_FRAME_BYTES {
            return Err(McuError::FrameTooLarge {
                size: trimmed.len(),
                max: MAX_MCU_FRAME_BYTES,
            });
        }
        Ok(serde_json::from_str(trimmed)?)
    }

    #[cfg(feature = "secrets")]
    pub fn decrypt_and_zeroize_lease<R>(
        lease: &EncryptedEphemeralLease,
        recipient_secret: &x25519_dalek::StaticSecret,
        target: &LeaseTarget,
        now_ms: u64,
        provision: impl FnOnce(&str) -> R,
    ) -> Result<R, McuError> {
        Ok(with_decrypted_mcu_lease(
            lease,
            recipient_secret,
            target,
            now_ms,
            provision,
        )?)
    }
}
