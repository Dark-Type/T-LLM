use std::sync::{Arc, LazyLock};

use adlamrub_contracts::{
    Approval, CONTROL_TOKEN_HEADER, Channel, ClientFileClaim, ClientFileReport, ClientPressClaim,
    ClientPressReport, ComputerRun, ControlSession, ControlTarget, CreateClientPressRun,
    CreateComputerRun, CreateRun, CreateSession, DecideApproval, ErrorResponse, LocalBleDevice,
    Page, Problem, Run, Session, TOOL_ACCESS_HEADER, ToolAccess, ToolAccessError,
};
use axum::{
    Json, Router,
    extract::{
        DefaultBodyLimit, Path, Query, Request, State,
        rejection::{JsonRejection, PathRejection, QueryRejection},
    },
    http::{HeaderMap, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use subtle::ConstantTimeEq;
use tokio::sync::Notify;
use uuid::Uuid;

use crate::{
    approvals::Decision,
    store::{Store, Submission},
};

#[derive(Clone)]
struct StateData {
    store: Store,
    wake_worker: Arc<Notify>,
    voice: Option<Arc<crate::voice::VoiceGateway>>,
    cubetouch_enabled: bool,
}

pub fn router(store: Store, token: Arc<str>, wake_worker: Arc<Notify>) -> Router {
    router_with_integrations(store, token, wake_worker, None, false)
}

pub fn router_with_integrations(
    store: Store,
    token: Arc<str>,
    wake_worker: Arc<Notify>,
    voice: Option<Arc<crate::voice::VoiceGateway>>,
    cubetouch_enabled: bool,
) -> Router {
    let versioned = Router::new()
        .route("/audio/transcriptions", get(voice_status).post(transcribe))
        .route("/integrations/cubetouch", get(cubetouch_status))
        .route("/sessions", get(list_sessions).post(create_session))
        .route("/sessions/{session_id}", get(get_session))
        .route(
            "/sessions/{session_id}/runs",
            get(list_runs).post(create_run),
        )
        .route("/runs/{run_id}", get(get_run))
        .route("/runs/{run_id}/cancel", post(cancel_run))
        .route(
            "/sessions/{session_id}/client-press-runs",
            post(create_client_press_run),
        )
        .route("/control/targets", get(control_targets))
        .route(
            "/sessions/{session_id}/computer-runs",
            post(create_computer_run),
        )
        .route("/runs/{run_id}/control", get(get_control))
        .route("/runs/{run_id}/control/stop", post(stop_control))
        .route("/runs/{run_id}/approvals", get(list_approvals))
        .route(
            "/runs/{run_id}/approvals/{approval_id}",
            post(decide_approval),
        )
        .route(
            "/runs/{run_id}/approvals/{approval_id}/local-file/claim",
            post(claim_client_file),
        )
        .route(
            "/runs/{run_id}/approvals/{approval_id}/local-file/result",
            post(report_client_file),
        )
        .route(
            "/runs/{run_id}/approvals/{approval_id}/local-press/claim",
            post(claim_client_press),
        )
        .route(
            "/runs/{run_id}/approvals/{approval_id}/local-press/result",
            post(report_client_press),
        )
        .method_not_allowed_fallback(method_not_allowed)
        .layer(middleware::from_fn_with_state(token, authorize))
        .layer(DefaultBodyLimit::max(256 * 1024))
        .with_state(StateData {
            store,
            wake_worker,
            voice,
            cubetouch_enabled,
        });

    Router::new()
        .route(
            "/healthz",
            get(|| async { Json(serde_json::json!({"status":"ok"})) }),
        )
        .nest("/v1", versioned)
        .fallback(|| async { ApiError::missing("Route") })
        .method_not_allowed_fallback(method_not_allowed)
}

async fn voice_status(State(state): State<StateData>) -> Json<bool> {
    Json(state.voice.is_some())
}

async fn cubetouch_status(State(state): State<StateData>) -> Json<bool> {
    Json(state.cubetouch_enabled)
}

async fn transcribe(
    State(state): State<StateData>,
    request: Request,
) -> Result<Json<adlamrub_contracts::Transcription>, ApiError> {
    let gateway = state
        .voice
        .ok_or_else(|| ApiError::missing("Voice input"))?;
    if request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        != Some("audio/wav")
    {
        return Err(ApiError(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "invalid_audio_type",
            "Send a PCM WAV recording.".into(),
        ));
    }
    let slot = gateway.admit().ok_or_else(|| {
        ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "voice_busy",
            "A recording is already being transcribed.".into(),
        )
    })?;
    let wav = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        axum::body::to_bytes(request.into_body(), adlamrub_contracts::MAX_VOICE_WAV_BYTES),
    )
    .await
    .map_err(|_| {
        ApiError(
            StatusCode::REQUEST_TIMEOUT,
            "audio_upload_timeout",
            "The audio upload expired.".into(),
        )
    })?
    .map_err(|_| {
        ApiError(
            StatusCode::PAYLOAD_TOO_LARGE,
            "invalid_audio_size",
            "Send at most 30 seconds of PCM audio.".into(),
        )
    })?;
    let result = gateway
        .transcribe(wav.to_vec())
        .await
        .map_err(|(status, code, message)| ApiError(status, code, message.into()));
    drop(slot);
    result.map(Json)
}

async fn authorize(State(token): State<Arc<str>>, request: Request, next: Next) -> Response {
    let mut values = request.headers().get_all(header::AUTHORIZATION).iter();
    let candidate = values
        .next()
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split_once(' '))
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"));
    if values.next().is_none()
        && candidate.is_some_and(|(_, value)| bool::from(value.as_bytes().ct_eq(token.as_bytes())))
    {
        let mut response = next.run(request).await;
        response.headers_mut().insert(
            header::CACHE_CONTROL,
            axum::http::HeaderValue::from_static("no-store"),
        );
        return response;
    }

    let mut response = ApiError(
        StatusCode::UNAUTHORIZED,
        "unauthorized",
        "A valid bearer token is required.".into(),
    )
    .into_response();
    response
        .headers_mut()
        .insert(header::WWW_AUTHENTICATE, "Bearer".parse().unwrap());
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    response
}

async fn method_not_allowed() -> ApiError {
    ApiError(
        StatusCode::METHOD_NOT_ALLOWED,
        "method_not_allowed",
        "Method is unsupported for this route.".into(),
    )
}

async fn create_session(
    State(state): State<StateData>,
    headers: HeaderMap,
    body: Result<Json<CreateSession>, JsonRejection>,
) -> Result<Response, ApiError> {
    let data = json(body)?;
    validate_text(&data.title, 120, "title")?;
    let session = accepted(
        state
            .store
            .create_session(request_key(&headers)?, data)
            .await
            .map_err(ApiError::store)?,
    )?;
    let resource = format!("/v1/sessions/{}", session.id);
    Ok((
        StatusCode::CREATED,
        [(header::LOCATION, resource)],
        Json(session),
    )
        .into_response())
}

async fn list_sessions(
    State(state): State<StateData>,
    query: Result<Query<ListQuery>, QueryRejection>,
) -> Result<Json<Page<Session>>, ApiError> {
    let (cursor, limit) = paging(query)?;
    state
        .store
        .sessions(cursor, limit)
        .await
        .map(Json)
        .map_err(ApiError::store)
}

async fn get_session(
    State(state): State<StateData>,
    id: Result<Path<String>, PathRejection>,
) -> Result<Json<Session>, ApiError> {
    state
        .store
        .session(parse_id(id)?)
        .await
        .map_err(ApiError::store)?
        .map(Json)
        .ok_or_else(|| ApiError::missing("Session"))
}

async fn create_run(
    State(state): State<StateData>,
    id: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
    body: Result<Json<CreateRun>, JsonRejection>,
) -> Result<Response, ApiError> {
    let data = json(body)?;
    validate_run_input(&data.input)?;
    let run = accepted(
        state
            .store
            .enqueue_with_access(
                parse_id(id)?,
                request_key(&headers)?,
                data,
                tool_access(&headers)?,
            )
            .await
            .map_err(ApiError::store)?,
    )?;
    state.wake_worker.notify_one();
    let resource = format!("/v1/runs/{}", run.id);
    Ok((
        StatusCode::ACCEPTED,
        [(header::LOCATION, resource)],
        Json(run),
    )
        .into_response())
}

async fn list_runs(
    State(state): State<StateData>,
    id: Result<Path<String>, PathRejection>,
    query: Result<Query<ListQuery>, QueryRejection>,
) -> Result<Json<Page<Run>>, ApiError> {
    let session_id = parse_id(id)?;
    let (cursor, limit) = paging(query)?;
    state
        .store
        .session(session_id)
        .await
        .map_err(ApiError::store)?
        .ok_or_else(|| ApiError::missing("Session"))?;
    state
        .store
        .runs(session_id, cursor, limit)
        .await
        .map(Json)
        .map_err(ApiError::store)
}

async fn create_client_press_run(
    State(state): State<StateData>,
    id: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
    body: Result<Json<CreateClientPressRun>, JsonRejection>,
) -> Result<Response, ApiError> {
    let data = json(body)?;
    validate_run_input(&data.input)?;
    if !crate::client_press::valid_device(&data.device) {
        return Err(ApiError::invalid(
            "Select a verified local CubeTouch registration.",
        ));
    }
    let run = accepted(
        state
            .store
            .enqueue_bound(
                parse_id(id)?,
                request_key(&headers)?,
                CreateRun {
                    input: data.input,
                    channel: Channel::Desktop,
                },
                ToolAccess::ask(),
                None,
                Some(data.device),
            )
            .await
            .map_err(ApiError::store)?,
    )?;
    state.wake_worker.notify_one();
    let resource = format!("/v1/runs/{}", run.id);
    Ok((
        StatusCode::ACCEPTED,
        [(header::LOCATION, resource)],
        Json(run),
    )
        .into_response())
}

async fn get_run(
    State(state): State<StateData>,
    id: Result<Path<String>, PathRejection>,
) -> Result<Json<Run>, ApiError> {
    state
        .store
        .run(parse_id(id)?)
        .await
        .map_err(ApiError::store)?
        .map(Json)
        .ok_or_else(|| ApiError::missing("Run"))
}

async fn cancel_run(
    State(state): State<StateData>,
    id: Result<Path<String>, PathRejection>,
) -> Result<Json<Run>, ApiError> {
    state
        .store
        .cancel(parse_id(id)?)
        .await
        .map_err(ApiError::store)?
        .map(Json)
        .ok_or_else(|| ApiError::missing("Run"))
}

async fn list_approvals(
    State(state): State<StateData>,
    id: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
) -> Result<Json<Vec<Approval>>, ApiError> {
    let id = parse_id(id)?;
    if state
        .store
        .control_binding(id)
        .await
        .map_err(ApiError::store)?
        .is_some()
    {
        let proof = control_token(&headers)?;
        let Some(lease) = state.store.control().get(id) else {
            return Ok(Json(vec![]));
        };
        lease.authenticate(&proof).map_err(ApiError::control)?;
        return Ok(Json(lease.approvals().await));
    }
    state
        .store
        .approvals(id)
        .await
        .map_err(ApiError::store)?
        .map(Json)
        .ok_or_else(|| ApiError::missing("Run"))
}

async fn decide_approval(
    State(state): State<StateData>,
    path: Result<Path<(String, String)>, PathRejection>,
    headers: HeaderMap,
    body: Result<Json<DecideApproval>, JsonRejection>,
) -> Result<Json<Approval>, ApiError> {
    let Path((run, approval)) =
        path.map_err(|_| ApiError::invalid("Expected two hyphenated UUIDs."))?;
    let body = json(body)?;
    let (run, id) = (parse_uuid(&run)?, parse_uuid(&approval)?);
    let decision = if state
        .store
        .control_binding(run)
        .await
        .map_err(ApiError::store)?
        .is_some()
    {
        let proof = control_token(&headers)?;
        if let Some(lease) = state.store.control().get(run) {
            lease.authenticate(&proof).map_err(ApiError::control)?;
            lease.decide(id, body.decision).await
        } else {
            Decision::Closed
        }
    } else {
        state
            .store
            .decide_approval(run, id, body.decision, body.confirm_destructive)
            .await
            .map_err(ApiError::store)?
    };
    match decision {
        Decision::Recorded(approval) => Ok(Json(*approval)),
        Decision::Missing => Err(ApiError::missing("Approval")),
        Decision::ConfirmationRequired => Err(ApiError(
            StatusCode::CONFLICT,
            "destructive_confirmation_required",
            "Confirm that you reviewed the destructive command before approving.".into(),
        )),
        Decision::ClientRequired => Err(ApiError(
            StatusCode::CONFLICT,
            "desktop_approval_required",
            "Open the conversation in the desktop app to approve this local action.".into(),
        )),
        Decision::Closed => Err(ApiError(
            StatusCode::CONFLICT,
            "approval_closed",
            "This approval is expired, voided, or already has a different decision.".into(),
        )),
    }
}

async fn claim_client_file(
    State(state): State<StateData>,
    path: Result<Path<(String, String)>, PathRejection>,
) -> Result<Json<ClientFileClaim>, ApiError> {
    let (run, id) = client_file_ids(path)?;
    state
        .store
        .claim_client_file(run, id)
        .await
        .map_err(ApiError::store)?
        .map(Json)
        .ok_or_else(client_file_closed)
}

async fn report_client_file(
    State(state): State<StateData>,
    path: Result<Path<(String, String)>, PathRejection>,
    body: Result<Json<ClientFileReport>, JsonRejection>,
) -> Result<Json<bool>, ApiError> {
    let (run, id) = client_file_ids(path)?;
    if state
        .store
        .report_client_file(run, id, json(body)?)
        .await
        .map_err(ApiError::store)?
    {
        Ok(Json(true))
    } else {
        Err(client_file_closed())
    }
}

async fn claim_client_press(
    State(state): State<StateData>,
    path: Result<Path<(String, String)>, PathRejection>,
    body: Result<Json<LocalBleDevice>, JsonRejection>,
) -> Result<Json<ClientPressClaim>, ApiError> {
    let (run, id) = client_file_ids(path)?;
    state
        .store
        .claim_client_press(run, id, json(body)?)
        .await
        .map_err(ApiError::store)?
        .map(Json)
        .ok_or_else(client_press_closed)
}

async fn report_client_press(
    State(state): State<StateData>,
    path: Result<Path<(String, String)>, PathRejection>,
    body: Result<Json<ClientPressReport>, JsonRejection>,
) -> Result<Json<bool>, ApiError> {
    let (run, id) = client_file_ids(path)?;
    if state
        .store
        .report_client_press(run, id, json(body)?)
        .await
        .map_err(ApiError::store)?
    {
        Ok(Json(true))
    } else {
        Err(client_press_closed())
    }
}

fn client_press_closed() -> ApiError {
    ApiError(
        StatusCode::CONFLICT,
        "approval_closed",
        "The CubeTouch approval changed, expired, or was already claimed.".into(),
    )
}

fn client_file_ids(
    path: Result<Path<(String, String)>, PathRejection>,
) -> Result<(Uuid, Uuid), ApiError> {
    let Path((run, approval)) =
        path.map_err(|_| ApiError::invalid("Expected two hyphenated UUIDs."))?;
    Ok((parse_uuid(&run)?, parse_uuid(&approval)?))
}

fn client_file_closed() -> ApiError {
    ApiError(
        StatusCode::CONFLICT,
        "approval_closed",
        "This file request is expired, cancelled, or already claimed.".into(),
    )
}

async fn control_targets(State(state): State<StateData>) -> Json<Vec<ControlTarget>> {
    Json(state.store.control().targets().await)
}

async fn create_computer_run(
    State(state): State<StateData>,
    id: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
    body: Result<Json<CreateComputerRun>, JsonRejection>,
) -> Result<Response, ApiError> {
    let session_id = parse_id(id)?;
    let data = json(body)?;
    validate_run_input(&data.input)?;
    let key = request_key(&headers)?;
    let proof = control_token(&headers)?;
    let selection = data.selection;
    let data = CreateRun {
        input: data.input,
        channel: data.channel,
    };
    let replay = state
        .store
        .replay_computer_submission(session_id, key.clone(), data.clone(), selection)
        .await
        .map_err(ApiError::store)?;
    let run = if let Some(saved) = replay {
        accepted(saved)?
    } else {
        let reserved = Uuid::new_v4();
        let binding = state
            .store
            .control()
            .reserve(reserved, selection, proof.clone())
            .await
            .map_err(ApiError::control)?;
        let result = state
            .store
            .enqueue_bound(
                session_id,
                key,
                data,
                ToolAccess::default(),
                Some(binding),
                None,
            )
            .await
            .map_err(ApiError::store)
            .and_then(accepted);
        if !result.as_ref().is_ok_and(|run| run.id == reserved) {
            state.store.control().stop(reserved).await;
        }
        result?
    };
    if let Some(lease) = state.store.control().get(run.id) {
        lease.authenticate(&proof).map_err(ApiError::control)?;
    }
    let control = read_control(&state.store, run.id).await?;
    state.wake_worker.notify_one();
    Ok((
        StatusCode::ACCEPTED,
        [(header::LOCATION, format!("/v1/runs/{}", run.id))],
        Json(ComputerRun { run, control }),
    )
        .into_response())
}

async fn read_control(store: &Store, run: Uuid) -> Result<ControlSession, ApiError> {
    let mut session = store
        .control_binding(run)
        .await
        .map_err(ApiError::store)?
        .ok_or_else(|| ApiError::missing("Control session"))?;
    store.control().status(&mut session);
    Ok(session)
}

async fn get_control(
    State(state): State<StateData>,
    run: Result<Path<String>, PathRejection>,
) -> Result<Json<ControlSession>, ApiError> {
    read_control(&state.store, parse_id(run)?).await.map(Json)
}

async fn stop_control(
    State(state): State<StateData>,
    run: Result<Path<String>, PathRejection>,
) -> Result<Json<ControlSession>, ApiError> {
    let run = parse_id(run)?;
    state.store.control().cancel(run);
    read_control(&state.store, run).await?;
    state.store.cancel(run).await.map_err(ApiError::store)?;
    read_control(&state.store, run).await.map(Json)
}

fn control_token(headers: &HeaderMap) -> Result<String, ApiError> {
    let mut values = headers
        .get_all(CONTROL_TOKEN_HEADER)
        .iter()
        .chain(headers.get_all(LEGACY_CONTROL_TOKEN_HEADER.as_str()).iter());
    let token = values
        .next()
        .and_then(|value| value.to_str().ok())
        .filter(|value| value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit()));
    match (token, values.next()) {
        (Some(token), None) => Ok(token.into()),
        _ => Err(ApiError(
            StatusCode::FORBIDDEN,
            "control_token_required",
            "Supply one valid control token.".into(),
        )),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListQuery {
    cursor: Option<String>,
    limit: Option<u16>,
}

fn paging(query: Result<Query<ListQuery>, QueryRejection>) -> Result<(i64, u16), ApiError> {
    let Query(query) = query.map_err(|_| ApiError::invalid("Invalid pagination query."))?;
    let limit = query.limit.unwrap_or(50);
    if !(1..=100).contains(&limit) {
        return Err(ApiError::invalid("limit must be between 1 and 100."));
    }
    let cursor = match query.cursor {
        None => 0,
        Some(value) => value
            .parse::<i64>()
            .ok()
            .filter(|parsed| *parsed > 0 && parsed.to_string() == value)
            .ok_or_else(|| ApiError::invalid("Invalid pagination cursor."))?,
    };
    Ok((cursor, limit))
}

fn parse_id(path: Result<Path<String>, PathRejection>) -> Result<Uuid, ApiError> {
    let Path(value) = path.map_err(|_| ApiError::invalid("Expected a hyphenated UUID."))?;
    parse_uuid(&value)
}

fn parse_uuid(value: &str) -> Result<Uuid, ApiError> {
    Uuid::parse_str(value)
        .ok()
        .filter(|id| id.hyphenated().to_string().eq_ignore_ascii_case(value))
        .ok_or_else(|| ApiError::invalid("Expected a hyphenated UUID."))
}

fn validate_run_input(input: &str) -> Result<(), ApiError> {
    validate_text(input, 12_000, "input")?;
    if adlamrub_contracts::contains_device_credentials(input) {
        return Err(ApiError::invalid(
            "Paste Bluetooth credential blocks in Devices on the Bluetooth host.",
        ));
    }
    Ok(())
}

fn validate_text(value: &str, max: usize, name: &str) -> Result<(), ApiError> {
    if value.trim().is_empty() || value.chars().count() > max {
        return Err(ApiError::invalid(format!(
            "{name} must contain non-whitespace text and at most {max} characters."
        )));
    }
    Ok(())
}

fn request_key(headers: &HeaderMap) -> Result<String, ApiError> {
    let mut values = headers.get_all("idempotency-key").iter();
    let key = values
        .next()
        .and_then(|value| value.to_str().ok())
        .filter(|key| {
            (1..=128).contains(&key.len())
                && key
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"._:-".contains(&byte))
        });
    match (key, values.next()) {
        (Some(key), None) => Ok(key.into()),
        _ => Err(ApiError::invalid(
            "Supply one valid Idempotency-Key header.",
        )),
    }
}

fn tool_access(headers: &HeaderMap) -> Result<ToolAccess, ApiError> {
    let mut values = headers
        .get_all(TOOL_ACCESS_HEADER)
        .iter()
        .chain(headers.get_all(LEGACY_TOOL_ACCESS_HEADER.as_str()).iter());
    let Some(value) = values.next() else {
        return Ok(ToolAccess::default());
    };
    if values.next().is_some() || value.len() > 160 {
        return Err(ApiError::invalid(
            "Supply one valid X-Adlamrub-Tool-Access header.",
        ));
    }
    let value = value
        .to_str()
        .map_err(|_| ApiError::invalid(ToolAccessError.to_string()))?;
    value
        .parse()
        .map_err(|error: ToolAccessError| ApiError::invalid(error.to_string()))
}

// Keep v1 requests from already installed clients working during the rename.
static LEGACY_TOOL_ACCESS_HEADER: LazyLock<String> = LazyLock::new(|| legacy_header("tool-access"));
static LEGACY_CONTROL_TOKEN_HEADER: LazyLock<String> =
    LazyLock::new(|| legacy_header("control-token"));

fn legacy_header(suffix: &str) -> String {
    let previous: String = "adlamrub".chars().rev().collect();
    format!("x-{previous}-{suffix}")
}

fn json<T>(body: Result<Json<T>, JsonRejection>) -> Result<T, ApiError> {
    body.map(|Json(data)| data)
        .map_err(|rejection| match rejection.status() {
            StatusCode::PAYLOAD_TOO_LARGE => ApiError(
                StatusCode::PAYLOAD_TOO_LARGE,
                "payload_too_large",
                "Request body exceeds 256 KiB.".into(),
            ),
            StatusCode::UNSUPPORTED_MEDIA_TYPE => ApiError(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "unsupported_media_type",
                "Use application/json.".into(),
            ),
            _ => ApiError::invalid("Request JSON does not match the schema."),
        })
}

fn accepted<T>(result: Submission<T>) -> Result<T, ApiError> {
    match result {
        Submission::Accepted(value) => Ok(value),
        Submission::MissingSession => Err(ApiError::missing("Session")),
        Submission::QueueFull => Err(ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "queue_full",
            "The run queue is full. Try again when a run has started or been cancelled.".into(),
        )),
        Submission::Conflict => Err(ApiError(
            StatusCode::CONFLICT,
            "idempotency_conflict",
            "This key was already used with a different request.".into(),
        )),
    }
}

struct ApiError(StatusCode, &'static str, String);

impl ApiError {
    fn control(error: Problem) -> Self {
        let (status, code) = match error.code.as_str() {
            "control_target_not_found" => (StatusCode::NOT_FOUND, "control_target_not_found"),
            "control_unavailable" => (StatusCode::SERVICE_UNAVAILABLE, "control_unavailable"),
            "control_capacity" => (StatusCode::TOO_MANY_REQUESTS, "control_capacity"),
            _ => (StatusCode::FORBIDDEN, "control_token_required"),
        };
        Self(status, code, error.message)
    }
    fn invalid(message: impl Into<String>) -> Self {
        Self(StatusCode::BAD_REQUEST, "invalid_request", message.into())
    }

    fn missing(resource: &str) -> Self {
        Self(
            StatusCode::NOT_FOUND,
            "not_found",
            format!("{resource} not found."),
        )
    }

    fn store(error: Box<dyn std::error::Error + Send + Sync>) -> Self {
        tracing::error!(%error, "store operation failed");
        Self(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "Internal error.".into(),
        )
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            self.0,
            Json(ErrorResponse {
                error: Problem {
                    code: self.1.into(),
                    message: self.2,
                },
            }),
        )
            .into_response()
    }
}

#[cfg(test)]
mod version_compatibility_tests {
    use super::*;

    #[test]
    fn accepts_installed_clients_and_rejects_ambiguous_permissions() {
        let mut headers = HeaderMap::new();
        let previous_access =
            header::HeaderName::from_bytes(LEGACY_TOOL_ACCESS_HEADER.as_bytes()).unwrap();
        headers.insert(previous_access, header::HeaderValue::from_static("ask"));
        assert!(tool_access(&headers).ok().unwrap().asks());
        headers.insert(
            TOOL_ACCESS_HEADER,
            header::HeaderValue::from_static("client-file"),
        );
        assert!(tool_access(&headers).is_err());

        let previous_control =
            header::HeaderName::from_bytes(LEGACY_CONTROL_TOKEN_HEADER.as_bytes()).unwrap();
        let proof = "ab".repeat(32);
        headers.insert(
            previous_control,
            header::HeaderValue::from_str(&proof).unwrap(),
        );
        assert_eq!(control_token(&headers).ok().unwrap(), proof);
        headers.insert(
            CONTROL_TOKEN_HEADER,
            header::HeaderValue::from_str(&proof).unwrap(),
        );
        assert!(control_token(&headers).is_err());
    }
}
