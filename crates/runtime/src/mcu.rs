use autarky_core::fleet::SerialPortPath;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use thiserror::Error;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};

#[cfg(feature = "secrets")]
use crate::secrets::{with_decrypted_mcu_lease, EncryptedEphemeralLease, LeaseTarget, SecretsError};
#[cfg(feature = "secrets")]
use zeroize::Zeroizing;

pub const MAX_MCU_FRAME_BYTES: usize = 4096;

#[derive(Debug, Error)]
pub enum McuError {
    #[error("serialization error: {0}")]
    Serialization(#[from] serde_json::Error),
    #[error("MCU frame size {size} exceeds maximum {max} bytes")]
    FrameTooLarge { size: usize, max: usize },
    #[error("MCU I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("MCU operation timed out after {0:?}")]
    Timeout(Duration),
    #[error("serial port {0} is busy")]
    PortBusy(String),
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

    pub async fn send_command_io<S>(
        stream: &mut S,
        command: &McuCommand,
        io_timeout: Duration,
    ) -> Result<McuTelemetry, McuError>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let line = Self::encode_command_line(command)?;
        tokio::time::timeout(io_timeout, async {
            stream.write_all(line.as_bytes()).await?;
            stream.flush().await?;
            let mut reader = BufReader::new(stream);
            let reply = read_bounded_line(&mut reader, MAX_MCU_FRAME_BYTES).await?;
            Self::decode_telemetry_line(&reply)
        })
        .await
        .map_err(|_| McuError::Timeout(io_timeout))?
    }

    #[cfg(feature = "secrets")]
    pub async fn provision_lease_io<S>(
        stream: &mut S,
        lease: &EncryptedEphemeralLease,
        recipient_secret: &x25519_dalek::StaticSecret,
        target: &LeaseTarget,
        now_ms: u64,
        io_timeout: Duration,
    ) -> Result<McuTelemetry, McuError>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        #[derive(Serialize)]
        struct WireLeaseProvision<'a> {
            cmd: &'static str,
            target_id: &'a str,
            expires_at_ms: u64,
            secret: &'a str,
        }

        let target_id = target.target_id();
        let frame = Self::decrypt_and_zeroize_lease(
            lease,
            recipient_secret,
            target,
            now_ms,
            |plaintext| -> Result<Zeroizing<Vec<u8>>, McuError> {
                let payload = WireLeaseProvision {
                    cmd: "provision_lease",
                    target_id: &target_id,
                    expires_at_ms: lease.expires_at_ms,
                    secret: plaintext,
                };
                let mut buf = Zeroizing::new(Vec::with_capacity(MAX_MCU_FRAME_BYTES));
                serde_json::to_writer(&mut *buf, &payload)?;
                buf.push(b'\n');
                if buf.len() > MAX_MCU_FRAME_BYTES {
                    return Err(McuError::FrameTooLarge {
                        size: buf.len(),
                        max: MAX_MCU_FRAME_BYTES,
                    });
                }
                Ok(buf)
            },
        )??;

        let result = tokio::time::timeout(io_timeout, async {
            stream.write_all(frame.as_slice()).await?;
            stream.flush().await?;
            let mut reader = BufReader::new(stream);
            let reply = read_bounded_line(&mut reader, MAX_MCU_FRAME_BYTES).await?;
            Self::decode_telemetry_line(&reply)
        })
        .await
        .map_err(|_| McuError::Timeout(io_timeout))?;
        drop(frame);
        result
    }

    pub async fn send_command_to_port(
        port: &SerialPortPath,
        command: &McuCommand,
        io_timeout: Duration,
    ) -> Result<McuTelemetry, McuError> {
        #[cfg(unix)]
        {
            let started = Instant::now();
            let lock = serial_port_lock(port);
            let _guard = tokio::time::timeout(io_timeout, lock.lock())
                .await
                .map_err(|_| McuError::Timeout(io_timeout))?;
            let Some(remaining) = io_timeout
                .checked_sub(started.elapsed())
                .filter(|d| !d.is_zero())
            else {
                return Err(McuError::Timeout(io_timeout));
            };
            let file = open_serial_port_raw(Path::new(port.as_str()))?;
            let mut async_file = AsyncSerialFile::new(file)?;
            Self::send_command_io(&mut async_file, command, remaining)
                .await
                .map_err(|err| match err {
                    McuError::Timeout(_) => McuError::Timeout(io_timeout),
                    other => other,
                })
        }
        #[cfg(not(unix))]
        {
            let _ = (port, command, io_timeout);
            Err(McuError::Io(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "POSIX serial port transport requires unix",
            )))
        }
    }
}

#[cfg(unix)]
fn serial_port_lock(port: &SerialPortPath) -> Arc<tokio::sync::Mutex<()>> {
    static LOCKS: OnceLock<std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> =
        OnceLock::new();
    let table = LOCKS.get_or_init(|| std::sync::Mutex::new(HashMap::new()));
    let mut guard = table
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    Arc::clone(
        guard
            .entry(port.as_str().to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
    )
}

#[cfg(unix)]
fn open_serial_port_raw(path: &Path) -> Result<std::fs::File, McuError> {
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::io::AsRawFd;

    let file = match std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
    {
        Ok(file) => file,
        Err(err) if err.raw_os_error() == Some(libc::EBUSY) => {
            return Err(McuError::PortBusy(path.display().to_string()));
        }
        Err(err) => return Err(McuError::Io(err)),
    };

    let fd = file.as_raw_fd();
    if unsafe { libc::isatty(fd) } == 1 {
        if unsafe { libc::ioctl(fd, libc::TIOCEXCL as _, 0) } != 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EBUSY) {
                return Err(McuError::PortBusy(path.display().to_string()));
            }
            return Err(McuError::Io(err));
        }
        let mut termios: libc::termios = unsafe { std::mem::zeroed() };
        if unsafe { libc::tcgetattr(fd, &mut termios) } != 0 {
            return Err(McuError::Io(std::io::Error::last_os_error()));
        }
        unsafe { libc::cfmakeraw(&mut termios) };
        termios.c_lflag &= !(libc::ECHO | libc::ICANON | libc::ISIG);
        termios.c_oflag &= !libc::OPOST;
        termios.c_cflag &= !(libc::CSIZE | libc::PARENB);
        termios.c_cflag |= libc::CS8 | libc::CREAD | libc::CLOCAL;
        termios.c_cc[libc::VMIN] = 1;
        termios.c_cc[libc::VTIME] = 0;
        if unsafe { libc::cfsetispeed(&mut termios, libc::B115200) } != 0 {
            return Err(McuError::Io(std::io::Error::last_os_error()));
        }
        if unsafe { libc::cfsetospeed(&mut termios, libc::B115200) } != 0 {
            return Err(McuError::Io(std::io::Error::last_os_error()));
        }
        if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &termios) } != 0 {
            return Err(McuError::Io(std::io::Error::last_os_error()));
        }
    }

    Ok(file)
}

#[cfg(unix)]
struct AsyncSerialFile(tokio::io::unix::AsyncFd<std::fs::File>);

#[cfg(unix)]
impl AsyncSerialFile {
    fn new(file: std::fs::File) -> Result<Self, std::io::Error> {
        let fd = unsafe { tokio::io::unix::AsyncFd::register(file)? };
        Ok(Self(fd))
    }
}

#[cfg(unix)]
impl AsyncRead for AsyncSerialFile {
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        use std::io::Read;
        use std::task::Poll;

        loop {
            let mut guard = match self.0.poll_read_ready(cx) {
                Poll::Ready(Ok(guard)) => guard,
                Poll::Ready(Err(err)) => return Poll::Ready(Err(err)),
                Poll::Pending => return Poll::Pending,
            };
            let unfilled = buf.initialize_unfilled();
            match guard.try_io(|inner| inner.get_ref().read(unfilled)) {
                Ok(Ok(n)) => {
                    buf.advance(n);
                    return Poll::Ready(Ok(()));
                }
                Ok(Err(err)) => return Poll::Ready(Err(err)),
                Err(_would_block) => continue,
            }
        }
    }
}

#[cfg(unix)]
impl AsyncWrite for AsyncSerialFile {
    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        use std::io::Write;
        use std::task::Poll;

        loop {
            let mut guard = match self.0.poll_write_ready(cx) {
                Poll::Ready(Ok(guard)) => guard,
                Poll::Ready(Err(err)) => return Poll::Ready(Err(err)),
                Poll::Pending => return Poll::Pending,
            };
            match guard.try_io(|inner| inner.get_ref().write(buf)) {
                Ok(result) => return Poll::Ready(result),
                Err(_would_block) => continue,
            }
        }
    }

    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }

    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }
}

async fn read_bounded_line<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> Result<String, McuError> {
    let hard_limit = max_bytes.saturating_add(2);
    let mut buf = Vec::new();
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            if buf.is_empty() {
                return Err(McuError::Io(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "MCU stream closed before telemetry line",
                )));
            }
            break;
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            let chunk = &available[..=pos];
            let chunk_len = chunk.len();
            if buf.len().saturating_add(chunk_len) > hard_limit {
                let size = buf.len().saturating_add(chunk_len);
                reader.consume(chunk_len);
                return Err(McuError::FrameTooLarge {
                    size,
                    max: max_bytes,
                });
            }
            buf.extend_from_slice(chunk);
            reader.consume(chunk_len);
            break;
        }
        let chunk_len = available.len();
        if buf.len().saturating_add(chunk_len) > hard_limit {
            let size = buf.len().saturating_add(chunk_len);
            reader.consume(chunk_len);
            return Err(McuError::FrameTooLarge {
                size,
                max: max_bytes,
            });
        }
        buf.extend_from_slice(available);
        reader.consume(chunk_len);
    }

    let line = String::from_utf8(buf).map_err(|err| {
        McuError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, err))
    })?;
    let trimmed_len = line.trim().len();
    if trimmed_len > max_bytes {
        return Err(McuError::FrameTooLarge {
            size: trimmed_len,
            max: max_bytes,
        });
    }
    Ok(line)
}
