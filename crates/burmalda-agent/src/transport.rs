use std::time::Duration;

use reqwest::{Client, Response, Url};
use serde_json::Value;

pub(crate) fn client() -> Result<Client, reqwest::Error> {
    Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(60))
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .build()
}

pub(crate) fn endpoint(url: &str) -> Result<Url, &'static str> {
    Url::parse(url)
        .ok()
        .filter(|url| {
            matches!(url.scheme(), "http" | "https")
                && url.host().is_some()
                && url.username().is_empty()
                && url.password().is_none()
                && url.fragment().is_none()
        })
        .ok_or("expected an HTTP(S) endpoint URL without user information or a fragment")
}

pub(crate) async fn body_json(response: Response, limit: usize) -> Result<Value, ()> {
    serde_json::from_slice(&body_bytes(response, limit).await?).map_err(|_| ())
}

pub(crate) async fn body_bytes(mut response: Response, limit: usize) -> Result<Vec<u8>, ()> {
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| ())? {
        if chunk.len() > limit - data.len() {
            return Err(());
        }
        data.extend_from_slice(&chunk);
    }
    Ok(data)
}
