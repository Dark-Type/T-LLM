use std::{env, error::Error, sync::Arc, time::Duration};

use adlamrub_agent::{
    agent::{Agent, ContextLimits, ExecutionLimits},
    computer::FakeAdapter,
    gateway::LiteLlmGateway,
    http,
    integrations::{IntegratedTools, Integrations},
    mcp::{McpConfig, McpConnector},
    store::Store,
    telemetry, worker,
};
use tokio::{net::TcpListener, sync::Notify};

fn main() -> Result<(), Box<dyn Error + Send + Sync>> {
    tracing_subscriber::fmt()
        .json()
        .with_writer(std::io::stderr)
        .init();
    let telemetry = telemetry::install()?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(serve());
    if let Some(provider) = telemetry
        && let Err(error) = provider.shutdown_with_timeout(Duration::from_secs(5))
    {
        tracing::warn!(%error, "trace export shutdown did not finish");
    }
    result
}

async fn serve() -> Result<(), Box<dyn Error + Send + Sync>> {
    let token: Arc<str> = required("ADLAMRUB_API_TOKEN")?.into();
    if token.len() < 32 || !token.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Err("ADLAMRUB_API_TOKEN must be at least 32 visible ASCII characters".into());
    }
    let mut gateway = LiteLlmGateway::new(
        &required("ADLAMRUB_GATEWAY_URL")?,
        required("ADLAMRUB_GATEWAY_KEY")?,
        required("ADLAMRUB_MODEL")?,
        positive("ADLAMRUB_MAX_OUTPUT_TOKENS", 2048)?,
    )
    .map_err(|error| error.to_string())?
    .with_request_timeout(Duration::from_secs(positive(
        "ADLAMRUB_GATEWAY_TIMEOUT_SECONDS",
        60,
    )?));
    let legacy_embedding = env_or("ADLAMRUB_EMBEDDING_MODEL", "")?;
    let embedding_alias = env_or("ADLAMRUB_EMBEDDING_ALIAS", &legacy_embedding)?;
    if !embedding_alias.is_empty() {
        let model_id = if legacy_embedding.is_empty() {
            required("ADLAMRUB_EMBEDDING_MODEL_ID")?
        } else {
            env_or("ADLAMRUB_EMBEDDING_MODEL_ID", &legacy_embedding)?
        };
        gateway = gateway.with_embeddings(embedding_alias, model_id);
    }
    let vision_alias = env_or("ADLAMRUB_VISION_ALIAS", "")?;
    if !vision_alias.is_empty() {
        gateway = gateway.with_local_vision(&vision_alias)?;
    }
    let voice = if env_or("ADLAMRUB_VOICE_ENABLED", "false")?.parse()? {
        Some(Arc::new(adlamrub_agent::voice::VoiceGateway::new(
            &required("ADLAMRUB_GATEWAY_URL")?,
            required("ADLAMRUB_GATEWAY_KEY")?,
        )?))
    } else {
        None
    };
    let mut limits = ContextLimits::default();
    limits.prompt_bytes = positive("ADLAMRUB_PROMPT_BYTES", limits.prompt_bytes)?;
    let defaults = ExecutionLimits::default();
    let execution_limits = ExecutionLimits {
        tool_timeout: Duration::from_secs(positive(
            "ADLAMRUB_TOOL_TIMEOUT_SECONDS",
            defaults.tool_timeout.as_secs(),
        )?),
        run_timeout: Duration::from_secs(positive(
            "ADLAMRUB_RUN_TIMEOUT_SECONDS",
            defaults.run_timeout.as_secs(),
        )?),
    };
    let mut connectors: Vec<McpConfig> =
        serde_json::from_str(&env_or("ADLAMRUB_MCP_SERVERS", "[]")?)
            .map_err(|_| "ADLAMRUB_MCP_SERVERS must be an array of MCP server settings")?;
    let workspace_url = env_or("ADLAMRUB_SANDBOX_MCP_URL", "")?;
    let fixed_workspace = !workspace_url.is_empty();
    if fixed_workspace {
        connectors.push(McpConfig::workspace(
            workspace_url,
            required("ADLAMRUB_SANDBOX_TOKEN")?,
        ));
    }
    let connector = McpConnector::new(connectors).map_err(|error| error.to_string())?;
    let listener = TcpListener::bind(env_or("ADLAMRUB_BIND", "127.0.0.1:8080")?).await?;
    let mut store = Store::open(env_or("ADLAMRUB_DB", "adlamrub.sqlite3")?)?;
    let simulated = env_or("ADLAMRUB_COMPUTER_FIXTURE", "false")?;
    let mac_socket = env_or("ADLAMRUB_MAC_CONTROL_SOCKET", "")?;
    let desktop = env_or("ADLAMRUB_DESKTOP_COMPANION", "")?;
    if !desktop.is_empty() {
        if simulated != "false"
            || !mac_socket.is_empty()
            || !listener.local_addr()?.ip().is_loopback()
        {
            return Err("The desktop companion requires a loopback API and exclusive computer adapter configuration".into());
        }
        #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
        {
            let command: Vec<String> = serde_json::from_str(&desktop)
                .map_err(|_| "ADLAMRUB_DESKTOP_COMPANION must be a JSON array")?;
            store = store.with_computer_adapter(Arc::new(
                adlamrub_agent::computer::desktop::DesktopAdapter::start(&command)?,
            ));
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
        return Err("ADLAMRUB_DESKTOP_COMPANION requires a native desktop backend".into());
    }
    if !mac_socket.is_empty() {
        if simulated != "false" || !listener.local_addr()?.ip().is_loopback() {
            return Err(
                "macOS computer control requires a loopback API and the simulated adapter disabled"
                    .into(),
            );
        }
        #[cfg(target_os = "macos")]
        {
            store = store.with_computer_adapter(Arc::new(
                adlamrub_agent::computer::macos::MacAdapter::new(mac_socket)?,
            ));
        }
        #[cfg(not(target_os = "macos"))]
        return Err("ADLAMRUB_MAC_CONTROL_SOCKET requires a native macOS backend".into());
    }
    match simulated.as_str() {
        "true" => store = store.with_computer_adapter(Arc::new(FakeAdapter::default())),
        "false" => {}
        _ => return Err("ADLAMRUB_COMPUTER_FIXTURE must be true or false".into()),
    }
    let integrations = Arc::new(Integrations::from_env(store.clone())?);
    let tools: Box<dyn adlamrub_agent::agent::ToolProvider> =
        Box::new(IntegratedTools::new(connector, integrations.clone()));
    let local_image = env_or("ADLAMRUB_LOCAL_WORKSPACE_IMAGE", "")?;
    let native_workspace = env_or("ADLAMRUB_WORKSPACE_ROOT", "")?;
    let linux_shell_image = env_or("ADLAMRUB_LINUX_SHELL_IMAGE", "")?;
    let windows_shell_image = env_or("ADLAMRUB_WINDOWS_SHELL_IMAGE", "")?;
    let windows_docker_endpoint = env_or("ADLAMRUB_WINDOWS_DOCKER_ENDPOINT", "")?;
    if !native_workspace.is_empty() && (fixed_workspace || !local_image.is_empty()) {
        return Err("Configure one workspace provider at a time.".into());
    }
    let tools = if local_image.is_empty() {
        tools
    } else {
        if fixed_workspace || !listener.local_addr()?.ip().is_loopback() {
            return Err(
                "Local folder approval requires a loopback backend and no fixed workspace.".into(),
            );
        }
        #[cfg(unix)]
        {
            Box::new(
                adlamrub_agent::local_workspace::LocalWorkspace::new(
                    tools,
                    &local_image,
                    required("ADLAMRUB_SANDBOX_UID")?.parse()?,
                    required("ADLAMRUB_SANDBOX_GID")?.parse()?,
                )
                .await?,
            )
        }
        #[cfg(not(unix))]
        return Err("Local folder approval requires a Unix backend.".into());
    };
    let tools: Box<dyn adlamrub_agent::agent::ToolProvider> = if native_workspace.is_empty()
        && linux_shell_image.is_empty()
        && windows_shell_image.is_empty()
    {
        tools
    } else {
        if !listener.local_addr()?.ip().is_loopback() {
            return Err("Native workspace and shell tools require a loopback backend.".into());
        }
        Box::new(
            adlamrub_agent::native_workspace::NativeTools::new(
                tools,
                (!native_workspace.is_empty()).then(|| std::path::Path::new(&native_workspace)),
                (!linux_shell_image.is_empty()).then_some(&linux_shell_image),
                (!windows_shell_image.is_empty()).then_some(&windows_shell_image),
                (!windows_docker_endpoint.is_empty()).then_some(&windows_docker_endpoint),
            )
            .await?,
        )
    };
    let local_ble = env_or("ADLAMRUB_LOCAL_BLE_DRIVER", "")?;
    let tools: Box<dyn adlamrub_agent::agent::ToolProvider> = if local_ble.is_empty() {
        tools
    } else {
        if !listener.local_addr()?.ip().is_loopback() {
            return Err("The local Bluetooth companion requires a loopback backend.".into());
        }
        Box::new(adlamrub_agent::local_ble::LocalBle::new(
            tools,
            local_ble.into(),
            integrations.cubetouch_enabled(),
        )?)
    };
    let wake = Arc::new(Notify::new());
    let agent = Agent::new(Arc::new(gateway), limits).with_execution_limits(execution_limits);
    tracing::info!(address = %listener.local_addr()?, "adlamrub API listening");
    let server = axum::serve(
        listener,
        http::router_with_integrations(
            store.clone(),
            token,
            wake.clone(),
            voice,
            integrations.cubetouch_enabled(),
        ),
    )
    .with_graceful_shutdown(async {
        let _ = tokio::signal::ctrl_c().await;
    });
    tokio::select! {
        result = server => result?,
        result = worker::work(&store, &agent, tools.as_ref(), &wake) => result?,
        result = integrations.run_scheduler() => result?,
    }
    Ok(())
}

fn required(name: &str) -> Result<String, Box<dyn Error + Send + Sync>> {
    let value = adlamrub_contracts::config_var(name).map_err(|_| format!("set {name}"))?;
    if value.trim().is_empty() {
        return Err(format!("set {name}").into());
    }
    Ok(value)
}

fn env_or(name: &str, default: &str) -> Result<String, Box<dyn Error + Send + Sync>> {
    match adlamrub_contracts::config_var(name) {
        Ok(value) => Ok(value),
        Err(env::VarError::NotPresent) => Ok(default.into()),
        Err(error) => Err(error.into()),
    }
}

fn positive<T>(name: &str, default: T) -> Result<T, Box<dyn Error + Send + Sync>>
where
    T: std::str::FromStr + PartialOrd + From<u8> + std::fmt::Display,
{
    let value = env_or(name, &default.to_string())?
        .parse::<T>()
        .ok()
        .filter(|value| *value > 0.into())
        .ok_or_else(|| format!("{name} must be a positive integer"))?;
    Ok(value)
}
