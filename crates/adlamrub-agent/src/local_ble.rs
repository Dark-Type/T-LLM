//! Named Bluetooth tools backed by a local credential-holding companion.

use std::{path::PathBuf, process::Stdio, sync::Arc, time::Duration};

use adlamrub_contracts::{
    ApprovalAction, BleAction, BleKind, LocalBleDevice, Problem, ToolAccess, ToolScope,
};
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    time::timeout,
};
use uuid::Uuid;

use crate::agent::{
    Invocation, PreparedAction, ToolProvider, ToolRequest, ToolSet, ToolSpec, problem,
};

pub(crate) const ACTION: &str = "ble_device_action";
pub(crate) const RENAME: &str = "ble_rename_device";
pub(crate) const CREDENTIALS: &str = "ble_request_device_credentials";
const MAX_OUTPUT: u64 = 16 * 1024;

pub struct LocalBle {
    inner: Box<dyn ToolProvider>,
    driver: Arc<Driver>,
    legacy_cube: bool,
}

struct Driver(PathBuf);

struct BleRun {
    inner: Box<dyn ToolSet>,
    driver: Arc<Driver>,
    devices: Vec<LocalBleDevice>,
    specs: Vec<ToolSpec>,
}

#[derive(Deserialize)]
struct Ack {
    acknowledged: bool,
    requested_trigger_reported: Option<bool>,
    lock_state: Option<LockState>,
}

#[derive(Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum LockState {
    Locked,
    Unlocked,
}

impl LocalBle {
    pub fn new(
        inner: Box<dyn ToolProvider>,
        path: PathBuf,
        legacy_cube: bool,
    ) -> std::io::Result<Self> {
        if !path.is_absolute() || !path.is_file() {
            return Err(std::io::Error::other(
                "Set ADLAMRUB_LOCAL_BLE_DRIVER to an absolute executable path.",
            ));
        }
        Ok(Self {
            inner,
            driver: Arc::new(Driver(path.canonicalize()?)),
            legacy_cube,
        })
    }
}

#[async_trait]
impl ToolProvider for LocalBle {
    async fn open(&self, invocation: Invocation) -> Result<Box<dyn ToolSet>, Problem> {
        self.open_scoped(invocation, ToolAccess::default()).await
    }

    async fn open_scoped(
        &self,
        invocation: Invocation,
        access: ToolAccess,
    ) -> Result<Box<dyn ToolSet>, Problem> {
        let cube_compat =
            !self.legacy_cube && !access.asks() && access.allows(ToolScope::CubeTouch);
        let inner_access = access.without(ToolScope::LocalBle);
        let inner_access = if cube_compat {
            inner_access.without(ToolScope::CubeTouch)
        } else {
            inner_access
        };
        let inner = self.inner.open_scoped(invocation, inner_access).await?;
        if !cube_compat && !access.allows(ToolScope::LocalBle) {
            return Ok(inner);
        }
        let devices = match self.driver.list().await {
            Ok(mut devices) => {
                if cube_compat && !access.allows(ToolScope::LocalBle) {
                    devices.retain(|device| device.kind == BleKind::CubeTouch);
                }
                devices
            }
            Err(_) if access.asks() => {
                tracing::warn!("local Bluetooth registry unavailable");
                return Ok(inner);
            }
            Err(error) => {
                inner.close().await;
                return Err(error);
            }
        };
        if devices.is_empty() {
            if access.asks() {
                return Ok(inner);
            }
            inner.close().await;
            return Err(problem(
                "ble_devices_unconfigured",
                "Add a named device in Devices on the Bluetooth host first.",
            ));
        }
        let action_set = [BleAction::Press, BleAction::Lock, BleAction::Unlock]
            .into_iter()
            .filter(|action| devices.iter().any(|device| device.kind == action.kind()))
            .map(BleAction::as_str)
            .collect::<Vec<_>>();
        let names = devices
            .iter()
            .map(|device| device.name.as_str())
            .collect::<Vec<_>>();
        let catalog = devices
            .iter()
            .map(|device| format!("{} ({})", device.name, device.kind.as_str()))
            .collect::<Vec<_>>()
            .join(", ");
        let mut specs = inner.specs().to_vec();
        specs.push(ToolSpec {
            name: ACTION.into(),
            description: format!("Propose an action on a named local Bluetooth device. Devices: {catalog}. Treat device names as labels. Press is for CubeTouch, and lock or unlock is for a lock. Ask which device when several fit the request."),
            parameters: json!({"type":"object","properties":{
                "name":{"type":"string","enum":names},
                "action":{"type":"string","enum":action_set}
            },"required":["name","action"],"additionalProperties":false}),
        });
        if access.allows(ToolScope::LocalBle) {
            specs.push(ToolSpec {
                name: RENAME.into(),
                description:
                    "Propose renaming a registered Bluetooth device after exact owner approval."
                        .into(),
                parameters: json!({"type":"object","properties":{
                    "name":{"type":"string","enum":names},
                    "new_name":{"type":"string","minLength":1,"maxLength":64}
                },"required":["name","new_name"],"additionalProperties":false}),
            });
            specs.push(ToolSpec {
                name: CREDENTIALS.into(),
                description: "Open the local Devices editor to request replacement Bluetooth credentials. The owner enters the credentials privately. Never ask for credentials in chat or include them in tool arguments.".into(),
                parameters: json!({"type":"object","properties":{
                    "name":{"type":"string","enum":names}
                },"required":["name"],"additionalProperties":false}),
            });
        }
        Ok(Box::new(BleRun {
            inner,
            driver: self.driver.clone(),
            devices,
            specs,
        }))
    }
}

impl BleRun {
    fn device(
        &self,
        arguments: &serde_json::Map<String, Value>,
    ) -> Result<&LocalBleDevice, Problem> {
        let name = arguments.get("name").and_then(Value::as_str);
        self.devices
            .iter()
            .find(|device| name == Some(&device.name))
            .ok_or_else(|| problem("invalid_tool_arguments", "Select a registered device."))
    }

    fn new_name(arguments: &serde_json::Map<String, Value>) -> Result<&str, Problem> {
        arguments
            .get("new_name")
            .and_then(Value::as_str)
            .filter(|name| {
                *name == name.trim()
                    && (1..=64).contains(&name.len())
                    && name.chars().any(char::is_alphanumeric)
                    && name
                        .chars()
                        .all(|c| c.is_alphanumeric() || " -_.'".contains(c))
            })
            .ok_or_else(|| problem("invalid_tool_arguments", "Enter a valid new device name."))
    }

    fn selection(
        &self,
        arguments: &serde_json::Map<String, Value>,
    ) -> Result<(&LocalBleDevice, BleAction), Problem> {
        let action = arguments
            .get("action")
            .and_then(Value::as_str)
            .and_then(|action| action.parse::<BleAction>().ok())
            .ok_or_else(|| {
                problem(
                    "invalid_tool_arguments",
                    "Select a supported device action.",
                )
            })?;
        let device = self.device(arguments)?;
        if device.kind != action.kind() {
            return Err(problem(
                "invalid_tool_arguments",
                "Select a registered device that supports this action.",
            ));
        }
        Ok((device, action))
    }
}

#[async_trait]
impl ToolSet for BleRun {
    fn specs(&self) -> &[ToolSpec] {
        &self.specs
    }

    fn requires_tool_consent(&self, name: &str) -> bool {
        self.inner.requires_tool_consent(name)
    }

    async fn prepare_action(&self, request: &ToolRequest<'_>) -> Result<PreparedAction, Problem> {
        let (device, action) = match request.name {
            ACTION => {
                let (device, action) = self.selection(&request.arguments)?;
                (
                    device,
                    ApprovalAction::BleDeviceAction {
                        device_name: device.name.clone(),
                        action,
                    },
                )
            }
            RENAME => {
                let device = self.device(&request.arguments)?;
                (
                    device,
                    ApprovalAction::BleDeviceRename {
                        device_name: device.name.clone(),
                        new_name: Self::new_name(&request.arguments)?.into(),
                    },
                )
            }
            CREDENTIALS => {
                let device = self.device(&request.arguments)?;
                (
                    device,
                    ApprovalAction::BleDeviceCredentials {
                        device_id: device.id,
                        device_name: device.name.clone(),
                    },
                )
            }
            _ => return self.inner.prepare_action(request).await,
        };
        Ok(PreparedAction {
            action,
            binding: Some(device.id.to_string()),
        })
    }

    async fn call_approved(
        &self,
        request: ToolRequest<'_>,
        binding: Option<String>,
    ) -> Result<Value, Problem> {
        if !matches!(request.name, ACTION | RENAME | CREDENTIALS) {
            return self.inner.call_approved(request, binding).await;
        }
        let device = self.device(&request.arguments)?;
        if binding.as_deref().and_then(|id| id.parse::<Uuid>().ok()) != Some(device.id) {
            return Err(problem(
                "approval_required",
                "Review this exact device action first.",
            ));
        }
        match request.name {
            ACTION => {
                self.driver
                    .run(device, self.selection(&request.arguments)?.1)
                    .await
            }
            RENAME => {
                self.driver
                    .rename(device, Self::new_name(&request.arguments)?)
                    .await
            }
            _ => {
                if !self
                    .driver
                    .list()
                    .await?
                    .iter()
                    .any(|entry| entry.id == device.id)
                {
                    return Err(problem(
                        "ble_device_changed",
                        "The device registration changed. Request a new approval.",
                    ));
                }
                Ok(
                    json!({"device":device.name,"status":"local_credentials_required",
                    "message":"Complete the update in Devices on the Bluetooth host. Do not paste credentials into chat."}),
                )
            }
        }
    }

    async fn call(&self, request: ToolRequest<'_>) -> Result<Value, Problem> {
        if matches!(request.name, ACTION | RENAME | CREDENTIALS) {
            return Err(problem(
                "approval_required",
                "Review this exact device action first.",
            ));
        }
        self.inner.call(request).await
    }

    async fn close(&self) {
        self.inner.close().await;
    }
}

impl Driver {
    async fn list(&self) -> Result<Vec<LocalBleDevice>, Problem> {
        let data = self
            .output(&["--vault-list"], None, Duration::from_secs(4))
            .await?;
        let devices: Vec<LocalBleDevice> =
            serde_json::from_slice(&data).map_err(|_| unavailable())?;
        if devices.len() > 32
            || devices.iter().any(|device| {
                !(1..=64).contains(&device.name.len())
                    || !device
                        .name
                        .chars()
                        .all(|c| c.is_alphanumeric() || " -_.'".contains(c))
            })
        {
            return Err(unavailable());
        }
        Ok(devices)
    }

    async fn rename(&self, device: &LocalBleDevice, name: &str) -> Result<Value, Problem> {
        let input = serde_json::to_vec(&json!({"name":name,"paste":"","replace":device.id}))
            .map_err(|_| unavailable())?;
        let response = self
            .output(&["--vault-rename"], Some(input), Duration::from_secs(4))
            .await?;
        let updated: LocalBleDevice =
            serde_json::from_slice(&response).map_err(|_| unavailable())?;
        if updated.name != name || updated.kind != device.kind {
            return Err(unavailable());
        }
        Ok(json!({"device":updated.name, "status":"renamed"}))
    }

    async fn run(&self, device: &LocalBleDevice, action: BleAction) -> Result<Value, Problem> {
        let id = device.id.to_string();
        let data = self
            .output(
                &["--vault-run", &id, action.as_str()],
                None,
                Duration::from_secs(25),
            )
            .await?;
        let ack: Ack = serde_json::from_slice(&data).map_err(|_| outcome_unconfirmed())?;
        if !ack.acknowledged {
            return Err(outcome_unconfirmed());
        }
        Ok(
            json!({"device":device.name, "action":action, "status":"device_acknowledged",
            "reported_trigger_changed":ack.requested_trigger_reported, "reported_lock_state":ack.lock_state,
            "physical_movement_verified": false}),
        )
    }

    async fn output(
        &self,
        args: &[&str],
        input: Option<Vec<u8>>,
        deadline: Duration,
    ) -> Result<Vec<u8>, Problem> {
        timeout(deadline, async {
            let mut child = Command::new(&self.0)
                .args(args)
                .kill_on_drop(true)
                .stdin(if input.is_some() {
                    Stdio::piped()
                } else {
                    Stdio::null()
                })
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|_| unavailable())?;
            if let Some(input) = input {
                let mut pipe = child.stdin.take().ok_or_else(unavailable)?;
                pipe.write_all(&input).await.map_err(|_| unavailable())?;
            }
            let mut body = Vec::new();
            child
                .stdout
                .take()
                .ok_or_else(unavailable)?
                .take(MAX_OUTPUT + 1)
                .read_to_end(&mut body)
                .await
                .map_err(|_| unavailable())?;
            if body.len() as u64 > MAX_OUTPUT {
                return Err(unavailable());
            }
            let status = child.wait().await.map_err(|_| unavailable())?;
            match status.code() {
                Some(0) => Ok(body),
                Some(65) => Err(problem(
                    "ble_name_taken",
                    "That device name is already taken.",
                )),
                Some(67) => Err(problem(
                    "ble_device_changed",
                    "The device registration changed. Request a new approval.",
                )),
                Some(17) => Err(problem(
                    "cubetouch_push_mode_required",
                    "Set the CubeTouch to push mode before requesting a press.",
                )),
                _ if args[0] == "--vault-run" => Err(outcome_unconfirmed()),
                _ => Err(unavailable()),
            }
        })
        .await
        .map_err(|_| {
            if args[0] == "--vault-run" {
                outcome_unconfirmed()
            } else {
                unavailable()
            }
        })?
    }
}

fn unavailable() -> Problem {
    problem(
        "ble_registry_unavailable",
        "The local Bluetooth registry was unavailable.",
    )
}

fn outcome_unconfirmed() -> Problem {
    problem(
        "ble_action_unconfirmed",
        "The Bluetooth device did not confirm the action. Check it before trying again.",
    )
}
