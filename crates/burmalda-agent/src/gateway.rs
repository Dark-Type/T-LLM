use async_trait::async_trait;
use burmalda_contracts::Problem;
use reqwest::{Client, StatusCode, Url};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    agent::{Completion, Invocation, Message, ModelGateway, ToolSpec, problem},
    transport,
};

pub struct LiteLlmGateway {
    http: Client,
    completions: Url,
    embeddings: Url,
    key: String,
    model: String,
    max_output_tokens: u32,
}

impl LiteLlmGateway {
    pub fn new(
        base: &str,
        key: String,
        model: String,
        max_output_tokens: u32,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let base = transport::endpoint(base)?;
        if base.query().is_some() {
            return Err("the gateway base URL must not include a query".into());
        }
        let mut embeddings = base.clone();
        embeddings
            .path_segments_mut()
            .map_err(|_| "invalid gateway base URL")?
            .pop_if_empty()
            .push("embeddings");
        let mut completions = base;
        completions
            .path_segments_mut()
            .map_err(|_| "invalid gateway base URL")?
            .pop_if_empty()
            .push("chat")
            .push("completions");
        Ok(Self {
            http: transport::client()?,
            completions,
            embeddings,
            key,
            model,
            max_output_tokens,
        })
    }

    async fn request(
        &self,
        invocation: Invocation,
        endpoint: &Url,
        request: Value,
    ) -> Result<Value, Problem> {
        let span = Uuid::new_v4().simple().to_string();
        let traceparent = format!("00-{}-{}-01", invocation.run_id.simple(), &span[..16]);
        let start = std::time::Instant::now();
        let response = self
            .http
            .post(endpoint.clone())
            .bearer_auth(&self.key)
            .header("traceparent", traceparent)
            .json(&request)
            .send()
            .await
            .map_err(|error| match error.is_timeout() {
                true => problem("gateway_timeout", "The model gateway timed out."),
                false => problem(
                    "gateway_unavailable",
                    "The model gateway could not be reached.",
                ),
            })?;
        let status = response.status();
        let gateway_call_id = response
            .headers()
            .get("x-litellm-call-id")
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        if !status.is_success() {
            tracing::warn!(%invocation.run_id, %status, ?gateway_call_id, elapsed_ms = start.elapsed().as_millis() as u64, "gateway request failed");
            let error_body = transport::body_json(response, 16 * 1024).await.ok();
            let error_type = error_body
                .as_ref()
                .and_then(|body| body["error"]["type"].as_str());
            let error = match status {
                _ if error_type == Some("budget_exceeded")
                    || status == StatusCode::PAYMENT_REQUIRED =>
                {
                    problem(
                        "gateway_budget_exceeded",
                        "The model gateway budget was exceeded.",
                    )
                }
                StatusCode::TOO_MANY_REQUESTS => problem(
                    "gateway_rate_limited",
                    "The model gateway rate limit was reached.",
                ),
                _ if status.is_server_error() => {
                    problem("gateway_unavailable", "The model gateway failed.")
                }
                _ => problem(
                    "gateway_rejected",
                    "The model gateway rejected the request.",
                ),
            };
            return Err(error);
        }
        let body = transport::body_json(response, 1024 * 1024)
            .await
            .map_err(|_| {
                problem(
                    "invalid_model_response",
                    "The model gateway returned an invalid response.",
                )
            })?;
        tracing::info!(
            %invocation.run_id,
            ?gateway_call_id,
            model = request["model"].as_str(),
            prompt_tokens = body["usage"]["prompt_tokens"].as_u64(),
            completion_tokens = body["usage"]["completion_tokens"].as_u64(),
            elapsed_ms = start.elapsed().as_millis() as u64,
            "gateway request completed",
        );

        Ok(body)
    }

    pub(crate) async fn embed(
        &self,
        invocation: Invocation,
        model: &str,
        input: &[&str],
    ) -> Result<Vec<Vec<f32>>, Problem> {
        #[derive(Deserialize)]
        struct Entry {
            index: usize,
            embedding: Vec<f32>,
        }
        let mut body = self
            .request(
                invocation,
                &self.embeddings,
                json!({"model": model, "input": input}),
            )
            .await?;
        let invalid = || {
            problem(
                "invalid_model_response",
                "The model gateway returned invalid embeddings.",
            )
        };
        let mut entries: Vec<Entry> =
            serde_json::from_value(body["data"].take()).map_err(|_| invalid())?;
        entries.sort_unstable_by_key(|entry| entry.index);
        if entries.len() != input.len()
            || entries
                .iter()
                .enumerate()
                .any(|(index, entry)| index != entry.index)
        {
            return Err(invalid());
        }
        let dimensions = entries.first().map_or(0, |entry| entry.embedding.len());
        entries
            .into_iter()
            .map(|mut entry| {
                let norm = entry
                    .embedding
                    .iter()
                    .map(|value| f64::from(*value).powi(2))
                    .sum::<f64>()
                    .sqrt();
                if entry.embedding.len() != dimensions || !norm.is_finite() || norm == 0.0 {
                    return Err(invalid());
                }
                for value in &mut entry.embedding {
                    *value = (f64::from(*value) / norm) as f32;
                }
                Ok(entry.embedding)
            })
            .collect()
    }
}

#[derive(Deserialize)]
struct Choice {
    message: Completion,
    finish_reason: String,
}

#[async_trait]
impl ModelGateway for LiteLlmGateway {
    async fn complete(
        &self,
        invocation: Invocation,
        messages: &[Message],
        tools: &[ToolSpec],
    ) -> Result<Completion, Problem> {
        let mut request = json!({
            "model": self.model,
            "messages": messages,
            "stream": false,
            "max_completion_tokens": self.max_output_tokens,
        });
        if !tools.is_empty() {
            request["tools"] = Value::Array(
                tools
                    .iter()
                    .map(|spec| json!({"type": "function", "function": spec}))
                    .collect(),
            );
            request["tool_choice"] = json!("auto");
        }
        let mut body = self.request(invocation, &self.completions, request).await?;
        let choice: Choice = serde_json::from_value(body["choices"][0].take()).map_err(|_| {
            problem(
                "invalid_model_response",
                "The model gateway returned an invalid completion.",
            )
        })?;
        match (
            choice.finish_reason.as_str(),
            choice.message.tool_calls.is_empty(),
        ) {
            ("length", _) => Err(problem(
                "output_limit",
                "The model reached its output token limit.",
            )),
            ("content_filter", _) => Err(problem(
                "model_filtered",
                "The model gateway filtered the response.",
            )),
            ("stop", true) | ("tool_calls", false) => Ok(choice.message),
            _ => Err(problem(
                "invalid_model_response",
                "The model gateway returned an unsupported completion.",
            )),
        }
    }
}
