//! Shared client for adlamrub's versioned owner API.
use std::{collections::HashSet, fmt, net::IpAddr, time::Duration};

use adlamrub_contracts::{
    Approval, ApprovalDecision, CONTROL_TOKEN_HEADER, Channel, ClientFileClaim, ClientFileReport,
    ClientPressClaim, ClientPressReport, ComputerRun, ControlSession, ControlTarget,
    CreateClientPressRun, CreateComputerRun, CreateRun, CreateSession, DecideApproval,
    ErrorResponse, LocalBleDevice, Page, Run, Session, TOOL_ACCESS_HEADER, ToolAccess,
    Transcription,
};
use reqwest::{Client, Method, RequestBuilder, Url, redirect};
use serde::{Serialize, de::DeserializeOwned};
use uuid::Uuid;

#[derive(Debug, Serialize)]
pub struct ApiError {
    pub message: String,
    pub retryable: bool,
}

impl ApiError {
    pub fn new(message: impl Into<String>, retryable: bool) -> Self {
        Self {
            message: message.into(),
            retryable,
        }
    }
}

impl fmt::Display for ApiError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(&self.message)
    }
}

impl std::error::Error for ApiError {}

#[derive(Clone)]
pub struct Api {
    server: Url,
    authorization: reqwest::header::HeaderValue,
    http: Client,
}

impl Api {
    pub async fn cubetouch_enabled(&self) -> Result<bool, ApiError> {
        self.fetch(self.request(Method::GET, "integrations/cubetouch"))
            .await
    }

    pub async fn voice_enabled(&self) -> Result<bool, ApiError> {
        self.fetch(self.request(Method::GET, "audio/transcriptions"))
            .await
    }

    pub async fn transcribe(&self, wav: Vec<u8>) -> Result<Transcription, ApiError> {
        self.fetch(
            self.request(Method::POST, "audio/transcriptions")
                .header(reqwest::header::CONTENT_TYPE, "audio/wav")
                .timeout(Duration::from_secs(28))
                .body(wav),
        )
        .await
    }

    pub fn connect(server: &str, token: &str, allow_private_http: bool) -> Result<Self, ApiError> {
        let server = Url::parse(server.trim())
            .map_err(|_| ApiError::new("Enter a valid server origin.", false))?;
        if !server.username().is_empty()
            || server.password().is_some()
            || !matches!(server.path(), "" | "/")
            || server.query().is_some()
            || server.fragment().is_some()
            || server.host().is_none()
        {
            return Err(ApiError::new(
                "Enter the server origin without a path or credentials.",
                false,
            ));
        }
        let host = server.host_str().expect("validated server host");
        let ip = host.trim_matches(['[', ']']).parse::<IpAddr>().ok();
        let loopback = host == "localhost" || ip.is_some_and(|ip| ip.is_loopback());
        let private = host == "agent"
            || match ip {
                Some(IpAddr::V4(ip)) => ip.is_private(),
                Some(IpAddr::V6(ip)) => ip.is_unique_local(),
                None => false,
            };
        if server.scheme() != "https"
            && !(server.scheme() == "http" && (loopback || (allow_private_http && private)))
        {
            return Err(ApiError::new(
                "Use HTTPS, loopback HTTP, or an explicitly allowed private HTTP origin.",
                false,
            ));
        }
        if token.len() < 32 || !token.bytes().all(|byte| byte.is_ascii_graphic()) {
            return Err(ApiError::new("Enter a valid owner token.", false));
        }
        let mut authorization = reqwest::header::HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(|_| ApiError::new("Enter a valid owner token.", false))?;
        authorization.set_sensitive(true);
        let http = Client::builder()
            .redirect(redirect::Policy::none())
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(15));
        let http = if server.scheme() == "http" {
            http.no_proxy()
        } else {
            http
        };
        let http = http
            .build()
            .map_err(|_| ApiError::new("Could not initialize the HTTP client.", false))?;
        Ok(Self {
            server,
            authorization,
            http,
        })
    }

    pub async fn sessions(&self) -> Result<Vec<Session>, ApiError> {
        self.pages("sessions").await
    }

    pub async fn session(&self, id: Uuid) -> Result<Session, ApiError> {
        self.fetch(self.request(Method::GET, &format!("sessions/{id}")))
            .await
    }

    pub async fn history(&self, session: Uuid) -> Result<Vec<Run>, ApiError> {
        self.pages(&format!("sessions/{session}/runs")).await
    }

    pub async fn create_session(&self, title: String, key: &str) -> Result<Session, ApiError> {
        self.mutate(
            "sessions",
            &CreateSession { title },
            key,
            ToolAccess::default(),
            None,
        )
        .await
    }

    pub async fn submit(
        &self,
        session: Uuid,
        input: String,
        channel: Channel,
        key: &str,
    ) -> Result<Run, ApiError> {
        self.submit_with_access(session, input, channel, key, ToolAccess::default())
            .await
    }

    pub async fn submit_with_access(
        &self,
        session: Uuid,
        input: String,
        channel: Channel,
        key: &str,
        access: ToolAccess,
    ) -> Result<Run, ApiError> {
        self.mutate(
            &format!("sessions/{session}/runs"),
            &CreateRun { input, channel },
            key,
            access,
            None,
        )
        .await
    }

    pub async fn submit_client_press(
        &self,
        session: Uuid,
        input: String,
        device: LocalBleDevice,
        key: &str,
    ) -> Result<Run, ApiError> {
        self.mutate(
            &format!("sessions/{session}/client-press-runs"),
            &CreateClientPressRun { input, device },
            key,
            ToolAccess::default(),
            None,
        )
        .await
    }

    pub async fn control_targets(&self) -> Result<Vec<ControlTarget>, ApiError> {
        self.fetch(self.request(Method::GET, "control/targets"))
            .await
    }

    pub async fn submit_computer(
        &self,
        session: Uuid,
        data: CreateComputerRun,
        key: &str,
        proof: &str,
    ) -> Result<ComputerRun, ApiError> {
        let proof = control_header(Some(proof))?;
        self.mutate(
            &format!("sessions/{session}/computer-runs"),
            &data,
            key,
            ToolAccess::default(),
            proof,
        )
        .await
    }

    pub async fn control_session(&self, run: Uuid) -> Result<ControlSession, ApiError> {
        self.fetch(self.request(Method::GET, &format!("runs/{run}/control")))
            .await
    }

    pub async fn stop_control(&self, run: Uuid) -> Result<ControlSession, ApiError> {
        self.fetch(self.request(Method::POST, &format!("runs/{run}/control/stop")))
            .await
    }

    pub async fn run(&self, id: Uuid) -> Result<Run, ApiError> {
        self.fetch(self.request(Method::GET, &format!("runs/{id}")))
            .await
    }

    pub async fn cancel(&self, id: Uuid) -> Result<Run, ApiError> {
        self.fetch(self.request(Method::POST, &format!("runs/{id}/cancel")))
            .await
    }

    pub async fn approvals(&self, run: Uuid) -> Result<Vec<Approval>, ApiError> {
        self.approvals_with_control(run, None).await
    }

    pub async fn claim_client_file(
        &self,
        run: Uuid,
        id: Uuid,
    ) -> Result<ClientFileClaim, ApiError> {
        self.fetch(self.request(
            Method::POST,
            &format!("runs/{run}/approvals/{id}/local-file/claim"),
        ))
        .await
    }

    pub async fn report_client_file(
        &self,
        run: Uuid,
        id: Uuid,
        report: &ClientFileReport,
    ) -> Result<bool, ApiError> {
        self.fetch(
            self.request(
                Method::POST,
                &format!("runs/{run}/approvals/{id}/local-file/result"),
            )
            .json(report),
        )
        .await
    }

    pub async fn claim_client_press(
        &self,
        run: Uuid,
        id: Uuid,
        reviewed: &LocalBleDevice,
    ) -> Result<ClientPressClaim, ApiError> {
        self.fetch(
            self.request(
                Method::POST,
                &format!("runs/{run}/approvals/{id}/local-press/claim"),
            )
            .json(reviewed),
        )
        .await
    }

    pub async fn report_client_press(
        &self,
        run: Uuid,
        id: Uuid,
        report: &ClientPressReport,
    ) -> Result<bool, ApiError> {
        self.fetch(
            self.request(
                Method::POST,
                &format!("runs/{run}/approvals/{id}/local-press/result"),
            )
            .json(report),
        )
        .await
    }

    pub async fn approvals_with_control(
        &self,
        run: Uuid,
        proof: Option<&str>,
    ) -> Result<Vec<Approval>, ApiError> {
        let mut request = self.request(Method::GET, &format!("runs/{run}/approvals"));
        if let Some(proof) = control_header(proof)? {
            request = request.header(CONTROL_TOKEN_HEADER, proof);
        }
        self.fetch(request).await
    }

    pub async fn decide_approval(
        &self,
        run: Uuid,
        id: Uuid,
        decision: ApprovalDecision,
    ) -> Result<Approval, ApiError> {
        self.decide_approval_with_control(run, id, decision, None)
            .await
    }

    pub async fn decide_approval_with_control(
        &self,
        run: Uuid,
        id: Uuid,
        decision: ApprovalDecision,
        proof: Option<&str>,
    ) -> Result<Approval, ApiError> {
        self.review_approval(
            run,
            id,
            DecideApproval {
                decision,
                confirm_destructive: false,
            },
            proof,
        )
        .await
    }

    pub async fn review_approval(
        &self,
        run: Uuid,
        id: Uuid,
        decision: DecideApproval,
        proof: Option<&str>,
    ) -> Result<Approval, ApiError> {
        let mut request = self
            .request(Method::POST, &format!("runs/{run}/approvals/{id}"))
            .json(&decision);
        if let Some(proof) = control_header(proof)? {
            request = request.header(CONTROL_TOKEN_HEADER, proof);
        }
        self.fetch(request).await
    }

    async fn pages<T: DeserializeOwned>(&self, path: &str) -> Result<Vec<T>, ApiError> {
        let mut items = vec![];
        let mut seen = HashSet::new();
        let mut cursor: Option<String> = None;
        loop {
            let mut request = self.request(Method::GET, path).query(&[("limit", 100)]);
            if let Some(cursor) = &cursor {
                request = request.query(&[("cursor", cursor)]);
            }
            let page: Page<T> = self.fetch(request).await?;
            items.extend(page.items);
            let Some(next) = page.next_cursor else {
                return Ok(items);
            };
            if !seen.insert(next.clone()) {
                return Err(ApiError::new(
                    "The server repeated a pagination cursor.",
                    false,
                ));
            }
            cursor = Some(next);
        }
    }

    async fn mutate<T: DeserializeOwned>(
        &self,
        path: &str,
        body: &impl Serialize,
        key: &str,
        access: ToolAccess,
        proof: Option<reqwest::header::HeaderValue>,
    ) -> Result<T, ApiError> {
        if key.is_empty() || key.len() > 128 || !key.bytes().all(|byte| byte.is_ascii_graphic()) {
            return Err(ApiError::new(
                "Use an idempotency key of 1–128 visible ASCII characters.",
                false,
            ));
        }
        let send = || {
            let mut request = self
                .request(Method::POST, path)
                .header("Idempotency-Key", key)
                .json(body);
            if access != ToolAccess::default() {
                request = request.header(TOOL_ACCESS_HEADER, access.to_string());
            }
            if let Some(proof) = &proof {
                request = request.header(CONTROL_TOKEN_HEADER, proof.clone());
            }
            request
        };
        for delay in [250, 750] {
            match self.fetch(send()).await {
                Err(error) if error.retryable => {
                    tokio::time::sleep(Duration::from_millis(delay)).await
                }
                result => return result,
            }
        }
        self.fetch(send()).await
    }

    fn request(&self, method: Method, path: &str) -> RequestBuilder {
        let url = self
            .server
            .join(&format!("v1/{path}"))
            .expect("validated server origin");
        self.http
            .request(method, url)
            .header(reqwest::header::AUTHORIZATION, self.authorization.clone())
    }

    async fn fetch<T: DeserializeOwned>(&self, request: RequestBuilder) -> Result<T, ApiError> {
        let response = request.send().await.map_err(|_| {
            ApiError::new(
                "Could not reach the server. Check the connection and try again.",
                true,
            )
        })?;
        let status = response.status();
        if status.is_success() {
            return response
                .json()
                .await
                .map_err(|_| ApiError::new("The server returned an unreadable response.", true));
        }
        let retryable = status.is_server_error() || matches!(status.as_u16(), 408 | 429);
        let message = response
            .json::<ErrorResponse>()
            .await
            .map(|body| body.error.message)
            .unwrap_or_else(|_| format!("The server returned HTTP {status}."));
        Err(ApiError::new(message, retryable))
    }
}

fn control_header(proof: Option<&str>) -> Result<Option<reqwest::header::HeaderValue>, ApiError> {
    proof
        .map(|value| {
            if value.len() != 64 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return Err(ApiError::new("Invalid control token.", false));
            }
            let mut header = reqwest::header::HeaderValue::from_str(value)
                .map_err(|_| ApiError::new("Invalid control token.", false))?;
            header.set_sensitive(true);
            Ok(header)
        })
        .transpose()
}

#[cfg(test)]
mod tests {
    use super::Api;

    #[test]
    fn private_http_option_does_not_allow_public_cleartext_origins() {
        let token = "fixture-token-for-client-validation";
        for origin in ["http://example.org", "http://203.0.113.8"] {
            assert!(Api::connect(origin, token, true).is_err());
        }
        for origin in [
            "http://agent:8080",
            "http://192.168.0.2",
            "http://[fd00::1]",
        ] {
            assert!(Api::connect(origin, token, false).is_err());
            assert!(Api::connect(origin, token, true).is_ok());
        }
        assert!(Api::connect("http://127.0.0.1:8080", token, false).is_ok());
    }
}
