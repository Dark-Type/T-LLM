use std::{collections::HashMap, sync::Mutex};

use adlamrub_client::{Api, ApiError};
use adlamrub_contracts::{
    Approval, ApprovalDecision, Channel, ComputerRun, ControlSelection, ControlSession,
    ControlTarget, CreateComputerRun, Run, Session, ToolAccess,
};
use tauri::State;
use uuid::Uuid;

mod device_model;
mod devices;
mod local_file;
mod voice;

#[tauri::command]
async fn cube_control_enabled(state: State<'_, Connection>) -> Result<bool, ApiError> {
    state.api()?.cubetouch_enabled().await
}

#[tauri::command]
async fn cube_available(_app: tauri::AppHandle) -> bool {
    #[cfg(target_os = "android")]
    return tauri_plugin_adlamrub_device::call(&_app, "cubeAvailable", ()).unwrap_or(false);
    #[cfg(target_os = "macos")]
    return cube_app().is_some();
    #[cfg(not(any(target_os = "android", target_os = "macos")))]
    false
}

#[cfg(target_os = "macos")]
fn cube_app() -> Option<std::path::PathBuf> {
    let path =
        std::path::PathBuf::from(adlamrub_contracts::config_var_os("ADLAMRUB_CUBETOUCH_APP")?);
    (path.is_absolute() && path.extension().is_some_and(|ext| ext == "app") && path.is_dir())
        .then_some(path)
}

#[tauri::command]
async fn cube_open(_app: tauri::AppHandle) -> Result<(), ApiError> {
    #[cfg(target_os = "android")]
    return tauri_plugin_adlamrub_device::call(&_app, "cubeOpen", ())
        .map_err(|error| ApiError::new(error, false));
    #[cfg(target_os = "macos")]
    if let Some(path) = cube_app() {
        return std::process::Command::new("/usr/bin/open")
            .arg(path)
            .spawn()
            .map(|_| ())
            .map_err(|_| ApiError::new("Could not open the CubeTouch companion.", false));
    }
    Err(ApiError::new(
        "CubeTouch is unavailable in this build.",
        false,
    ))
}

#[derive(Default)]
struct Connection(Mutex<ClientState>);

#[derive(Default)]
struct ClientState {
    api: Option<Api>,
    controls: HashMap<Uuid, String>,
    generation: u64,
}

impl Connection {
    fn api(&self) -> Result<Api, ApiError> {
        self.client().map(|(api, _)| api)
    }

    fn client(&self) -> Result<(Api, u64), ApiError> {
        let state = self.0.lock().map_err(lock_error)?;
        Ok((connected(&state)?, state.generation))
    }

    fn approval_client(&self, run: Uuid) -> Result<(Api, Option<String>), ApiError> {
        let state = self.0.lock().map_err(lock_error)?;
        Ok((connected(&state)?, state.controls.get(&run).cloned()))
    }

    fn replace(&self, api: Option<Api>) -> Result<(), ApiError> {
        let mut state = self.0.lock().map_err(lock_error)?;
        let previous = std::mem::replace(&mut state.api, api);
        let controls = std::mem::take(&mut state.controls);
        state.generation += 1;
        if let Some(api) = previous {
            for run in controls.into_keys() {
                let api = api.clone();
                tauri::async_runtime::spawn(async move {
                    let _ = api.stop_control(run).await;
                });
            }
        }
        Ok(())
    }
}

fn connected(state: &ClientState) -> Result<Api, ApiError> {
    state
        .api
        .clone()
        .ok_or_else(|| ApiError::new("Connect to a server first.", false))
}

fn channel() -> Channel {
    if cfg!(target_os = "android") {
        Channel::Android
    } else {
        Channel::Desktop
    }
}

fn lock_error<T>(_: std::sync::PoisonError<T>) -> ApiError {
    ApiError::new("The connection could not be accessed.", false)
}

#[tauri::command]
async fn connect(
    state: State<'_, Connection>,
    server: String,
    token: String,
) -> Result<Vec<Session>, ApiError> {
    let api = Api::connect(&server, &token, false)?;
    let sessions = api.sessions().await?;
    state.replace(Some(api))?;
    Ok(sessions)
}

#[tauri::command]
fn disconnect(state: State<'_, Connection>) -> Result<(), ApiError> {
    state.replace(None)
}

#[tauri::command]
async fn sessions(state: State<'_, Connection>) -> Result<Vec<Session>, ApiError> {
    state.api()?.sessions().await
}

#[tauri::command]
async fn create_session(
    state: State<'_, Connection>,
    title: String,
    key: String,
) -> Result<Session, ApiError> {
    state.api()?.create_session(title, &key).await
}

#[tauri::command]
async fn history(state: State<'_, Connection>, session: Uuid) -> Result<Vec<Run>, ApiError> {
    state.api()?.history(session).await
}

#[tauri::command]
async fn submit(
    state: State<'_, Connection>,
    session: Uuid,
    input: String,
    key: String,
    tool_access: Option<String>,
) -> Result<Run, ApiError> {
    if adlamrub_contracts::contains_device_credentials(&input) {
        return Err(ApiError::new(
            "Enter device credentials in the local Devices editor.",
            false,
        ));
    }
    let access = tool_access
        .as_deref()
        .map(str::parse::<ToolAccess>)
        .transpose()
        .map_err(|error| ApiError::new(error.to_string(), false))?
        .unwrap_or_else(ToolAccess::ask);
    let api = state.api()?;
    api.submit_with_access(session, input, channel(), &key, access)
        .await
}

#[tauri::command]
async fn poll_run(state: State<'_, Connection>, id: Uuid) -> Result<Run, ApiError> {
    let (api, generation) = state.client()?;
    let run = api.run(id).await?;
    if run.status.is_terminal() {
        let mut client = state.0.lock().map_err(lock_error)?;
        if client.generation == generation {
            client.controls.remove(&id);
        }
    }
    Ok(run)
}

#[tauri::command]
async fn cancel(state: State<'_, Connection>, id: Uuid) -> Result<Run, ApiError> {
    state.api()?.cancel(id).await
}

#[tauri::command]
async fn approvals(state: State<'_, Connection>, run: Uuid) -> Result<Vec<Approval>, ApiError> {
    let (api, proof) = state.approval_client(run)?;
    api.approvals_with_control(run, proof.as_deref()).await
}

#[tauri::command]
async fn decide_approval(
    state: State<'_, Connection>,
    run: Uuid,
    approval: Uuid,
    decision: ApprovalDecision,
    confirm_destructive: Option<bool>,
) -> Result<Approval, ApiError> {
    let (api, proof) = state.approval_client(run)?;
    let decision = adlamrub_contracts::DecideApproval {
        decision,
        confirm_destructive: confirm_destructive.unwrap_or_default(),
    };
    api.review_approval(run, approval, decision, proof.as_deref())
        .await
}

#[tauri::command]
async fn control_targets(state: State<'_, Connection>) -> Result<Vec<ControlTarget>, ApiError> {
    state.api()?.control_targets().await
}

#[tauri::command]
async fn submit_computer(
    state: State<'_, Connection>,
    session: Uuid,
    input: String,
    selection: ControlSelection,
    key: String,
    proof: String,
) -> Result<ComputerRun, ApiError> {
    let (api, generation) = state.client()?;
    let result = api
        .submit_computer(
            session,
            CreateComputerRun {
                input,
                channel: channel(),
                selection,
            },
            &key,
            &proof,
        )
        .await?;
    {
        let mut client = state.0.lock().map_err(lock_error)?;
        if client.generation == generation {
            client.controls.insert(result.run.id, proof);
            return Ok(result);
        }
    }
    let _ = api.stop_control(result.run.id).await;
    Err(ApiError::new(
        "The connection changed during submission.",
        false,
    ))
}

#[tauri::command]
async fn poll_control(state: State<'_, Connection>, run: Uuid) -> Result<ControlSession, ApiError> {
    state.api()?.control_session(run).await
}

#[tauri::command]
async fn stop_control(state: State<'_, Connection>, run: Uuid) -> Result<ControlSession, ApiError> {
    state.api()?.stop_control(run).await
}

#[cfg(feature = "smoke-test")]
#[tauri::command]
async fn smoke_result(report: String) -> Result<(), String> {
    reqwest::Client::new()
        .post("http://127.0.0.1:18766/gui-result")
        .timeout(std::time::Duration::from_secs(10))
        .body(report)
        .send()
        .await
        .map_err(|error| error.to_string())?
        .error_for_status()
        .map_err(|error| error.to_string())?;
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let builder = tauri::Builder::default()
        .manage(Connection::default())
        .manage(devices::DeviceReview::default())
        .manage(voice::Voice::default())
        .plugin(
            tauri::plugin::Builder::<tauri::Wry>::new("local-navigation")
                .on_navigation(|_, url| {
                    matches!(
                        (url.scheme(), url.host_str()),
                        ("tauri", Some("localhost")) | ("http" | "https", Some("tauri.localhost"))
                    ) && url.port().is_none()
                        && url.username().is_empty()
                        && url.password().is_none()
                })
                .build(),
        );
    #[cfg(target_os = "android")]
    let builder = builder.plugin(tauri_plugin_adlamrub_device::init());
    #[cfg(not(feature = "smoke-test"))]
    let builder = builder.invoke_handler(tauri::generate_handler![
        connect,
        disconnect,
        sessions,
        create_session,
        history,
        submit,
        poll_run,
        cancel,
        approvals,
        decide_approval,
        control_targets,
        submit_computer,
        poll_control,
        stop_control,
        voice::voice_available,
        voice::voice_start,
        voice::voice_preview,
        voice::voice_finish,
        voice::voice_cancel,
        cube_available,
        cube_control_enabled,
        cube_open,
        devices::device_management_supported,
        devices::local_devices,
        devices::save_local_device,
        devices::propose_local_device_action,
        devices::review_local_device_action,
        local_file::local_file_supported,
        local_file::save_local_file,
    ]);
    #[cfg(feature = "smoke-test")]
    let builder = builder
        .plugin(
            tauri::plugin::Builder::<tauri::Wry>::new("gui-fixture")
                .js_init_script(include_str!("../../../../tests/gui_smoke.js"))
                .build(),
        )
        .invoke_handler(tauri::generate_handler![
            connect,
            disconnect,
            sessions,
            create_session,
            history,
            submit,
            poll_run,
            cancel,
            approvals,
            decide_approval,
            control_targets,
            submit_computer,
            poll_control,
            stop_control,
            voice::voice_available,
            voice::voice_start,
            voice::voice_preview,
            voice::voice_finish,
            voice::voice_cancel,
            cube_available,
            cube_control_enabled,
            cube_open,
            devices::device_management_supported,
            devices::local_devices,
            devices::save_local_device,
            devices::propose_local_device_action,
            devices::review_local_device_action,
            local_file::local_file_supported,
            local_file::save_local_file,
            smoke_result,
        ]);
    builder
        .run(tauri::generate_context!())
        .expect("could not start adlamrub");
}
