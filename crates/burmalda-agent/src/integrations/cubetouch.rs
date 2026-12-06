use burmalda_contracts::ApprovalAction;
use reqwest::{Client, Url, header::HeaderValue};
use serde_json::json;

use super::{ConfigError, ToolResult, optional, secure_url};
use crate::agent::problem;

const PRESS_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(27);

pub(super) struct CubeTouch {
    client: Client,
    endpoint: Url,
    bridge_origin: String,
    authorization: HeaderValue,
    entity: String,
    label: String,
}

impl CubeTouch {
    pub(super) fn from_env(client: Client) -> Result<Option<Self>, ConfigError> {
        let origin = optional("BURMALDA_CUBETOUCH_BRIDGE_ORIGIN")?;
        let token = optional("BURMALDA_CUBETOUCH_BRIDGE_TOKEN")?;
        let entity = optional("BURMALDA_CUBETOUCH_ENTITY")?;
        let (origin, token, entity) = match (origin, token, entity) {
            (None, None, None) => return Ok(None),
            (Some(origin), Some(token), Some(entity)) => (origin, token, entity),
            _ => return Err("Configure the CubeTouch origin, token, and entity together".into()),
        };
        let mut endpoint = secure_url(&origin)?;
        if endpoint.path() != "/" || endpoint.query().is_some() {
            return Err("The CubeTouch bridge URL must be an origin".into());
        }
        if entity.strip_prefix("button.").is_none_or(|name| {
            name.is_empty()
                || name.len() > 100
                || !name
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        }) {
            return Err("The CubeTouch entity must be one Home Assistant button entity".into());
        }
        let mut authorization = HeaderValue::from_str(&format!("Bearer {token}"))?;
        authorization.set_sensitive(true);
        let label = optional("BURMALDA_CUBETOUCH_LABEL")?.unwrap_or_else(|| "CubeTouch".into());
        if label.len() > 100 || label.chars().any(char::is_control) {
            return Err(
                "The CubeTouch label must be at most 100 bytes without control characters".into(),
            );
        }
        let bridge_origin = endpoint.origin().ascii_serialization();
        endpoint.set_path("/api/services/button/press");
        Ok(Some(Self {
            client,
            endpoint,
            bridge_origin,
            authorization,
            entity,
            label,
        }))
    }

    pub(super) fn preview(&self) -> ApprovalAction {
        ApprovalAction::CubeTouchPress {
            device_label: self.label.clone(),
            bridge_origin: self.bridge_origin.clone(),
            entity_id: self.entity.clone(),
        }
    }

    pub(super) async fn press(&self) -> ToolResult {
        let response = self
            .client
            .post(self.endpoint.clone())
            .header(reqwest::header::AUTHORIZATION, self.authorization.clone())
            .timeout(PRESS_TIMEOUT)
            .json(&json!({"entity_id": self.entity}))
            .send()
            .await;
        if let Ok(response) = response {
            let code = response.status();
            let report = crate::transport::body_json(response, 1024).await.ok();
            let status = report.as_ref().and_then(|body| body["status"].as_str());
            if code == reqwest::StatusCode::OK {
                if let (Some("acknowledged"), Some(body)) = (status, report.as_ref()) {
                    return Ok(
                        json!({"status": "device_acknowledged", "device": self.label,
                        "reported_trigger_state": body["trigger_reported_after"].as_bool(),
                        "requested_trigger_reported": body["requested_trigger_reported"].as_bool(),
                        "physical_movement_verified": false}),
                    );
                }
                return Ok(
                    json!({"status": "bridge_accepted", "device": self.label, "physical_movement_verified": false}),
                );
            }
            if code == reqwest::StatusCode::CONFLICT && status == Some("push_mode_required") {
                return Err(problem(
                    "cubetouch_push_mode_required",
                    "The Fingerbot is outside push mode. No press was sent.",
                ));
            }
        }
        Err(problem(
            "cubetouch_unconfirmed",
            "The bridge did not confirm acceptance. Check the physical device before approving another press.",
        ))
    }
}
