use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU64, Ordering},
};

use adlamrub_client::{Api, ApiError};
use tauri::{AppHandle, Manager, State, async_runtime};

#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
mod microphone;

#[derive(Default)]
pub(crate) struct Voice(Mutex<Option<Recording>>, AtomicU64);

struct Recording {
    route: Route,
    #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
    capture: microphone::Capture,
}

#[derive(Clone)]
struct Route {
    api: Api,
    generation: u64,
    ticket: u64,
    request: Arc<async_runtime::Mutex<()>>,
    stopped: Arc<AtomicBool>,
}

impl Route {
    fn check(&self, app: &AppHandle) -> Result<(), ApiError> {
        if app.state::<Voice>().1.load(Ordering::Acquire) != self.ticket
            || app.state::<super::Connection>().client()?.1 != self.generation
        {
            return Err(message("The recording was cancelled."));
        }
        Ok(())
    }

    async fn transcribe(
        &self,
        app: &AppHandle,
        wav: Vec<u8>,
        finish: bool,
    ) -> Result<String, ApiError> {
        let _slot = self.request.lock().await;
        self.check(app)?;
        if !finish && self.stopped.load(Ordering::Acquire) {
            return Err(message("The recording has stopped."));
        }
        let text = self.api.transcribe(wav).await?.text;
        self.check(app)?;
        Ok(text)
    }
}

fn message(error: impl Into<String>) -> ApiError {
    ApiError::new(error, false)
}

#[tauri::command]
pub(crate) async fn voice_available(state: State<'_, super::Connection>) -> Result<bool, ApiError> {
    state.api()?.voice_enabled().await
}

#[tauri::command]
pub(crate) async fn voice_start(
    app: AppHandle,
    voice: State<'_, Voice>,
    state: State<'_, super::Connection>,
) -> Result<(), ApiError> {
    let ticket = voice.1.load(Ordering::Acquire);
    let (api, generation) = state.client()?;
    if !api.voice_enabled().await? {
        return Err(message("Voice input is disabled on this server."));
    }
    tauri::async_runtime::spawn_blocking(move || {
        let voice = app.state::<Voice>();
        let mut active = voice.0.lock().map_err(super::lock_error)?;
        if ticket != voice.1.load(Ordering::Acquire)
            || app.state::<super::Connection>().client()?.1 != generation
        {
            return Err(message("The recording was cancelled."));
        }
        if active.is_some() {
            return Err(message("A recording is already active."));
        }
        #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
        let capture = microphone::Capture::start().map_err(message)?;
        #[cfg(target_os = "android")]
        tauri_plugin_adlamrub_device::call::<()>(&app, "voiceStart", ()).map_err(message)?;
        *active = Some(Recording {
            route: Route {
                api,
                generation,
                ticket,
                request: Arc::new(async_runtime::Mutex::new(())),
                stopped: Arc::new(AtomicBool::new(false)),
            },
            #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
            capture,
        });
        Ok(())
    })
    .await
    .map_err(|_| message("Microphone setup failed."))?
}

#[tauri::command]
pub(crate) async fn voice_preview(app: AppHandle) -> Result<String, ApiError> {
    read_audio(app, false).await
}

#[tauri::command]
pub(crate) async fn voice_finish(app: AppHandle) -> Result<String, ApiError> {
    read_audio(app, true).await
}

async fn read_audio(app: AppHandle, finish: bool) -> Result<String, ApiError> {
    let capture_app = app.clone();
    let (route, wav) = async_runtime::spawn_blocking(move || {
        let voice = capture_app.state::<Voice>();
        let mut active = voice.0.lock().map_err(super::lock_error)?;
        let recording = active
            .as_ref()
            .ok_or_else(|| message("Start a recording first."))?;
        let route = recording.route.clone();
        route.check(&capture_app)?;
        if finish {
            route.stopped.store(true, Ordering::Release);
        }
        #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
        let wav = if finish {
            recording.capture.finish()
        } else {
            recording.capture.snapshot()
        }
        .map_err(message);
        #[cfg(target_os = "android")]
        let wav = android_audio(&capture_app, finish);
        if finish {
            active.take();
        }
        Ok((route, wav?))
    })
    .await
    .map_err(|_| message("The recording could not be finished."))??;
    route.transcribe(&app, wav, finish).await
}

#[cfg(target_os = "android")]
fn android_audio(app: &AppHandle, finish: bool) -> Result<Vec<u8>, ApiError> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let command = if finish {
        "voiceFinish"
    } else {
        "voicePreview"
    };
    let encoded =
        tauri_plugin_adlamrub_device::call::<String>(app, command, ()).map_err(message)?;
    if encoded.len() > adlamrub_contracts::MAX_VOICE_WAV_BYTES.div_ceil(3) * 4 {
        return Err(message("The recording exceeded the audio limit."));
    }
    STANDARD
        .decode(encoded)
        .map_err(|_| message("The recording could not be decoded."))
}

#[tauri::command]
pub(crate) async fn voice_cancel(app: AppHandle) -> Result<(), ApiError> {
    app.state::<Voice>().1.fetch_add(1, Ordering::AcqRel);
    tauri::async_runtime::spawn_blocking(move || {
        let voice = app.state::<Voice>();
        let active = voice.0.lock().map_err(super::lock_error)?.take();
        #[cfg(target_os = "android")]
        if active.is_some() {
            tauri_plugin_adlamrub_device::call::<()>(&app, "voiceCancel", ()).map_err(message)?;
        }
        drop(active);
        Ok(())
    })
    .await
    .map_err(|_| message("The recording could not be cancelled."))?
}
