use crate::decisions::{DecisionSource, FleetIntent};
use crate::desktop::{DesktopTarget, DisplayId, PendingConsentView};
use crate::fleet::SpokeId;
use crate::screen::ScreenTriageView;
use crate::secrecy::{ScrubbedText, SecretRedactor};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, TS)]
pub struct TaskId(#[ts(type = "number")] pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, TS)]
pub struct BatchId(#[ts(type = "number")] pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum TaskOrigin {
    Voice,
    QuickBar,
    DeviceSheet,
    BackgroundWatcher,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum TaskExecutionLocation {
    LocalBrain,
    RemoteMesh,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum NodeTaskStatus {
    Queued,
    Running,
    Paused,
    PausedByUserTakeover,
    AwaitingConsent,
    Succeeded,
    Failed,
    Cancelled,
    Halted,
}

impl NodeTaskStatus {
    pub fn is_active(self) -> bool {
        matches!(
            self,
            Self::Queued
                | Self::Running
                | Self::Paused
                | Self::PausedByUserTakeover
                | Self::AwaitingConsent
        )
    }

    pub fn is_paused(self) -> bool {
        matches!(
            self,
            Self::Paused | Self::PausedByUserTakeover | Self::AwaitingConsent
        )
    }

    pub fn is_terminal(self) -> bool {
        !self.is_active()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct StepRecord {
    pub step_idx: u16,
    pub action_summary: ScrubbedText,
    pub fingerprint_hex: String,
    pub verified: bool,
    pub post_frame_sha256_hex: Option<String>,
    #[ts(type = "number")]
    pub executed_at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct TaskCorrection {
    pub text: ScrubbedText,
    #[ts(type = "number")]
    pub at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskCheckpoint {
    pub task_id: TaskId,
    pub target: DesktopTarget,
    pub goal: ScrubbedText,
    pub status: NodeTaskStatus,
    pub completed_steps: Vec<StepRecord>,
    pub corrections: Vec<TaskCorrection>,
    pub updated_at_ms: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawPersistedStepRecord {
    step_idx: u16,
    action_summary: String,
    fingerprint_hex: String,
    verified: bool,
    post_frame_sha256_hex: Option<String>,
    executed_at_ms: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawPersistedTaskCorrection {
    text: String,
    at_ms: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawPersistedCheckpoint {
    task_id: TaskId,
    target: DesktopTarget,
    goal: String,
    status: NodeTaskStatus,
    completed_steps: Vec<RawPersistedStepRecord>,
    corrections: Vec<RawPersistedTaskCorrection>,
    updated_at_ms: u64,
}

fn is_valid_hex(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|b| b.is_ascii_hexdigit())
}

impl TaskCheckpoint {
    pub fn from_persisted_json(
        raw: &str,
        redactor: &SecretRedactor,
    ) -> Result<Self, serde_json::Error> {
        let parsed: RawPersistedCheckpoint = serde_json::from_str(raw)?;
        for step in &parsed.completed_steps {
            if !is_valid_hex(&step.fingerprint_hex) || step.fingerprint_hex.len() > 128 {
                return Err(serde::de::Error::custom("invalid step fingerprint_hex"));
            }
            if let Some(sha) = &step.post_frame_sha256_hex {
                if sha.len() != 64 || !is_valid_hex(sha) {
                    return Err(serde::de::Error::custom("invalid step post_frame_sha256_hex"));
                }
            }
        }
        let status = match parsed.status {
            NodeTaskStatus::Running | NodeTaskStatus::AwaitingConsent => NodeTaskStatus::Paused,
            other => other,
        };
        Ok(Self {
            task_id: parsed.task_id,
            target: parsed.target,
            goal: redactor.scrub(&parsed.goal),
            status,
            completed_steps: parsed
                .completed_steps
                .into_iter()
                .map(|s| StepRecord {
                    step_idx: s.step_idx,
                    action_summary: redactor.scrub(&s.action_summary),
                    fingerprint_hex: s.fingerprint_hex,
                    verified: s.verified,
                    post_frame_sha256_hex: s.post_frame_sha256_hex,
                    executed_at_ms: s.executed_at_ms,
                })
                .collect(),
            corrections: parsed
                .corrections
                .into_iter()
                .map(|c| TaskCorrection {
                    text: redactor.scrub(&c.text),
                    at_ms: c.at_ms,
                })
                .collect(),
            updated_at_ms: parsed.updated_at_ms,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct NodeTaskView {
    pub task_id: TaskId,
    pub batch_id: Option<BatchId>,
    pub spoke_id: SpokeId,
    pub intent: FleetIntent,
    pub origin: TaskOrigin,
    pub location: TaskExecutionLocation,
    pub status: NodeTaskStatus,
    pub instruction: ScrubbedText,
    pub summary: Option<ScrubbedText>,
    #[ts(type = "number")]
    pub started_at_ms: u64,
    #[ts(type = "number")]
    pub updated_at_ms: u64,
    pub latency_ms: Option<u32>,
    pub target_display: Option<DisplayId>,
    pub current_step: Option<u16>,
    pub pending_consent: Option<PendingConsentView>,
    pub recent_steps: Vec<StepRecord>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct NodeEvaristoSummary {
    pub busy: bool,
    pub queued_count: u16,
    pub active_task: Option<NodeTaskView>,
    pub last_completed_task: Option<NodeTaskView>,
    pub last_screen_verdict: Option<ScreenTriageView>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeTaskSpec {
    pub task_id: TaskId,
    pub batch_id: Option<BatchId>,
    pub spoke_id: SpokeId,
    pub intent: FleetIntent,
    pub origin: TaskOrigin,
    pub source: DecisionSource,
    pub instruction: ScrubbedText,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn node_task_status_partitions_active_paused_and_terminal() {
        for status in [
            NodeTaskStatus::Queued,
            NodeTaskStatus::Running,
            NodeTaskStatus::Paused,
            NodeTaskStatus::PausedByUserTakeover,
            NodeTaskStatus::AwaitingConsent,
        ] {
            assert!(status.is_active());
            assert!(!status.is_terminal());
        }
        assert!(!NodeTaskStatus::Queued.is_paused());
        assert!(!NodeTaskStatus::Running.is_paused());
        assert!(NodeTaskStatus::Paused.is_paused());
        assert!(NodeTaskStatus::PausedByUserTakeover.is_paused());
        assert!(NodeTaskStatus::AwaitingConsent.is_paused());

        for status in [
            NodeTaskStatus::Succeeded,
            NodeTaskStatus::Failed,
            NodeTaskStatus::Cancelled,
            NodeTaskStatus::Halted,
        ] {
            assert!(!status.is_active());
            assert!(!status.is_paused());
            assert!(status.is_terminal());
        }
    }

    #[test]
    fn task_checkpoint_rescrubs_persisted_text_and_pauses_running_status() {
        use crate::desktop::SessionBootId;
        let redactor = SecretRedactor::with_default_blocklist();
        let raw = serde_json::json!({
            "taskId": 12,
            "target": {
                "spokeId": "node1-mac",
                "displayId": 3,
                "sessionBootId": "boot-abc123"
            },
            "goal": "use Bearer eyJ.supersecret token",
            "status": "running",
            "completedSteps": [{
                "stepIdx": 0,
                "actionSummary": "typed ops_tok123",
                "fingerprintHex": "abcd",
                "verified": true,
                "postFrameSha256Hex": null,
                "executedAtMs": 500
            }],
            "corrections": [{
                "text": "skip op_xyz987",
                "atMs": 550
            }],
            "updatedAtMs": 600
        })
        .to_string();

        let checkpoint = TaskCheckpoint::from_persisted_json(&raw, &redactor).expect("load checkpoint");
        assert_eq!(checkpoint.status, NodeTaskStatus::Paused);
        assert_eq!(checkpoint.target.display_id, DisplayId(3));
        assert_eq!(
            checkpoint.target.session_boot_id,
            SessionBootId::parse("boot-abc123").expect("boot")
        );
        assert!(!checkpoint.goal.as_str().contains("eyJ.supersecret"));
        assert!(!checkpoint.completed_steps[0].action_summary.as_str().contains("ops_tok123"));
        assert!(!checkpoint.corrections[0].text.as_str().contains("op_xyz987"));

        let awaiting_raw = raw.replace("\"status\":\"running\"", "\"status\":\"awaiting_consent\"");
        let awaiting_cp =
            TaskCheckpoint::from_persisted_json(&awaiting_raw, &redactor).expect("awaiting cp");
        assert_eq!(awaiting_cp.status, NodeTaskStatus::Paused);

        let extra_field = raw.replace("\"updatedAtMs\":600", "\"extra\":1,\"updatedAtMs\":600");
        assert!(TaskCheckpoint::from_persisted_json(&extra_field, &redactor).is_err());

        let bad_fp = raw.replace("\"fingerprintHex\":\"abcd\"", "\"fingerprintHex\":\"not-hex!\"");
        assert!(TaskCheckpoint::from_persisted_json(&bad_fp, &redactor).is_err());

        let bad_sha = raw.replace(
            "\"postFrameSha256Hex\":null",
            "\"postFrameSha256Hex\":\"abcd\"",
        );
        assert!(TaskCheckpoint::from_persisted_json(&bad_sha, &redactor).is_err());

        let good_sha_hex = "a".repeat(64);
        let good_sha = raw.replace(
            "\"postFrameSha256Hex\":null",
            &format!("\"postFrameSha256Hex\":\"{good_sha_hex}\""),
        );
        let good_cp = TaskCheckpoint::from_persisted_json(&good_sha, &redactor).expect("valid sha");
        assert_eq!(
            good_cp.completed_steps[0].post_frame_sha256_hex.as_deref(),
            Some(good_sha_hex.as_str())
        );
    }

    #[test]
    fn node_task_view_serializes_camel_case_with_snake_case_enums() {
        let view = NodeTaskView {
            task_id: TaskId(7),
            batch_id: Some(BatchId(3)),
            spoke_id: SpokeId::parse("node2-mac").expect("spoke"),
            intent: FleetIntent::ScreenTriageActionable,
            origin: TaskOrigin::DeviceSheet,
            location: TaskExecutionLocation::RemoteMesh,
            status: NodeTaskStatus::Running,
            instruction: ScrubbedText::from_static("triage screen"),
            summary: None,
            started_at_ms: 100,
            updated_at_ms: 150,
            latency_ms: Some(50),
            target_display: Some(DisplayId(3)),
            current_step: Some(1),
            pending_consent: None,
            recent_steps: Vec::new(),
        };
        let json = serde_json::to_value(&view).expect("serialize NodeTaskView");
        assert_eq!(json["taskId"], 7);
        assert_eq!(json["batchId"], 3);
        assert_eq!(json["spokeId"], "node2-mac");
        assert_eq!(json["intent"], "screen_triage");
        assert_eq!(json["origin"], "device_sheet");
        assert_eq!(json["location"], "remote_mesh");
        assert_eq!(json["status"], "running");
        assert_eq!(json["instruction"], "triage screen");
        assert!(json["summary"].is_null());
        assert_eq!(json["startedAtMs"], 100);
        assert_eq!(json["updatedAtMs"], 150);
        assert_eq!(json["latencyMs"], 50);
        assert_eq!(json["targetDisplay"], 3);
        assert_eq!(json["currentStep"], 1);
        assert!(json["pendingConsent"].is_null());
        assert_eq!(json["recentSteps"], serde_json::json!([]));
    }
}
