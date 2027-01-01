use crate::decisions::{DecisionSource, FleetIntent};
use crate::fleet::SpokeId;
use crate::screen::ScreenTriageView;
use crate::secrecy::ScrubbedText;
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
    Succeeded,
    Failed,
    Cancelled,
    Halted,
}

impl NodeTaskStatus {
    pub fn is_active(self) -> bool {
        matches!(self, Self::Queued | Self::Running)
    }

    pub fn is_terminal(self) -> bool {
        !self.is_active()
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
    fn node_task_status_partitions_active_and_terminal() {
        assert!(NodeTaskStatus::Queued.is_active());
        assert!(NodeTaskStatus::Running.is_active());
        assert!(!NodeTaskStatus::Queued.is_terminal());
        assert!(!NodeTaskStatus::Running.is_terminal());

        for status in [
            NodeTaskStatus::Succeeded,
            NodeTaskStatus::Failed,
            NodeTaskStatus::Cancelled,
            NodeTaskStatus::Halted,
        ] {
            assert!(!status.is_active());
            assert!(status.is_terminal());
        }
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
    }
}
