use adlamrub_contracts::{ApprovalAction, LightState};
use reqwest::{Client, Url, header::HeaderValue};
use serde_json::json;

use super::{ConfigError, REQUEST_TIMEOUT, ToolResult, optional, secure_url};
use crate::agent::problem;

pub(super) struct Light {
    client: Client,
    origin: Url,
    authorization: HeaderValue,
    entity: String,
    label: String,
}

impl Light {
    pub(super) fn from_env(client: Client) -> Result<Option<Self>, ConfigError> {
        let origin = optional("ADLAMRUB_LIGHT_BRIDGE_ORIGIN")?;
        let token = optional("ADLAMRUB_LIGHT_BRIDGE_TOKEN")?;
        let entity = optional("ADLAMRUB_LIGHT_ENTITY")?;
        let (origin, token, entity) = match (origin, token, entity) {
            (None, None, None) => return Ok(None),
            (Some(origin), Some(token), Some(entity)) => (origin, token, entity),
            _ => {
                return Err("Configure the light bridge origin, token, and entity together".into());
            }
        };
        let origin = secure_url(&origin)?;
        if origin.path() != "/" || origin.query().is_some() {
            return Err("The light bridge URL must be an origin".into());
        }
        if entity.strip_prefix("light.").is_none_or(|name| {
            name.is_empty()
                || name.len() > 100
                || !name
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        }) {
            return Err("Configure exactly one Home Assistant light entity".into());
        }
        let label =
            optional("ADLAMRUB_LIGHT_LABEL")?.unwrap_or_else(|| "Home Assistant light".into());
        if label.len() > 100 || label.chars().any(char::is_control) {
            return Err(
                "The light label must be at most 100 bytes without control characters".into(),
            );
        }
        let mut authorization = HeaderValue::from_str(&format!("Bearer {token}"))?;
        authorization.set_sensitive(true);
        Ok(Some(Self {
            client,
            origin,
            authorization,
            entity,
            label,
        }))
    }

    pub(super) fn preview(&self, state: LightState) -> ApprovalAction {
        ApprovalAction::LightSet {
            device_label: self.label.clone(),
            bridge_origin: self.origin.origin().ascii_serialization(),
            entity_id: self.entity.clone(),
            state,
        }
    }

    pub(super) async fn set(&self, state: LightState) -> ToolResult {
        let mut endpoint = self.origin.clone();
        endpoint.set_path(match state {
            LightState::On => "/api/services/light/turn_on",
            LightState::Off => "/api/services/light/turn_off",
        });
        let accepted = self
            .client
            .post(endpoint)
            .header(reqwest::header::AUTHORIZATION, self.authorization.clone())
            .timeout(REQUEST_TIMEOUT)
            .json(&json!({"entity_id": self.entity}))
            .send()
            .await
            .is_ok_and(|response| response.status().is_success());
        if !accepted {
            return Err(problem(
                "light_unconfirmed",
                "The light bridge did not confirm the request.",
            ));
        }
        Ok(json!({"status": "bridge_accepted", "device": self.label, "requested_state": state}))
    }
}
