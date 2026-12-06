use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{Channel, Run};

pub const CONTROL_TOKEN_HEADER: &str = "x-adlamrub-control-token";
pub const MAX_CONTROL_TEXT_BYTES: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ControlSelection {
    pub device_id: Uuid,
    pub target_id: Uuid,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlTarget {
    #[serde(flatten)]
    pub selection: ControlSelection,
    pub device_label: String,
    pub window_label: String,
    pub simulated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateComputerRun {
    pub input: String,
    pub channel: Channel,
    pub selection: ControlSelection,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlStatus {
    Active,
    Stopped,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ControlSession {
    pub id: Uuid,
    pub run_id: Uuid,
    pub target: ControlTarget,
    pub expires_at: String,
    pub status: ControlStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComputerRun {
    pub run: Run,
    pub control: ControlSession,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlInputKind {
    Click,
    TypeText,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ControlInput {
    Click,
    TypeText { text: String },
}

impl ControlInput {
    pub fn kind(&self) -> ControlInputKind {
        match self {
            Self::Click => ControlInputKind::Click,
            Self::TypeText { .. } => ControlInputKind::TypeText,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ControlProposal {
    pub snapshot_id: Uuid,
    pub element_id: Uuid,
    pub input: ControlInput,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlRole {
    Button,
    TextField,
    Label,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlElement {
    pub id: Uuid,
    pub role: ControlRole,
    pub label: String,
    pub value: Option<String>,
    pub supported_inputs: Vec<ControlInputKind>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlObservation {
    pub snapshot_id: Uuid,
    pub selection: ControlSelection,
    pub elements: Vec<ControlElement>,
}
