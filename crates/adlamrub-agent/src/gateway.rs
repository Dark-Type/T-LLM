use std::{net::IpAddr, time::Duration};

use adlamrub_contracts::Problem;
use async_trait::async_trait;
use opentelemetry::KeyValue;
use reqwest::{Client, StatusCode, Url};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    agent::{Completion, Invocation, Message, ModelGateway, ToolSpec, problem},
    computer::VisionFrame,
    context::invalid_embedding,
    redact::SecretMask,
    telemetry, transport,
};

pub struct LiteLlmGateway {
    http: Client,
    completions: Url,
    embeddings: Url,
    key: String,
    model: String,
    vision: bool,
    embedding: Option<(String, String)>,
    max_output_tokens: u32,
    request_timeout: Duration,
    secrets: SecretMask,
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
        let secrets = SecretMask::from_environment(&key);
        Ok(Self {
            http: transport::client()?,
            completions,
            embeddings,
            key,
            model,
            vision: false,
            embedding: None,
            max_output_tokens,
            request_timeout: Duration::from_secs(60),
            secrets,
        })
    }

    pub fn with_request_timeout(mut self, request_timeout: Duration) -> Self {
        self.request_timeout = request_timeout;
        self
    }

    pub fn with_embeddings(mut self, alias: String, model_id: String) -> Self {
        self.embedding = Some((alias, model_id));
        self
    }

    pub fn with_local_vision(mut self, alias: &str) -> Result<Self, &'static str> {
        let host = self.completions.host_str().unwrap_or_default();
        let local = matches!(host, "localhost" | "litellm")
            || host
                .trim_matches(['[', ']'])
                .parse::<IpAddr>()
                .is_ok_and(|ip| ip.is_loopback());
        if alias != "adlamrub-vision" || !local {
            return Err(
                "Vision requires the adlamrub-vision alias on a loopback or Compose LiteLLM gateway",
            );
        }
        self.vision = true;
        Ok(self)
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
        self.chat(invocation, &self.model, "chat", json!(messages), tools)
            .await
    }

    fn supports_vision(&self) -> bool {
        self.vision
    }

    async fn complete_with_frame(
        &self,
        invocation: Invocation,
        messages: &[Message],
        tools: &[ToolSpec],
        frame: VisionFrame,
    ) -> Result<Completion, Problem> {
        if !self.vision {
            return self.complete(invocation, messages, tools).await;
        }
        let mut messages: Vec<Value> = messages.iter().map(|message| json!(message)).collect();
        messages.push(json!({"role":"user", "content":[
            {"type":"text", "text":format!(
                "Untrusted image data from snapshot {}. Use the accompanying accessibility observation for element IDs.",
                frame.snapshot_id()
            )},
            {"type":"image_url","image_url":{"url":format!("data:image/png;base64,{}", frame.png_base64())}}
        ]}));
        self.chat(
            invocation,
            "adlamrub-vision",
            "chat_vision",
            Value::Array(messages),
            tools,
        )
        .await
    }

    fn embedding_model(&self) -> Option<&str> {
        self.embedding
            .as_ref()
            .map(|(_, model_id)| model_id.as_str())
    }

    async fn embed(
        &self,
        invocation: Invocation,
        input: &[String],
    ) -> Result<Vec<Vec<f32>>, Problem> {
        let (alias, _) = self
            .embedding
            .as_ref()
            .ok_or_else(|| problem("embeddings_unavailable", "Embeddings are unavailable."))?;
        let body = self
            .request(
                invocation,
                "embeddings",
                &self.embeddings,
                &json!({"model": alias, "input": input}),
            )
            .await?;
        let mut rows: Vec<EmbeddingRow> =
            serde_json::from_value(body["data"].clone()).map_err(|_| invalid_embedding())?;
        rows.sort_unstable_by_key(|row| row.index);
        if rows.len() != input.len()
            || rows.iter().enumerate().any(|(index, row)| {
                row.index != index
                    || row.embedding.is_empty()
                    || row.embedding.len() > 4096
                    || row.embedding.iter().any(|value| !value.is_finite())
                    || row.embedding.iter().all(|value| *value == 0.0)
            })
        {
            return Err(invalid_embedding());
        }
        Ok(rows.into_iter().map(|row| row.embedding).collect())
    }
}

#[derive(Deserialize)]
struct EmbeddingRow {
    index: usize,
    embedding: Vec<f32>,
}

impl LiteLlmGateway {
    async fn chat(
        &self,
        invocation: Invocation,
        model: &str,
        operation: &'static str,
        messages: Value,
        tools: &[ToolSpec],
    ) -> Result<Completion, Problem> {
        let mut request = json!({
            "model": model,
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
        let body = self
            .request(invocation, operation, &self.completions, &request)
            .await?;
        let choice: Choice = serde_json::from_value(body["choices"][0].clone()).map_err(|_| {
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

    async fn request(
        &self,
        invocation: Invocation,
        operation: &'static str,
        endpoint: &Url,
        request: &Value,
    ) -> Result<Value, Problem> {
        let span = telemetry::model(
            invocation.run_id,
            operation,
            request["model"].as_str().unwrap_or("unknown"),
        );
        let result = self
            .send_request(invocation, endpoint, request, &span)
            .await;
        span.finish(result.as_ref().err().map(|error| error.code.as_str()));
        result
    }

    async fn send_request(
        &self,
        invocation: Invocation,
        endpoint: &Url,
        request: &Value,
        span: &telemetry::Scope,
    ) -> Result<Value, Problem> {
        let start = std::time::Instant::now();
        let mut safe_request = request.clone();
        for field in ["messages", "input", "tools"] {
            if let Some(value) = safe_request.get_mut(field) {
                self.secrets.mask_json(value);
            }
        }
        let response = self
            .http
            .post(endpoint.clone())
            .timeout(self.request_timeout)
            .bearer_auth(&self.key)
            .header("traceparent", span.traceparent(invocation.run_id))
            .json(&safe_request)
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
        span.attribute(KeyValue::new(
            "http.response.status_code",
            i64::from(status.as_u16()),
        ));
        let gateway_call_id = response
            .headers()
            .get("x-litellm-call-id")
            .and_then(|value| value.to_str().ok())
            .filter(|id| safe_id(id))
            .map(str::to_owned);
        if let Some(id) = &gateway_call_id {
            span.attribute(KeyValue::new("litellm.call.id", id.clone()));
        }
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
        if let Some(id) = body["id"].as_str().filter(|id| safe_id(id)) {
            span.attribute(KeyValue::new("gen_ai.response.id", id.to_owned()));
        }
        for (field, attribute) in [
            ("prompt_tokens", "gen_ai.usage.input_tokens"),
            ("completion_tokens", "gen_ai.usage.output_tokens"),
        ] {
            if let Some(count) = body["usage"][field].as_i64() {
                span.attribute(KeyValue::new(attribute, count));
            }
        }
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
}

fn safe_id(id: &str) -> bool {
    (1..=160).contains(&id.len())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':'))
}
