use std::{env, error::Error, sync::Arc};

use burmalda_agent::{
    agent::{Agent, ContextLimits},
    gateway::LiteLlmGateway,
    http,
    mcp::McpConnector,
    store::Store,
    worker,
};
use tokio::{net::TcpListener, sync::Notify};

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error + Send + Sync>> {
    tracing_subscriber::fmt()
        .json()
        .with_writer(std::io::stderr)
        .init();
    let token: Arc<str> = required("BURMALDA_API_TOKEN")?.into();
    if token.len() < 32 || !token.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Err("BURMALDA_API_TOKEN must be at least 32 visible ASCII characters".into());
    }
    let gateway = LiteLlmGateway::new(
        &required("BURMALDA_GATEWAY_URL")?,
        required("BURMALDA_GATEWAY_KEY")?,
        required("BURMALDA_MODEL")?,
        positive("BURMALDA_MAX_OUTPUT_TOKENS", 2048)?,
    )
    .map_err(|error| error.to_string())?;
    let mut limits = ContextLimits::default();
    limits.prompt_bytes = positive("BURMALDA_PROMPT_BYTES", limits.prompt_bytes)?;
    let connectors = env_or("BURMALDA_MCP_SERVERS", "[]")?;
    let connector = McpConnector::new(
        serde_json::from_str(&connectors)
            .map_err(|_| "BURMALDA_MCP_SERVERS must be an array of MCP server settings")?,
    )
    .map_err(|error| error.to_string())?;
    let listener = TcpListener::bind(env_or("BURMALDA_BIND", "127.0.0.1:8080")?).await?;
    let store = Store::open(env_or("BURMALDA_DB", "burmalda.sqlite3")?)?;
    let wake = Arc::new(Notify::new());
    let agent = Agent::new(Arc::new(gateway), limits);
    tracing::info!(address = %listener.local_addr()?, "бурмалда API listening");
    let server = axum::serve(listener, http::router(store.clone(), token, wake.clone()))
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        });
    tokio::select! {
        result = server => result?,
        result = worker::work(&store, &agent, &connector, &wake) => result?,
    }
    Ok(())
}

fn required(name: &str) -> Result<String, Box<dyn Error + Send + Sync>> {
    let value = env::var(name).map_err(|_| format!("set {name}"))?;
    if value.trim().is_empty() {
        return Err(format!("set {name}").into());
    }
    Ok(value)
}

fn env_or(name: &str, default: &str) -> Result<String, Box<dyn Error + Send + Sync>> {
    match env::var(name) {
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
