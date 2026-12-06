//! Device enrollment stays on this host and uses only native process IPC.

use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

use adlamrub_client::ApiError;
use adlamrub_contracts::{BleAction, LocalBleDevice};
use tauri::State;
use uuid::Uuid;

#[tauri::command]
pub(super) fn device_management_supported() -> bool {
    cfg!(target_os = "macos")
}

#[tauri::command]
pub(super) async fn local_devices() -> Result<Vec<LocalBleDevice>, ApiError> {
    let data = run(vec!["--vault-list".into()], None, None).await?;
    serde_json::from_slice(&data)
        .map_err(|_| error("The companion returned an invalid device list."))
}

#[tauri::command]
pub(super) async fn save_local_device(
    name: String,
    paste: String,
    replace: Option<Uuid>,
) -> Result<LocalBleDevice, ApiError> {
    if !(1..=64).contains(&name.trim().len()) || paste.len() > 4096 {
        return Err(error("Enter a valid device name and credential block."));
    }
    let operation = if paste.is_empty() {
        if replace.is_none() {
            return Err(error("Paste a credential block to add the device."));
        }
        "--vault-rename"
    } else {
        "--vault-add"
    };
    let data =
        serde_json::to_vec(&serde_json::json!({"name":name,"paste":paste,"replace":replace}))
            .map_err(|_| error("Could not prepare the device import."))?;
    if data.len() > 8192 {
        return Err(error("The credential block is too large."));
    }
    let result = run(vec![operation.into()], Some(data), None).await?;
    serde_json::from_slice(&result)
        .map_err(|_| error("The companion returned an invalid device registration."))
}

#[derive(Default)]
pub(super) struct DeviceReview(Mutex<ReviewState>);

#[derive(Default)]
struct ReviewState {
    pending: Option<PendingReview>,
    running: bool,
}

struct PendingReview {
    id: Uuid,
    device: LocalBleDevice,
    action: BleAction,
    expires: Instant,
}

#[tauri::command]
pub(super) async fn propose_local_device_action(
    state: State<'_, DeviceReview>,
    input: String,
    previous_device: Option<Uuid>,
    previous_action: Option<BleAction>,
) -> Result<serde_json::Value, ApiError> {
    {
        let mut state = state.0.lock().map_err(super::lock_error)?;
        if state.running
            || state
                .pending
                .as_ref()
                .is_some_and(|review| Instant::now() < review.expires)
        {
            return Err(error("Finish the current device action first."));
        }
        state.running = true;
    }
    let _guard = RunningReview { state: &state };
    let devices = local_devices().await?;
    let prior = previous_device
        .and_then(|id| devices.iter().find(|device| device.id == id))
        .zip(previous_action);
    let (device, action) = super::device_model::propose(&input, &devices, prior).await?;
    let mut state = state.0.lock().map_err(super::lock_error)?;
    let id = Uuid::new_v4();
    let expires = Instant::now() + Duration::from_secs(120);
    let result = serde_json::json!({ "id": id, "device": device, "action": action, "expires_at_ms": now_ms() + 120_000 });
    state.pending = Some(PendingReview {
        id,
        device,
        action,
        expires,
    });
    Ok(result)
}

#[tauri::command]
pub(super) async fn review_local_device_action(
    state: State<'_, DeviceReview>,
    id: Uuid,
    approve: bool,
) -> Result<bool, ApiError> {
    let review = {
        let mut state = state.0.lock().map_err(super::lock_error)?;
        if state.pending.as_ref().is_none_or(|review| review.id != id) {
            return Err(error("This approval has closed. Ask for a new action."));
        }
        let review = state.pending.take().expect("matched pending approval");
        if !approve {
            return Ok(false);
        }
        if Instant::now() >= review.expires {
            return Err(error("This approval has expired. Ask for a new action."));
        }
        state.running = true;
        review
    };
    let _guard = RunningReview { state: &state };
    if !local_devices().await?.contains(&review.device) {
        return Err(error(
            "The local registration changed. Ask for a new action.",
        ));
    }
    let execution = PressExecution {
        expires: review.expires,
    };
    if !execution.may_continue() {
        return Err(error("This approval has expired. Ask for a new action."));
    }
    let report = run(
        vec![
            "--vault-run".into(),
            review.device.id.to_string(),
            review.action.as_str().into(),
        ],
        None,
        Some(execution),
    )
    .await?;
    let result: serde_json::Value = serde_json::from_slice(&report).map_err(|_| {
        error("The Bluetooth companion returned an unreadable result. Check the device before trying again.")
    })?;
    if result["acknowledged"] != true {
        return Err(error(
            "The device did not acknowledge the command. Check it before trying again.",
        ));
    }
    let confirmed = match review.action {
        BleAction::Press => result["requested_trigger_reported"] == true,
        BleAction::Lock => result["lock_state"] == "locked",
        BleAction::Unlock => result["lock_state"] == "unlocked",
    };
    if !confirmed {
        return Err(error(match review.action {
            BleAction::Press => {
                "The device acknowledged the press but did not report the trigger change. Check whether it moved before trying again."
            }
            BleAction::Lock | BleAction::Unlock => {
                "The device acknowledged the command but did not confirm the requested lock state. Check it before trying again."
            }
        }));
    }
    Ok(true)
}

struct RunningReview<'a> {
    state: &'a DeviceReview,
}

impl Drop for RunningReview<'_> {
    fn drop(&mut self) {
        if let Ok(mut state) = self.state.0.lock() {
            state.running = false;
        }
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(i64::MAX - 120_000, |time| time.as_millis() as i64)
}

struct PressExecution {
    expires: Instant,
}

impl PressExecution {
    fn may_continue(&self) -> bool {
        Instant::now() < self.expires
    }
}

fn error(message: &str) -> ApiError {
    ApiError::new(message, false)
}

#[cfg(target_os = "macos")]
async fn run(
    args: Vec<String>,
    input: Option<Vec<u8>>,
    press: Option<PressExecution>,
) -> Result<Vec<u8>, ApiError> {
    tauri::async_runtime::spawn_blocking(move || native::call(args, input, press))
        .await
        .map_err(|_| error("The Bluetooth companion stopped."))?
}

#[cfg(not(target_os = "macos"))]
async fn run(
    _: Vec<String>,
    _: Option<Vec<u8>>,
    _: Option<PressExecution>,
) -> Result<Vec<u8>, ApiError> {
    Err(error(
        "Register devices on the Mac running the Bluetooth companion.",
    ))
}

#[cfg(target_os = "macos")]
mod native {
    use std::{
        io::{Read, Write},
        path::PathBuf,
        process::{Command, Stdio},
        thread,
        time::{Duration, Instant},
    };

    use super::{ApiError, PressExecution, error};

    pub(super) fn call(
        args: Vec<String>,
        input: Option<Vec<u8>>,
        press: Option<PressExecution>,
    ) -> Result<Vec<u8>, ApiError> {
        let ensure_active = || {
            if press.as_ref().is_some_and(|press| !press.may_continue()) {
                return Err(error("The approved press expired or was cancelled."));
            }
            Ok(())
        };
        ensure_active()?;
        let path = driver().ok_or_else(|| {
            error("Install or build the Adlamrub Bluetooth companion on this Mac.")
        })?;
        let mut guard = Command::new(path)
            .args(args)
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map(Child)
            .map_err(|_| error("Could not start the Bluetooth companion."))?;
        if let Some(data) = input {
            let mut stdin = guard
                .0
                .stdin
                .take()
                .ok_or_else(|| error("Could not open the local import pipe."))?;
            stdin
                .write_all(&data)
                .map_err(|_| error("Could not send the credentials to the local companion."))?;
        }
        let deadline = Instant::now() + Duration::from_secs(26);
        loop {
            ensure_active()?;
            if let Some(status) = guard
                .0
                .try_wait()
                .map_err(|_| error("The Bluetooth companion stopped."))?
            {
                if !status.success() {
                    return Err(error(match status.code() {
                        Some(64) => {
                            "Enter a valid device name or a supported Tuya credential block."
                        }
                        Some(65) => "That device name is already taken.",
                        Some(66) => "The local Keychain registry is unavailable or full.",
                        Some(67) => {
                            "The device registration changed. Refresh the device list and try again."
                        }
                        Some(10) => {
                            "Enable Bluetooth and allow Adlamrub under Privacy & Security → Bluetooth."
                        }
                        Some(11) => {
                            "The registered Bluetooth device was not found. Bring it closer and check its battery."
                        }
                        Some(12) => {
                            "The Bluetooth connection failed. Make sure the device is nearby and available."
                        }
                        Some(13) => {
                            "The device did not confirm Bluetooth authentication. Check the saved registration."
                        }
                        Some(14) => {
                            "The device did not acknowledge the command. Check it before trying again."
                        }
                        Some(15) => {
                            "More than one Bluetooth device matched. Move the intended device closer and retry."
                        }
                        Some(16) => {
                            "The companion could not verify the device state. No command was sent."
                        }
                        Some(17) => "The CubeTouch must be in Push mode. No press was sent.",
                        None => {
                            "The Bluetooth companion stopped unexpectedly. Check the device and Adlamrub’s Bluetooth permission before trying again."
                        }
                        _ => {
                            "Could not verify the device. Check its credentials, Bluetooth range, and availability."
                        }
                    }));
                }
                let mut bytes = Vec::new();
                guard
                    .0
                    .stdout
                    .take()
                    .ok_or_else(|| error("The Bluetooth companion returned no data."))?
                    .take(16385)
                    .read_to_end(&mut bytes)
                    .map_err(|_| error("Could not read the device registration."))?;
                if bytes.len() > 16384 {
                    return Err(error("The Bluetooth registry returned too much data."));
                }
                return Ok(bytes);
            }
            if Instant::now() >= deadline {
                return Err(error(if press.is_some() {
                    "The Bluetooth action timed out. Check the device before trying again."
                } else {
                    "The Bluetooth verification timed out."
                }));
            }
            thread::sleep(Duration::from_millis(30));
        }
    }

    struct Child(std::process::Child);

    impl Drop for Child {
        fn drop(&mut self) {
            if self.0.try_wait().ok().flatten().is_none() {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
    }

    fn driver() -> Option<PathBuf> {
        let relative = "Adlamrub Fingerbot Bridge.app/Contents/MacOS/AdlamrubFingerbot";
        let configured =
            adlamrub_contracts::config_var_os("ADLAMRUB_LOCAL_BLE_DRIVER").map(PathBuf::from);
        let installed = std::env::var_os("HOME")
            .map(|home| PathBuf::from(home).join("Applications").join(relative));
        let system = Some(PathBuf::from("/Applications").join(relative));
        let development = Some(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../../target/cubetouch")
                .join(relative),
        );
        [configured, installed, system, development]
            .into_iter()
            .flatten()
            .find(|path| path.is_absolute() && path.is_file())?
            .canonicalize()
            .ok()
    }
}
