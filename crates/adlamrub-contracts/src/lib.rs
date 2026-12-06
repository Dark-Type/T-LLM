//! Rust DTOs for the public v1 HTTP API. Wire details live in contracts/openapi.yaml.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

mod computer;
pub use computer::*;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateSession {
    pub title: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Session {
    pub id: Uuid,
    pub title: String,
    pub created_at: String,
}

macro_rules! wire_enum {
    ($name:ident { $($variant:ident => $value:literal),* $(,)? }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        pub enum $name {
            $(#[serde(rename = $value)] $variant),*
        }

        impl $name {
            pub fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $value),*
                }
            }
        }

        impl std::str::FromStr for $name {
            type Err = ();
            fn from_str(value: &str) -> Result<Self, Self::Err> {
                match value {
                    $($value => Ok(Self::$variant),)*
                    _ => Err(()),
                }
            }
        }
    };
}

wire_enum!(Channel {
    Desktop => "desktop",
    Android => "android",
    Telegram => "telegram",
    Cli => "cli",
    Api => "api",
});

wire_enum!(RunStatus {
    Queued => "queued",
    Running => "running",
    Cancelling => "cancelling",
    Succeeded => "succeeded",
    Failed => "failed",
    Cancelled => "cancelled",
});

impl RunStatus {
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Succeeded | Self::Failed | Self::Cancelled)
    }
}

pub const TOOL_ACCESS_HEADER: &str = "x-adlamrub-tool-access";

/// Read configuration from installations created before the product rename.
pub fn config_var(name: &str) -> Result<String, std::env::VarError> {
    config_var_os(name)
        .ok_or(std::env::VarError::NotPresent)?
        .into_string()
        .map_err(std::env::VarError::NotUnicode)
}

pub fn config_var_os(name: &str) -> Option<std::ffi::OsString> {
    std::env::var_os(name).or_else(|| {
        let suffix = name.strip_prefix("ADLAMRUB_")?;
        let previous: String = "ADLAMRUB".chars().rev().collect();
        std::env::var_os(format!("{previous}_{suffix}"))
    })
}

wire_enum!(ToolScope {
    WorkspaceRead => "workspace-read",
    WorkspaceWrite => "workspace-write",
    WorkspaceShell => "workspace-shell",
    WebSearch => "web-search",
    CalendarRead => "calendar-read",
    GithubRead => "github-read",
    Reminder => "reminder",
    ExternalMcp => "external-mcp",
    CubeTouch => "cubetouch",
    Lights => "lights",
    LocalBle => "ble-devices",
    ClientFile => "client-file",
});

impl ToolScope {
    const ALL: [Self; 12] = [
        Self::WorkspaceRead,
        Self::WorkspaceWrite,
        Self::WorkspaceShell,
        Self::WebSearch,
        Self::CalendarRead,
        Self::GithubRead,
        Self::Reminder,
        Self::ExternalMcp,
        Self::CubeTouch,
        Self::Lights,
        Self::LocalBle,
        Self::ClientFile,
    ];

    fn bit(self) -> u16 {
        // Persisted assignments are independent of enum declaration order.
        match self {
            Self::WorkspaceRead => 1,
            Self::WorkspaceWrite => 2,
            Self::WorkspaceShell => 4,
            Self::WebSearch => 8,
            Self::CalendarRead => 16,
            Self::GithubRead => 32,
            Self::Reminder => 64,
            Self::ExternalMcp => 128,
            Self::CubeTouch => 256,
            Self::Lights => 512,
            Self::LocalBle => 1024,
            Self::ClientFile => 2048,
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ToolAccess(u16);

impl ToolAccess {
    const ASK: u16 = 1 << 15;

    pub const fn ask() -> Self {
        Self(Self::ASK)
    }

    pub fn asks(self) -> bool {
        self.0 & Self::ASK != 0
    }

    pub fn from_bits(bits: u16) -> Self {
        Self(bits)
    }

    pub fn bits(self) -> u16 {
        self.0
    }

    pub fn allows(self, scope: ToolScope) -> bool {
        self.asks() || self.0 & scope.bit() != 0
    }

    pub fn without(self, scope: ToolScope) -> Self {
        Self(self.0 & !scope.bit())
    }
}

impl std::str::FromStr for ToolAccess {
    type Err = ToolAccessError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        if value == "ask" {
            return Ok(Self::ask());
        }
        let mut access = Self::default();
        for scope in value.split(',') {
            let scope = scope
                .trim()
                .parse::<ToolScope>()
                .map_err(|_| ToolAccessError)?;
            if access.allows(scope) {
                return Err(ToolAccessError);
            }
            access.0 |= scope.bit();
        }
        Ok(access)
    }
}

impl std::fmt::Display for ToolAccess {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.asks() {
            return f.write_str("ask");
        }
        let mut separator = "";
        for scope in ToolScope::ALL
            .into_iter()
            .filter(|scope| self.allows(*scope))
        {
            write!(f, "{separator}{}", scope.as_str())?;
            separator = ",";
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ToolAccessError;

impl std::fmt::Display for ToolAccessError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Use 'ask' or a comma-separated list of distinct scopes: workspace-read, workspace-write, workspace-shell, web-search, calendar-read, github-read, reminder, external-mcp, cubetouch, lights, ble-devices, client-file.")
    }
}

impl std::error::Error for ToolAccessError {}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateRun {
    pub input: String,
    pub channel: Channel,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Run {
    pub id: Uuid,
    pub session_id: Uuid,
    pub input: String,
    pub channel: Channel,
    pub status: RunStatus,
    pub output: Option<String>,
    pub error: Option<Problem>,
    pub created_at: String,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
}

wire_enum!(ApprovalStatus {
    Pending => "pending",
    Approved => "approved",
    Denied => "denied",
    Consumed => "consumed",
    Expired => "expired",
    Voided => "voided",
});

wire_enum!(LightState { On => "on", Off => "off" });
wire_enum!(BleKind { CubeTouch => "cubetouch", Lock => "lock" });
wire_enum!(BleAction { Press => "press", Lock => "lock", Unlock => "unlock" });

impl BleAction {
    pub fn kind(self) -> BleKind {
        match self {
            Self::Press => BleKind::CubeTouch,
            Self::Lock | Self::Unlock => BleKind::Lock,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LocalBleDevice {
    pub id: Uuid,
    pub name: String,
    pub kind: BleKind,
}

pub fn contains_device_credentials(input: &str) -> bool {
    let fields: std::collections::HashSet<_> = input
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .map(str::to_ascii_lowercase)
        .collect();
    (fields.contains("localkey") || fields.contains("local_key"))
        && (fields.contains("deviceid") || fields.contains("device_id"))
        && (input.contains(':') || input.contains('='))
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CreateClientPressRun {
    pub input: String,
    pub device: LocalBleDevice,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ClientPressClaim {
    pub lease: Uuid,
    pub expires_at_ms: i64,
    pub device: LocalBleDevice,
}

wire_enum!(ClientPressOutcome {
    Acknowledged => "acknowledged",
    Unconfirmed => "unconfirmed",
});

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ClientPressReport {
    pub lease: Uuid,
    pub outcome: ClientPressOutcome,
}

wire_enum!(ApprovalDecision {
    Approve => "approve",
    Deny => "deny",
});

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DecideApproval {
    pub decision: ApprovalDecision,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub confirm_destructive: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ApprovalAction {
    WorkspaceFolder {
        path: String,
    },
    FileEdit {
        workspace: String,
        path: String,
        before: Option<String>,
        after: String,
        expected_sha256: Option<String>,
    },
    ClientFileCreate {
        file: ClientFile,
    },
    ClientCubeTouchPress {
        device: LocalBleDevice,
    },
    ShellCommand {
        workspace: String,
        cwd: String,
        command: String,
        network: String,
        timeout_seconds: u64,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        input_files: Vec<String>,
        #[serde(default)]
        destructive: bool,
    },
    Reminder {
        due_at: String,
        message: String,
        #[serde(flatten)]
        destination: ReminderDestination,
    },
    CubeTouchPress {
        device_label: String,
        bridge_origin: String,
        entity_id: String,
    },
    BleDeviceAction {
        device_name: String,
        action: BleAction,
    },
    BleDeviceRename {
        device_name: String,
        new_name: String,
    },
    BleDeviceCredentials {
        device_id: Uuid,
        device_name: String,
    },
    LightSet {
        device_label: String,
        bridge_origin: String,
        entity_id: String,
        state: LightState,
    },
    ToolUse {
        tool: String,
        arguments: serde_json::Map<String, serde_json::Value>,
    },
    ComputerInput {
        control_id: Uuid,
        target: ControlTarget,
        element: ControlElement,
        proposal: ControlProposal,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClientFile {
    pub folder: String,
    pub name: String,
    pub text: String,
}

impl ClientFile {
    pub fn valid(&self) -> bool {
        let name = self.name.as_str();
        let folder = self.folder.as_str();
        (1..=1024).contains(&folder.len())
            && folder == folder.trim()
            && !folder.starts_with("//")
            && !folder.starts_with("\\\\")
            && !folder.chars().any(char::is_control)
            && !folder.split(['/', '\\']).any(|part| part == "..")
            && (1..=240).contains(&name.len())
            && name == name.trim()
            && !name.ends_with('.')
            && !name.contains(['/', '\\', ':', '<', '>', '"', '|', '?', '*'])
            && !name.chars().any(char::is_control)
            && self.text.len() <= 8192
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClientFileClaim {
    pub lease: Uuid,
    pub expires_at_ms: i64,
    pub file: ClientFile,
}

wire_enum!(ClientFileOutcome {
    Saved => "saved",
    AlreadyExists => "already_exists",
    PermissionDenied => "permission_denied",
    Unavailable => "unavailable",
});

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClientFileReport {
    pub lease: Uuid,
    pub outcome: ClientFileOutcome,
}

impl ApprovalAction {
    pub fn needs_destructive_confirmation(&self) -> bool {
        matches!(
            self,
            Self::ShellCommand {
                destructive: true,
                ..
            }
        ) || matches!(self, Self::ShellCommand { command, .. } if destructive_command(command))
    }
}

/// Marks recognizable destructive commands for extra acknowledgement. Every
/// shell invocation still requires exact approval.
pub fn destructive_command(command: &str) -> bool {
    let words: Vec<_> = command
        .split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '-' | '_'))
        .filter(|word| !word.is_empty())
        .collect();
    words.iter().any(|word| {
        matches!(
            *word,
            "rm" | "rmdir"
                | "unlink"
                | "shred"
                | "wipefs"
                | "mkfs"
                | "dd"
                | "truncate"
                | "mv"
                | "chmod"
                | "chown"
                | "-delete"
        ) || [
            "Remove-Item",
            "Clear-Content",
            "Format-Volume",
            "Remove-Partition",
        ]
        .iter()
        .any(|cmdlet| word.eq_ignore_ascii_case(cmdlet))
    }) || (words.contains(&"git")
        && (words.contains(&"clean") || (words.contains(&"reset") && words.contains(&"--hard"))))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReminderDestination {
    pub telegram_chat_id: String,
    pub telegram_bot_id: String,
    pub provider_base: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Approval {
    pub id: Uuid,
    pub run_id: Uuid,
    pub status: ApprovalStatus,
    pub expires_at: String,
    pub action: ApprovalAction,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Problem {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ErrorResponse {
    pub error: Problem,
}

pub const MAX_VOICE_WAV_BYTES: usize = 44 + 30 * 16_000 * 2;

#[derive(Debug, Serialize, Deserialize)]
pub struct Transcription {
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub next_cursor: Option<String>,
}

/// MCP names exported by the dedicated workspace runner.
pub const WORKSPACE_TOOLS: &[&str] = &[
    "tree",
    "read_text",
    "write_text",
    "instructions",
    "skills_list",
    "skill_activate",
    "run_shell",
];

#[derive(Serialize)]
pub struct WorkspaceReadTool {
    pub name: &'static str,
    pub description: &'static str,
    #[serde(rename = "inputSchema")]
    pub schema: serde_json::Value,
}

pub fn workspace_read_tools() -> [WorkspaceReadTool; 5] {
    use serde_json::json;
    let path = || json!({"type":"string","minLength":1,"maxLength":512});
    let tool = |name, description, required, properties| WorkspaceReadTool {
        name,
        description,
        schema: json!({"type":"object","required":required,"properties":properties,"additionalProperties":false}),
    };
    [
        tool(
            "tree",
            "List paths inside the workspace. Use '.' for the root.",
            &[] as &[&str],
            json!({"path":path(),"depth":{"type":"integer","minimum":0,"maximum":5,"default":2}}),
        ),
        tool(
            "read_text",
            "Read a UTF-8 workspace file and return its SHA-256.",
            &["path"],
            json!({"path":path()}),
        ),
        tool(
            "instructions",
            "Read AGENTS.md for a path in root-to-target order. Closer instructions take precedence.",
            &["path"],
            json!({"path":path()}),
        ),
        tool(
            "skills_list",
            "Discover workspace skills by name and description.",
            &[],
            json!({}),
        ),
        tool(
            "skill_activate",
            "Read the Markdown instructions of a discovered workspace skill.",
            &["name"],
            json!({"name":{"type":"string","minLength":1,"maxLength":64}}),
        ),
    ]
}
