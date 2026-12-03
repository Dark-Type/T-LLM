use std::sync::Arc;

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
use burmalda_contracts::{CreateRun, CreateSession, ErrorResponse, Page, Problem, Run, Session};
use serde::Deserialize;
use subtle::ConstantTimeEq;
use tokio::sync::Notify;
use uuid::Uuid;

use crate::store::{Store, Submission};

#[derive(Clone)]
struct StateData {
    store: Store,
    wake_worker: Arc<Notify>,
}

pub fn router(store: Store, token: Arc<str>, wake_worker: Arc<Notify>) -> Router {
    let versioned = Router::new()
        .route("/sessions", get(list_sessions).post(create_session))
        .route("/sessions/{session_id}", get(get_session))
        .route(
            "/sessions/{session_id}/runs",
            get(list_runs).post(create_run),
        )
        .route("/runs/{run_id}", get(get_run))
        .route("/runs/{run_id}/cancel", post(cancel_run))
        .method_not_allowed_fallback(method_not_allowed)
        .layer(middleware::from_fn_with_state(token, authorize))
        .layer(DefaultBodyLimit::max(256 * 1024))
        .with_state(StateData { store, wake_worker });

    Router::new()
        .route(
            "/healthz",
            get(|| async { Json(serde_json::json!({"status":"ok"})) }),
        )
        .nest("/v1", versioned)
        .fallback(|| async { ApiError::missing("Route") })
        .method_not_allowed_fallback(method_not_allowed)
}

async fn authorize(State(token): State<Arc<str>>, request: Request, next: Next) -> Response {
    let candidate = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split_once(' '))
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"));
    if candidate.is_some_and(|(_, value)| bool::from(value.as_bytes().ct_eq(token.as_bytes()))) {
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
    validate_text(&data.input, 12_000, "input")?;
    let run = accepted(
        state
            .store
            .enqueue(parse_id(id)?, request_key(&headers)?, data)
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
    Uuid::parse_str(&value)
        .ok()
        .filter(|id| id.hyphenated().to_string().eq_ignore_ascii_case(&value))
        .ok_or_else(|| ApiError::invalid("Expected a hyphenated UUID."))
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
        Submission::Conflict => Err(ApiError(
            StatusCode::CONFLICT,
            "idempotency_conflict",
            "This key was already used with a different request.".into(),
        )),
    }
}

struct ApiError(StatusCode, &'static str, String);

impl ApiError {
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
