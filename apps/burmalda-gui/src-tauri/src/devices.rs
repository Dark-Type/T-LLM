//! Device enrollment stays on this host and uses only native process IPC.

use burmalda_client::ApiError;
use burmalda_contracts::LocalBleDevice;
use uuid::Uuid;

#[tauri::command]
pub(super) fn device_management_supported() -> bool {
    cfg!(target_os = "macos")
}

#[tauri::command]
pub(super) async fn local_devices() -> Result<Vec<LocalBleDevice>, ApiError> {
    let data = run("--vault-list", None).await?;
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
    let result = run(operation, Some(data)).await?;
    serde_json::from_slice(&result)
        .map_err(|_| error("The companion returned an invalid device registration."))
}

fn error(message: &str) -> ApiError {
    ApiError::new(message, false)
}

#[cfg(target_os = "macos")]
async fn run(operation: &'static str, input: Option<Vec<u8>>) -> Result<Vec<u8>, ApiError> {
    tauri::async_runtime::spawn_blocking(move || native::call(operation, input))
        .await
        .map_err(|_| error("The Bluetooth companion stopped."))?
}

#[cfg(not(target_os = "macos"))]
async fn run(_: &'static str, _: Option<Vec<u8>>) -> Result<Vec<u8>, ApiError> {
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

    use super::{ApiError, error};

    pub(super) fn call(operation: &str, input: Option<Vec<u8>>) -> Result<Vec<u8>, ApiError> {
        let path = driver().ok_or_else(|| {
            error("Install or build the Adlamrub Bluetooth companion on this Mac.")
        })?;
        let mut guard = Command::new(path)
            .arg(operation)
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
                            "Enable Bluetooth and check the companion's Bluetooth permission."
                        }
                        Some(15) => {
                            "More than one Bluetooth device matched. Move the intended device closer and retry."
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
                return Err(error("The Bluetooth verification timed out."));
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
        let configured = std::env::var_os("BURMALDA_LOCAL_BLE_DRIVER").map(PathBuf::from);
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
