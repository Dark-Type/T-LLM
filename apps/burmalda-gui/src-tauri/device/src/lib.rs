use serde::{Serialize, de::DeserializeOwned};
use tauri::{
    AppHandle, Manager, Runtime,
    plugin::{Builder, PluginHandle, TauriPlugin},
};

pub fn init<R: Runtime>() -> TauriPlugin<R> {
    Builder::new("burmalda-device")
        .setup(|app, api| {
            app.manage(api.register_android_plugin("com.burmalda.device", "DevicePlugin")?);
            Ok(())
        })
        .build()
}

pub fn call<T: DeserializeOwned>(
    app: &AppHandle,
    method: &str,
    payload: impl Serialize,
) -> Result<T, String> {
    app.state::<PluginHandle<tauri::Wry>>()
        .run_mobile_plugin(method, payload)
        .map_err(|error| error.to_string())
}
