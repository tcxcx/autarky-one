#[cfg(feature = "decisions")]
use crate::decisions::{ClefSystemOneClient, DecisionRuntimeError};
use autarky_core::fleet::KillSwitchLatch;
#[cfg(feature = "decisions")]
use autarky_core::fleet::SpokeId;
#[cfg(feature = "decisions")]
use autarky_core::screen::{blocked_privacy_verdict, ScreenTriageView};
use autarky_core::secrecy::{
    BlockedAppSet, CaptureRedactionOutcome, RedactedFrame, SecretRedactor,
};
use std::future::Future;
use std::pin::Pin;
#[cfg(feature = "decisions")]
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(feature = "decisions")]
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use thiserror::Error;

pub type ScreenFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Debug, Error)]
pub enum ScreenCaptureError {
    #[error("screen capture halted by kill switch")]
    Halted,
    #[error("unsupported platform for screen capture: {0}")]
    UnsupportedPlatform(&'static str),
    #[error("screen capture command failed: {0}")]
    CommandFailed(String),
    #[error("screen capture timed out after {0:?}")]
    Timeout(Duration),
    #[error("screen capture I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("captured image is not a valid JPEG or missing dimensions")]
    InvalidJpeg,
    #[error("captured frame {width}x{height} exceeds maximum {max_width}x{max_height}")]
    OversizedFrame {
        width: u32,
        height: u32,
        max_width: u32,
        max_height: u32,
    },
    #[cfg(feature = "decisions")]
    #[error("triage backend error: {0}")]
    Triage(#[from] DecisionRuntimeError),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowCaptureMetadata {
    pub app_name: String,
    pub bundle_id: Option<String>,
    pub window_title: String,
    pub private_browsing: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapturedFrame {
    pub jpeg_bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

pub trait WindowInspector: Send + Sync {
    fn active_window(&self) -> ScreenFuture<'_, Result<WindowCaptureMetadata, ScreenCaptureError>>;
}

pub trait FrameCapturer: Send + Sync {
    fn capture_jpeg(&self) -> ScreenFuture<'_, Result<CapturedFrame, ScreenCaptureError>>;
}

#[cfg(feature = "decisions")]
pub trait ScreenTriageBackend: Send + Sync {
    fn triage_screen<'a>(
        &'a self,
        state_summary: &'a str,
        app_name: &'a str,
        frame: &'a RedactedFrame,
        captured_at_ms: u64,
        redactor: &'a SecretRedactor,
    ) -> ScreenFuture<'a, Result<ScreenTriageView, DecisionRuntimeError>>;
}

#[cfg(feature = "decisions")]
impl ScreenTriageBackend for ClefSystemOneClient {
    fn triage_screen<'a>(
        &'a self,
        state_summary: &'a str,
        app_name: &'a str,
        frame: &'a RedactedFrame,
        captured_at_ms: u64,
        redactor: &'a SecretRedactor,
    ) -> ScreenFuture<'a, Result<ScreenTriageView, DecisionRuntimeError>> {
        Box::pin(async move {
            self.triage_screen_for_app(state_summary, app_name, frame, captured_at_ms, redactor)
                .await
        })
    }
}

pub fn is_private_window_title(title: &str) -> bool {
    let lower = title.to_ascii_lowercase();
    lower.contains("private browsing")
        || lower.contains("private window")
        || lower.contains("inprivate")
        || lower.contains("incognito")
}

pub fn parse_jpeg_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return None;
    }
    let mut i = 2usize;
    while i + 1 < bytes.len() {
        if bytes[i] != 0xFF {
            return None;
        }
        while i < bytes.len() && bytes[i] == 0xFF {
            i += 1;
        }
        if i >= bytes.len() {
            return None;
        }
        let marker = bytes[i];
        i += 1;
        if marker == 0xD9 || marker == 0xDA {
            return None;
        }
        if marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            continue;
        }
        if i + 2 > bytes.len() {
            return None;
        }
        let seg_len = u16::from_be_bytes([bytes[i], bytes[i + 1]]) as usize;
        if seg_len < 2 || i + seg_len > bytes.len() {
            return None;
        }
        if matches!(marker, 0xC0..=0xC3) {
            if seg_len < 7 {
                return None;
            }
            let height = u16::from_be_bytes([bytes[i + 3], bytes[i + 4]]) as u32;
            let width = u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]) as u32;
            if width == 0 || height == 0 {
                return None;
            }
            return Some((width, height));
        }
        i += seg_len;
    }
    None
}

#[derive(Debug, Default)]
pub struct MacOsWindowInspector;

impl WindowInspector for MacOsWindowInspector {
    fn active_window(&self) -> ScreenFuture<'_, Result<WindowCaptureMetadata, ScreenCaptureError>> {
        Box::pin(async move {
            #[cfg(target_os = "macos")]
            {
                let script = r#"
tell application "System Events"
  set frontProc to first application process whose frontmost is true
  set appName to name of frontProc
  set bundleId to ""
  try
    set bundleId to bundle identifier of frontProc
  end try
  set winTitle to ""
  try
    set winTitle to name of front window of frontProc
  end try
  return appName & (ASCII character 31) & bundleId & (ASCII character 31) & winTitle
end tell
"#;
                let timeout_dur = Duration::from_secs(2);
                let mut cmd = tokio::process::Command::new("osascript");
                cmd.arg("-e").arg(script).kill_on_drop(true);
                let output = tokio::time::timeout(timeout_dur, cmd.output())
                    .await
                    .map_err(|_| ScreenCaptureError::Timeout(timeout_dur))??;
                if !output.status.success() {
                    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
                    return Err(ScreenCaptureError::CommandFailed(stderr));
                }
                let raw = String::from_utf8_lossy(&output.stdout);
                let trimmed = raw.trim_end_matches(['\r', '\n']);
                let mut parts = trimmed.split('\x1f');
                let app_name = parts.next().unwrap_or_default().trim().to_string();
                let bundle_id = parts
                    .next()
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && *s != "missing value")
                    .map(str::to_string);
                let window_title = parts.next().unwrap_or_default().trim().to_string();
                let private_browsing = is_private_window_title(&window_title);
                Ok(WindowCaptureMetadata {
                    app_name,
                    bundle_id,
                    window_title,
                    private_browsing,
                })
            }
            #[cfg(not(target_os = "macos"))]
            {
                Err(ScreenCaptureError::UnsupportedPlatform("macos required"))
            }
        })
    }
}

#[derive(Debug, Default)]
pub struct MacOsScreenCapturer;

#[cfg(any(
    all(target_os = "macos", not(feature = "desktop-control")),
    all(test, unix)
))]
struct TempCaptureGuard {
    dir: std::path::PathBuf,
    path: std::path::PathBuf,
}

#[cfg(any(
    all(target_os = "macos", not(feature = "desktop-control")),
    all(test, unix)
))]
impl TempCaptureGuard {
    fn create() -> Result<Self, std::io::Error> {
        use rand_core::{OsRng, RngCore};
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};

        let mut nonce = [0u8; 16];
        OsRng.fill_bytes(&mut nonce);
        let hex: String = nonce.iter().map(|b| format!("{b:02x}")).collect();
        let dir = std::env::temp_dir().join(format!(".autarky-capture-{hex}"));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&dir)?;
        let path = dir.join("capture.jpg");
        if let Err(err) = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
        {
            let _ = std::fs::remove_dir(&dir);
            return Err(err);
        }
        Ok(Self { dir, path })
    }
}

#[cfg(any(
    all(target_os = "macos", not(feature = "desktop-control")),
    all(test, unix)
))]
impl Drop for TempCaptureGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        let _ = std::fs::remove_dir(&self.dir);
    }
}

impl FrameCapturer for MacOsScreenCapturer {
    fn capture_jpeg(&self) -> ScreenFuture<'_, Result<CapturedFrame, ScreenCaptureError>> {
        Box::pin(async move {
            #[cfg(all(target_os = "macos", feature = "desktop-control"))]
            {
                use crate::desktop::macos::{capture_display_in_memory, MacOsDesktopObserver};
                use crate::desktop::DesktopObserver;
                use autarky_core::desktop::{compute_redaction_plan, CapturePixelRect, FrameTransform};

                let observer = MacOsDesktopObserver;
                let displays = observer
                    .list_displays()
                    .map_err(|e| ScreenCaptureError::CommandFailed(e.to_string()))?;
                let display = displays
                    .iter()
                    .find(|d| d.is_primary)
                    .or_else(|| displays.first())
                    .ok_or_else(|| {
                        ScreenCaptureError::CommandFailed("no active display found".to_string())
                    })?;
                let native_w = (display.bounds.width * display.scale_factor.max(1.0)).max(1.0);
                let native_h = (display.bounds.height * display.scale_factor.max(1.0)).max(1.0);
                let fit = (f64::from(RedactedFrame::MAX_WIDTH) / native_w)
                    .min(f64::from(RedactedFrame::MAX_HEIGHT) / native_h)
                    .min(1.0);
                let out_w = (native_w * fit)
                    .round()
                    .clamp(1.0, f64::from(RedactedFrame::MAX_WIDTH)) as u32;
                let out_h = (native_h * fit)
                    .round()
                    .clamp(1.0, f64::from(RedactedFrame::MAX_HEIGHT)) as u32;
                let tf = FrameTransform::for_letterboxed_overview(
                    display.bounds,
                    out_w,
                    out_h,
                    display.scale_factor.max(1.0),
                )
                .map_err(|e| ScreenCaptureError::CommandFailed(e.to_string()))?;
                let windows = observer
                    .visible_windows()
                    .map_err(|e| ScreenCaptureError::CommandFailed(e.to_string()))?;
                let focused = windows.iter().find(|w| w.is_frontmost);
                let plan = compute_redaction_plan(
                    &tf,
                    focused,
                    &windows,
                    &BlockedAppSet::security_defaults(),
                );
                if plan.whole_frame_blocked {
                    return Err(ScreenCaptureError::CommandFailed(format!(
                        "capture blocked: {}",
                        plan.blocking_rule.unwrap_or_else(|| "blocked".to_string())
                    )));
                }
                let black_boxes: Vec<CapturePixelRect> =
                    plan.regions.iter().map(|r| r.rect).collect();
                let mut captured = capture_display_in_memory(
                    display.display_id,
                    None,
                    out_w,
                    out_h,
                    0.80,
                    &black_boxes,
                )
                .await
                .map_err(|e| ScreenCaptureError::CommandFailed(e.to_string()))?;
                let bytes = std::mem::take(&mut *captured.jpeg_bytes);
                let (width, height) =
                    parse_jpeg_dimensions(&bytes).unwrap_or((captured.width, captured.height));
                Ok(CapturedFrame {
                    jpeg_bytes: bytes,
                    width,
                    height,
                })
            }
            #[cfg(all(target_os = "macos", not(feature = "desktop-control")))]
            {
                let guard = TempCaptureGuard::create()?;
                let timeout_dur = Duration::from_secs(5);

                let mut capture_cmd = tokio::process::Command::new("screencapture");
                capture_cmd
                    .args(["-x", "-t", "jpg"])
                    .arg(&guard.path)
                    .kill_on_drop(true);
                let cap_out = tokio::time::timeout(timeout_dur, capture_cmd.output())
                    .await
                    .map_err(|_| ScreenCaptureError::Timeout(timeout_dur))??;
                if !cap_out.status.success() {
                    let stderr = String::from_utf8_lossy(&cap_out.stderr).trim().to_string();
                    return Err(ScreenCaptureError::CommandFailed(stderr));
                }

                let max_width = RedactedFrame::MAX_WIDTH.to_string();
                let mut resize_cmd = tokio::process::Command::new("sips");
                resize_cmd
                    .args(["-Z", &max_width])
                    .arg(&guard.path)
                    .kill_on_drop(true);
                let resize_out = tokio::time::timeout(timeout_dur, resize_cmd.output())
                    .await
                    .map_err(|_| ScreenCaptureError::Timeout(timeout_dur))??;
                if !resize_out.status.success() {
                    let stderr = String::from_utf8_lossy(&resize_out.stderr)
                        .trim()
                        .to_string();
                    return Err(ScreenCaptureError::CommandFailed(stderr));
                }

                let mut bytes = tokio::fs::read(&guard.path).await?;
                let (mut width, mut height) =
                    parse_jpeg_dimensions(&bytes).ok_or(ScreenCaptureError::InvalidJpeg)?;

                if height > RedactedFrame::MAX_HEIGHT {
                    let max_height = RedactedFrame::MAX_HEIGHT.to_string();
                    let mut clamp_cmd = tokio::process::Command::new("sips");
                    clamp_cmd
                        .args(["--resampleHeight", &max_height])
                        .arg(&guard.path)
                        .kill_on_drop(true);
                    let clamp_out = tokio::time::timeout(timeout_dur, clamp_cmd.output())
                        .await
                        .map_err(|_| ScreenCaptureError::Timeout(timeout_dur))??;
                    if !clamp_out.status.success() {
                        let stderr = String::from_utf8_lossy(&clamp_out.stderr)
                            .trim()
                            .to_string();
                        return Err(ScreenCaptureError::CommandFailed(stderr));
                    }
                    bytes = tokio::fs::read(&guard.path).await?;
                    (width, height) =
                        parse_jpeg_dimensions(&bytes).ok_or(ScreenCaptureError::InvalidJpeg)?;
                }

                drop(guard);
                Ok(CapturedFrame {
                    jpeg_bytes: bytes,
                    width,
                    height,
                })
            }
            #[cfg(not(target_os = "macos"))]
            {
                Err(ScreenCaptureError::UnsupportedPlatform("macos required"))
            }
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LocalScreenCaptureOutcome {
    Allowed {
        app_name: String,
        bundle_id: Option<String>,
        window_title: String,
        frame: RedactedFrame,
    },
    Blocked {
        app_name: String,
        matched_rule: String,
        captured_at_ms: u64,
    },
}

pub async fn capture_redacted_local_frame(
    inspector: &dyn WindowInspector,
    capturer: &dyn FrameCapturer,
    blocked_apps: &BlockedAppSet,
    kill_switch: &KillSwitchLatch,
    redactor: &SecretRedactor,
) -> Result<LocalScreenCaptureOutcome, ScreenCaptureError> {
    if kill_switch.is_halted() {
        return Err(ScreenCaptureError::Halted);
    }

    let meta = inspector.active_window().await?;
    let now_ms = unix_time_ms();

    if let Some(matched_rule) = matched_block_rule(blocked_apps, &meta) {
        return Ok(LocalScreenCaptureOutcome::Blocked {
            app_name: meta.app_name,
            matched_rule,
            captured_at_ms: now_ms,
        });
    }

    if kill_switch.is_halted() {
        return Err(ScreenCaptureError::Halted);
    }

    let frame = capturer.capture_jpeg().await?;
    let audit = autarky_core::CaptureAuditInput {
        active_process: &meta.app_name,
        active_bundle_id: meta.bundle_id.as_deref(),
        active_window_title: &meta.window_title,
        private_browsing: false,
        visible_windows: &[],
        transform: None,
        redacted_regions: &[],
        budget: autarky_core::FrameBudget::TriageOverview,
    };
    match redactor.redact_window_capture(
        &audit,
        frame.width,
        frame.height,
        frame.jpeg_bytes,
        now_ms,
    ) {
        CaptureRedactionOutcome::Allowed(redacted) => Ok(LocalScreenCaptureOutcome::Allowed {
            app_name: meta.app_name,
            bundle_id: meta.bundle_id,
            window_title: meta.window_title,
            frame: redacted,
        }),
        CaptureRedactionOutcome::Blocked { matched_rule, .. } => {
            Ok(LocalScreenCaptureOutcome::Blocked {
                app_name: meta.app_name,
                matched_rule,
                captured_at_ms: now_ms,
            })
        }
        CaptureRedactionOutcome::RejectedOversized { width, height } => {
            Err(ScreenCaptureError::OversizedFrame {
                width,
                height,
                max_width: RedactedFrame::MAX_WIDTH,
                max_height: RedactedFrame::MAX_HEIGHT,
            })
        }
    }
}

#[cfg(feature = "decisions")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TriageTrigger {
    BackgroundTick,
    ExplicitUserRequest,
}

#[cfg(feature = "decisions")]
#[derive(Clone, Debug, PartialEq)]
pub enum TriageOutcome {
    Evaluated(ScreenTriageView),
    UnchangedSkipped { cached: ScreenTriageView },
}

#[cfg(feature = "decisions")]
type CachedTriageEntry = (Option<SpokeId>, [u8; 32], ScreenTriageView);

#[cfg(feature = "decisions")]
pub struct PrivacyGatedScreenPipeline {
    inspector: Arc<dyn WindowInspector>,
    capturer: Arc<dyn FrameCapturer>,
    triage_backend: Arc<dyn ScreenTriageBackend>,
    blocked_apps: BlockedAppSet,
    kill_switch: KillSwitchLatch,
    redactor: Arc<SecretRedactor>,
    blocked_count: Arc<AtomicU64>,
    last_triaged: std::sync::Mutex<Option<CachedTriageEntry>>,
}

#[cfg(feature = "decisions")]
impl PrivacyGatedScreenPipeline {
    pub fn new(
        inspector: Arc<dyn WindowInspector>,
        capturer: Arc<dyn FrameCapturer>,
        triage_backend: Arc<dyn ScreenTriageBackend>,
        blocked_apps: BlockedAppSet,
        kill_switch: KillSwitchLatch,
        redactor: Arc<SecretRedactor>,
    ) -> Self {
        Self {
            inspector,
            capturer,
            triage_backend,
            blocked_apps,
            kill_switch,
            redactor,
            blocked_count: Arc::new(AtomicU64::new(0)),
            last_triaged: std::sync::Mutex::new(None),
        }
    }

    pub fn blocked_count(&self) -> u64 {
        self.blocked_count.load(Ordering::Relaxed)
    }

    pub async fn capture_and_triage_once(
        &self,
        state_prefix: &str,
    ) -> Result<ScreenTriageView, ScreenCaptureError> {
        match self
            .capture_and_triage_with_trigger(state_prefix, TriageTrigger::ExplicitUserRequest, None)
            .await?
        {
            TriageOutcome::Evaluated(verdict)
            | TriageOutcome::UnchangedSkipped { cached: verdict } => Ok(verdict),
        }
    }

    pub async fn capture_and_triage_with_trigger(
        &self,
        state_prefix: &str,
        trigger: TriageTrigger,
        spoke_id: Option<&SpokeId>,
    ) -> Result<TriageOutcome, ScreenCaptureError> {
        let capture = capture_redacted_local_frame(
            self.inspector.as_ref(),
            self.capturer.as_ref(),
            &self.blocked_apps,
            &self.kill_switch,
            &self.redactor,
        )
        .await?;

        let (app_name, redacted, captured_at_ms) = match capture {
            LocalScreenCaptureOutcome::Blocked {
                app_name,
                captured_at_ms,
                ..
            } => {
                self.blocked_count.fetch_add(1, Ordering::Relaxed);
                if let Ok(mut guard) = self.last_triaged.lock() {
                    *guard = None;
                }
                let verdict = blocked_privacy_verdict(&app_name, captured_at_ms, &self.redactor)
                    .with_spoke_id(spoke_id.cloned());
                return Ok(TriageOutcome::Evaluated(verdict));
            }
            LocalScreenCaptureOutcome::Allowed {
                app_name, frame, ..
            } => {
                let ts = frame.captured_at_ms();
                (app_name, frame, ts)
            }
        };

        if self.kill_switch.is_halted() {
            return Err(ScreenCaptureError::Halted);
        }

        let frame_hash = redacted.sha256();
        if trigger == TriageTrigger::BackgroundTick {
            let cached = self
                .last_triaged
                .lock()
                .ok()
                .and_then(|guard| {
                    guard.as_ref().and_then(|(cached_spoke, cached_hash, view)| {
                        if *cached_hash == frame_hash && cached_spoke.as_ref() == spoke_id {
                            Some(view.clone())
                        } else {
                            None
                        }
                    })
                });
            if let Some(view) = cached {
                return Ok(TriageOutcome::UnchangedSkipped { cached: view });
            }
        }

        let scrubbed_prefix = self.redactor.scrub(state_prefix);
        let scrubbed_app = self.redactor.scrub(&app_name);
        let state_summary = if scrubbed_app.as_str().trim().is_empty() {
            scrubbed_prefix.as_str().to_string()
        } else {
            format!("{} | app={}", scrubbed_prefix.as_str(), scrubbed_app.as_str())
        };

        let verdict = self
            .triage_backend
            .triage_screen(
                &state_summary,
                &app_name,
                &redacted,
                captured_at_ms,
                &self.redactor,
            )
            .await?
            .with_spoke_id(spoke_id.cloned());

        if let Ok(mut guard) = self.last_triaged.lock() {
            *guard = Some((spoke_id.cloned(), frame_hash, verdict.clone()));
        }

        Ok(TriageOutcome::Evaluated(verdict))
    }
}

fn matched_block_rule(blocked_apps: &BlockedAppSet, meta: &WindowCaptureMetadata) -> Option<String> {
    if meta.private_browsing || is_private_window_title(&meta.window_title) {
        return Some("private_window".to_string());
    }
    blocked_apps.matched_rule_with_bundle(
        &meta.app_name,
        meta.bundle_id.as_deref(),
        &meta.window_title,
    )
}

pub fn is_window_blocked(blocked_apps: &BlockedAppSet, meta: &WindowCaptureMetadata) -> bool {
    matched_block_rule(blocked_apps, meta).is_some()
}

fn unix_time_ms() -> u64 {
    u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
    )
    .unwrap_or(u64::MAX)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn temp_capture_guard_creates_0700_dir_0600_file_and_cleans_up_on_drop() {
        let guard = TempCaptureGuard::create().expect("create capture guard");
        let dir = guard.dir.clone();
        let path = guard.path.clone();

        let dir_mode = std::fs::metadata(&dir).expect("dir meta").permissions().mode() & 0o777;
        let file_mode = std::fs::metadata(&path).expect("file meta").permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);
        assert_eq!(file_mode, 0o600);

        drop(guard);
        assert!(!path.exists());
        assert!(!dir.exists());
    }
}
