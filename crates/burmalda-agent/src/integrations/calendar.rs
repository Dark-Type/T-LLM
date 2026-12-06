use std::time::Duration;

use burmalda_contracts::Problem;
use reqwest::{Client, StatusCode, Url};
use serde::Deserialize;
use serde_json::json;
use tokio::{sync::Mutex, time::Instant};

use crate::{agent::problem, transport};

use super::{
    CalendarWindow, ToolResult, field, http_problem, invalid_response, json_response, rate_limited,
    request,
};

pub(super) struct GoogleConfig {
    pub token_url: Url,
    pub calendar_api: Url,
    pub calendar_id: String,
    pub client_id: String,
    pub client_secret: String,
    pub refresh_token: String,
}

pub(super) struct GoogleCalendar {
    client: Client,
    config: GoogleConfig,
    events_url: Url,
    cached_token: Mutex<Option<CachedToken>>,
}

struct CachedToken {
    access_token: String,
    refresh_after: Instant,
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    expires_in: u64,
    token_type: String,
}

impl GoogleCalendar {
    pub(super) fn new(client: Client, config: GoogleConfig) -> Result<Self, &'static str> {
        if config.calendar_id.len() > 320 || matches!(config.calendar_id.as_str(), "." | "..") {
            return Err("invalid Google Calendar ID");
        }
        let mut events_url = config.calendar_api.clone();
        events_url
            .path_segments_mut()
            .map_err(|_| "invalid Google Calendar API base")?
            .pop_if_empty()
            .extend(["calendars", &config.calendar_id, "events"]);
        Ok(Self {
            client,
            config,
            events_url,
            cached_token: Mutex::new(None),
        })
    }

    pub(super) async fn events(&self, window: CalendarWindow) -> ToolResult {
        let start = window.start.to_rfc3339();
        let end = window.end.to_rfc3339();
        let limit = window.limit.to_string();
        let query = [
            ("timeMin", start.as_str()),
            ("timeMax", end.as_str()),
            ("maxResults", limit.as_str()),
            ("singleEvents", "true"),
            ("orderBy", "startTime"),
            (
                "fields",
                "nextPageToken,items(id,summary,location,start,end,htmlLink)",
            ),
        ];
        let send = |token: &str| {
            request(
                self.client
                    .get(self.events_url.clone())
                    .bearer_auth(token)
                    .query(&query),
            )
        };
        let token = self.access_token(None).await?;
        let mut response = send(&token).await?;
        if response.status() == StatusCode::UNAUTHORIZED {
            let refreshed = self.access_token(Some(&token)).await?;
            response = send(&refreshed).await?;
        }
        if response.status() == StatusCode::FORBIDDEN {
            let payload = transport::body_json(response, 16 * 1024).await.ok();
            let throttled = payload
                .as_ref()
                .and_then(|data| data["error"]["errors"].as_array())
                .is_some_and(|errors| {
                    errors.iter().any(|error| {
                        matches!(
                            error["reason"].as_str(),
                            Some("rateLimitExceeded" | "userRateLimitExceeded" | "quotaExceeded")
                        )
                    })
                });
            return Err(if throttled {
                rate_limited()
            } else {
                http_problem(StatusCode::FORBIDDEN)
            });
        }
        let data = json_response(response).await?;
        if !data.is_object() {
            return Err(invalid_response());
        }
        let items = data
            .get("items")
            .map(|items| items.as_array().ok_or_else(invalid_response))
            .transpose()?;
        let events: Vec<_> = items
            .into_iter()
            .flatten()
            .take(window.limit)
            .map(|event| {
                let all_day = event["start"]["date"].is_string();
                let date_field = if all_day { "date" } else { "dateTime" };
                json!({
                    "id":field(event, "id", 160),
                    "summary":field(event, "summary", 250),
                    "location":field(event, "location", 250),
                    "start":field(&event["start"], date_field, 64),
                    "end":field(&event["end"], date_field, 64),
                    "all_day":all_day,
                    "url":field(event, "htmlLink", 640),
                })
            })
            .collect();
        Ok(
            json!({"events":events,"truncated":data["nextPageToken"].is_string()
            || items.is_some_and(|items| items.len() > window.limit)}),
        )
    }

    async fn access_token(&self, rejected: Option<&str>) -> Result<String, Problem> {
        let mut cache = self.cached_token.lock().await;
        if let Some(token) = &*cache
            && token.refresh_after > Instant::now()
            && rejected != Some(token.access_token.as_str())
        {
            return Ok(token.access_token.clone());
        }
        let response = request(self.client.post(self.config.token_url.clone()).form(&[
            ("grant_type", "refresh_token"),
            ("client_id", &self.config.client_id),
            ("client_secret", &self.config.client_secret),
            ("refresh_token", &self.config.refresh_token),
        ]))
        .await?;
        let status = response.status();
        if status == StatusCode::BAD_REQUEST || status == StatusCode::UNAUTHORIZED {
            *cache = None;
            return Err(problem(
                "calendar_oauth_failed",
                "Google Calendar authorization needs to be refreshed by the owner.",
            ));
        }
        let token: TokenResponse = serde_json::from_value(json_response(response).await?)
            .map_err(|_| invalid_response())?;
        if token.access_token.is_empty()
            || !token.token_type.eq_ignore_ascii_case("bearer")
            || token.expires_in == 0
        {
            return Err(invalid_response());
        }
        let refresh_after =
            Instant::now() + Duration::from_secs(token.expires_in.saturating_sub(30).min(86_400));
        let value = token.access_token.clone();
        *cache = Some(CachedToken {
            access_token: token.access_token,
            refresh_after,
        });
        Ok(value)
    }
}
