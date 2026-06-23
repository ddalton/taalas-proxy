use async_stream::stream;
use axum::{
    Router,
    body::{Body, Bytes},
    extract::{DefaultBodyLimit, Path, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use bytes::Bytes as OutBytes;
use futures_util::StreamExt;
use reqwest::Client;
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    env,
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::sync::RwLock;
use tower_http::{
    cors::{Any, CorsLayer},
    trace::TraceLayer,
};
use tracing::info;
use tracing_subscriber::{EnvFilter, fmt};
use uuid::Uuid;

const STATS_START: &str = "<|stats|>";
const STATS_END: &str = "<|/stats|>";

#[derive(Clone, Debug)]
struct Config {
    host: String,
    port: u16,
    max_body_bytes: usize,
    request_timeout_ms: u64,
    upstream_base_url: String,
    upstream_models_path: String,
    upstream_chat_path: String,
    proxy_api_key: Option<String>,
    default_system_prompt: Option<String>,
    default_top_k: Option<u64>,
    models_cache_ttl_ms: u64,
    default_model: String,
}

impl Config {
    fn from_env() -> Self {
        Self {
            host: env::var("HOST").unwrap_or_else(|_| "0.0.0.0".to_string()),
            port: parse_env_u16("PORT", 3000),
            max_body_bytes: parse_env_usize("MAX_BODY_BYTES", 2_000_000),
            request_timeout_ms: parse_env_u64("REQUEST_TIMEOUT_MS", 120_000),
            upstream_base_url: normalize_base_url(
                env::var("UPSTREAM_BASE_URL")
                    .unwrap_or_else(|_| "https://chatjimmy.ai".to_string()),
            ),
            upstream_models_path: normalize_path(
                env::var("UPSTREAM_MODELS_PATH").unwrap_or_else(|_| "/api/models".to_string()),
            ),
            upstream_chat_path: normalize_path(
                env::var("UPSTREAM_CHAT_PATH").unwrap_or_else(|_| "/api/chat".to_string()),
            ),
            proxy_api_key: non_empty(env::var("PROXY_API_KEY").unwrap_or_default()),
            default_system_prompt: non_empty(
                env::var("CHATJIMMY_SYSTEM_PROMPT").unwrap_or_default(),
            ),
            default_top_k: parse_optional_positive_u64("CHATJIMMY_TOP_K"),
            models_cache_ttl_ms: parse_env_u64("MODELS_CACHE_TTL_MS", 30_000),
            default_model: env::var("CHATJIMMY_MODEL")
                .unwrap_or_else(|_| "llama3.1-8B".to_string()),
        }
    }

    fn upstream_url(&self, path: &str) -> String {
        format!("{}{}", self.upstream_base_url, path)
    }
}

#[derive(Default)]
struct ModelsCache {
    payload: Option<Value>,
    fetched_at: Option<Instant>,
}

struct AppState {
    cfg: Config,
    client: Client,
    models_cache: RwLock<ModelsCache>,
}

#[derive(Debug)]
struct ApiError {
    status: StatusCode,
    message: String,
    error_type: &'static str,
    code: Option<&'static str>,
    param: Option<String>,
}

impl ApiError {
    fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
            error_type: "invalid_request_error",
            code: None,
            param: None,
        }
    }

    fn typed(
        status: StatusCode,
        message: impl Into<String>,
        error_type: &'static str,
        code: Option<&'static str>,
    ) -> Self {
        Self {
            status,
            message: message.into(),
            error_type,
            code,
            param: None,
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let payload = json!({
            "error": {
                "message": self.message,
                "type": self.error_type,
                "param": self.param,
                "code": self.code,
            }
        });
        (self.status, axum::Json(payload)).into_response()
    }
}

#[derive(Serialize)]
struct Healthz {
    ok: bool,
    upstream: String,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_target(false)
        .compact()
        .init();

    let cfg = Config::from_env();
    let client = Client::builder()
        .timeout(Duration::from_millis(cfg.request_timeout_ms))
        .build()?;
    let state = Arc::new(AppState {
        cfg: cfg.clone(),
        client,
        models_cache: RwLock::new(ModelsCache::default()),
    });

    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods([Method::GET, Method::POST, Method::OPTIONS])
        .allow_headers(Any);

    let app = Router::new()
        .route("/healthz", get(handle_healthz))
        .route("/v1/models", get(handle_models_list))
        .route("/v1/models/{model_id}", get(handle_model_by_id))
        .route("/v1/chat/completions", post(handle_chat_completions))
        .layer(DefaultBodyLimit::max(cfg.max_body_bytes))
        .layer(cors)
        .layer(TraceLayer::new_for_http())
        .with_state(state);

    let bind_addr = format!("{}:{}", cfg.host, cfg.port);
    let listener = tokio::net::TcpListener::bind(&bind_addr).await?;
    info!(
        "taalas-openai-proxy listening on http://{} -> {}",
        bind_addr, cfg.upstream_base_url
    );
    axum::serve(listener, app).await?;
    Ok(())
}

async fn handle_healthz(State(state): State<Arc<AppState>>) -> axum::Json<Healthz> {
    axum::Json(Healthz {
        ok: true,
        upstream: state.cfg.upstream_base_url.clone(),
    })
}

async fn handle_models_list(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    require_auth(&headers, &state.cfg)?;
    let payload = get_models_payload(&state).await?;
    Ok(axum::Json(payload).into_response())
}

async fn handle_model_by_id(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(model_id): Path<String>,
) -> Result<Response, ApiError> {
    require_auth(&headers, &state.cfg)?;
    let payload = get_models_payload(&state).await?;
    let items = payload
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            ApiError::typed(
                StatusCode::BAD_GATEWAY,
                "Malformed models payload",
                "api_error",
                None,
            )
        })?;
    let found = items
        .iter()
        .find(|item| item.get("id").and_then(Value::as_str) == Some(model_id.as_str()))
        .cloned();
    match found {
        Some(model) => Ok(axum::Json(model).into_response()),
        None => Err(ApiError::typed(
            StatusCode::NOT_FOUND,
            format!("Model '{}' not found", model_id),
            "invalid_request_error",
            Some("model_not_found"),
        )),
    }
}

async fn handle_chat_completions(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_auth(&headers, &state.cfg)?;
    let request: Value = serde_json::from_slice(&body).map_err(|_| {
        ApiError::typed(
            StatusCode::BAD_REQUEST,
            "Request body must be valid JSON",
            "invalid_request_error",
            None,
        )
    })?;

    let messages = request
        .get("messages")
        .and_then(Value::as_array)
        .ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, "`messages` must be an array"))?;
    if messages.is_empty() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "`messages` must be a non-empty array",
        ));
    }

    // Phase I is plain-chat passthrough: the upstream has no function-calling, so we ignore
    // `tools`/`tool_choice` rather than erroring. Agent frameworks (LangGraph, CrewAI,
    // LiteLLM) attach these on nearly every call, and a hard 400 would break them outright.
    if request
        .get("tools")
        .and_then(Value::as_array)
        .is_some_and(|tools| !tools.is_empty())
    {
        info!(
            "`tools` present but upstream has no function-calling; ignoring and serving plain chat"
        );
    }

    let model = request
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .unwrap_or(state.cfg.default_model.as_str())
        .to_string();

    let upstream_payload = build_upstream_payload(&request, &state.cfg, &model)?;
    let upstream = state
        .client
        .post(state.cfg.upstream_url(&state.cfg.upstream_chat_path))
        .header("content-type", "application/json")
        .header("accept", "text/event-stream")
        .json(&upstream_payload)
        .send()
        .await
        .map_err(map_upstream_error)?;

    if !upstream.status().is_success() {
        let status =
            StatusCode::from_u16(upstream.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
        let text = upstream.text().await.unwrap_or_default();
        return Err(ApiError::typed(
            status,
            extract_upstream_error_message(&text, status),
            "api_error",
            None,
        ));
    }

    let completion_id = make_id("chatcmpl");
    let created = now_epoch_secs();
    let stream_requested = request
        .get("stream")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let include_usage = request
        .get("stream_options")
        .and_then(|v| v.get("include_usage"))
        .and_then(Value::as_bool)
        .unwrap_or(false);

    if stream_requested {
        return Ok(stream_openai_response(
            upstream,
            completion_id,
            created,
            model,
            include_usage,
        ));
    }

    let upstream_text = upstream.text().await.map_err(map_upstream_error)?;
    let (text, stats) = parse_stats_sentinel(&upstream_text);

    let payload = json!({
        "id": completion_id,
        "object": "chat.completion",
        "created": created,
        "model": model,
        "choices": [
            {
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": text,
                },
                "finish_reason": map_finish_reason(stats.as_ref()),
            }
        ],
        "usage": usage_from_stats(stats.as_ref()),
    });

    Ok(axum::Json(payload).into_response())
}

async fn get_models_payload(state: &Arc<AppState>) -> Result<Value, ApiError> {
    {
        let cache = state.models_cache.read().await;
        if let (Some(payload), Some(fetched_at)) = (&cache.payload, cache.fetched_at) {
            let fresh = state.cfg.models_cache_ttl_ms == 0
                || fetched_at.elapsed() <= Duration::from_millis(state.cfg.models_cache_ttl_ms);
            if fresh {
                return Ok(payload.clone());
            }
        }
    }

    let upstream = state
        .client
        .get(state.cfg.upstream_url(&state.cfg.upstream_models_path))
        .header("accept", "application/json")
        .send()
        .await
        .map_err(map_upstream_error)?;

    let status = upstream.status();
    let raw = upstream.text().await.map_err(map_upstream_error)?;
    if !status.is_success() {
        let mapped_status =
            StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
        return Err(ApiError::typed(
            mapped_status,
            extract_upstream_error_message(&raw, mapped_status),
            "api_error",
            None,
        ));
    }

    let parsed: Value = serde_json::from_str(&raw).map_err(|_| {
        ApiError::typed(
            StatusCode::BAD_GATEWAY,
            "Upstream models response is not valid JSON",
            "api_error",
            None,
        )
    })?;
    let normalized = normalize_models_payload(parsed, &state.cfg.default_model);

    let mut cache = state.models_cache.write().await;
    cache.payload = Some(normalized.clone());
    cache.fetched_at = Some(Instant::now());

    Ok(normalized)
}

fn normalize_models_payload(raw: Value, default_model: &str) -> Value {
    let candidates: Vec<Value> = if let Some(data) = raw.get("data").and_then(Value::as_array) {
        data.to_vec()
    } else if let Some(models) = raw.get("models").and_then(Value::as_array) {
        models.to_vec()
    } else if let Some(list) = raw.as_array() {
        list.to_vec()
    } else {
        Vec::new()
    };

    let mut data: Vec<Value> = candidates
        .iter()
        .filter_map(normalize_model_entry)
        .collect();

    if data.is_empty() {
        data.push(json!({
            "id": default_model,
            "object": "model",
            "created": now_epoch_secs(),
            "owned_by": "taalas",
        }));
    }

    json!({
        "object": "list",
        "data": data,
    })
}

fn normalize_model_entry(entry: &Value) -> Option<Value> {
    match entry {
        Value::String(id) => Some(json!({
            "id": id,
            "object": "model",
            "created": now_epoch_secs(),
            "owned_by": "taalas",
        })),
        Value::Object(obj) => {
            let id = obj
                .get("id")
                .and_then(Value::as_str)
                .or_else(|| obj.get("name").and_then(Value::as_str))
                .or_else(|| obj.get("model").and_then(Value::as_str))?;

            let created = obj
                .get("created")
                .and_then(Value::as_u64)
                .unwrap_or_else(now_epoch_secs);
            let owned_by = obj
                .get("owned_by")
                .and_then(Value::as_str)
                .unwrap_or("taalas");

            Some(json!({
                "id": id,
                "object": "model",
                "created": created,
                "owned_by": owned_by,
            }))
        }
        _ => None,
    }
}

fn build_upstream_payload(request: &Value, cfg: &Config, model: &str) -> Result<Value, ApiError> {
    let (system_prompt_from_messages, normalized_messages) = normalize_messages(
        request
            .get("messages")
            .and_then(Value::as_array)
            .ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, "`messages` is required"))?,
    );

    if normalized_messages.is_empty() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "No usable non-system messages found in request",
        ));
    }

    let passthrough_chat_options = request
        .get("chatOptions")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let passthrough_prompt = passthrough_chat_options
        .get("systemPrompt")
        .and_then(Value::as_str)
        .unwrap_or_default();

    let mut prompt_parts = Vec::new();
    if let Some(prompt) = &cfg.default_system_prompt
        && !prompt.is_empty()
    {
        prompt_parts.push(prompt.clone());
    }
    if !passthrough_prompt.trim().is_empty() {
        prompt_parts.push(passthrough_prompt.to_string());
    }
    if !system_prompt_from_messages.trim().is_empty() {
        prompt_parts.push(system_prompt_from_messages);
    }
    let merged_prompt = prompt_parts.join("\n\n");

    let top_k_from_request = passthrough_chat_options
        .get("topK")
        .and_then(parse_top_k_value);
    let mut chat_options = serde_json::Map::new();
    for (key, value) in passthrough_chat_options {
        if key != "selectedModel" && key != "systemPrompt" && key != "topK" {
            chat_options.insert(key, value);
        }
    }
    chat_options.insert(
        "selectedModel".to_string(),
        Value::String(model.to_string()),
    );
    chat_options.insert("systemPrompt".to_string(), Value::String(merged_prompt));

    let top_k = top_k_from_request.or(cfg.default_top_k);
    if let Some(value) = top_k {
        chat_options.insert("topK".to_string(), Value::Number(value.into()));
    }

    let attachment = request
        .get("attachment")
        .filter(|v| v.is_object())
        .cloned()
        .unwrap_or(Value::Null);

    Ok(json!({
        "messages": normalized_messages,
        "chatOptions": Value::Object(chat_options),
        "attachment": attachment,
    }))
}

fn normalize_messages(messages: &[Value]) -> (String, Vec<Value>) {
    let mut system_prompts: Vec<String> = Vec::new();
    let mut normalized: Vec<Value> = Vec::new();

    for message in messages {
        let Some(obj) = message.as_object() else {
            continue;
        };
        let role = obj
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or("user")
            .to_string();
        let content = extract_text_content(obj.get("content"));
        if content.trim().is_empty() {
            continue;
        }

        if role == "system" {
            system_prompts.push(content);
            continue;
        }

        let mapped_role = if role == "user" || role == "assistant" {
            role.clone()
        } else {
            "user".to_string()
        };
        let mapped_content = if mapped_role == "user" && role != "user" && role != "assistant" {
            format!("[{}] {}", role, content)
        } else {
            content
        };
        normalized.push(json!({
            "id": make_id("msg"),
            "role": mapped_role,
            "content": mapped_content,
        }));
    }

    (system_prompts.join("\n\n"), normalized)
}

fn extract_text_content(content: Option<&Value>) -> String {
    let Some(content) = content else {
        return String::new();
    };
    match content {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| match part {
                Value::String(text) => Some(text.clone()),
                Value::Object(obj) => obj
                    .get("text")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned)
                    .or_else(|| {
                        obj.get("text")
                            .and_then(Value::as_object)
                            .and_then(|nested| nested.get("value"))
                            .and_then(Value::as_str)
                            .map(ToOwned::to_owned)
                    })
                    .or_else(|| {
                        obj.get("input_text")
                            .and_then(Value::as_str)
                            .map(ToOwned::to_owned)
                    }),
                _ => None,
            })
            .collect::<Vec<String>>()
            .join("\n"),
        Value::Object(obj) => obj
            .get("text")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
            .or_else(|| {
                obj.get("value")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned)
            })
            .unwrap_or_default(),
        _ => String::new(),
    }
}

/// Drains the longest valid UTF-8 prefix from `buf`, returning it as a `String` and leaving
/// any trailing incomplete multibyte sequence in `buf` for the next chunk. Genuinely invalid
/// bytes are replaced with U+FFFD and skipped so the stream can always make progress.
fn take_utf8(buf: &mut Vec<u8>) -> String {
    let mut out = String::new();
    loop {
        match std::str::from_utf8(buf) {
            Ok(s) => {
                out.push_str(s);
                buf.clear();
                break;
            }
            Err(err) => {
                let valid = err.valid_up_to();
                if valid > 0 {
                    // Safe: `valid_up_to` is the byte length of a verified-valid prefix.
                    out.push_str(std::str::from_utf8(&buf[..valid]).expect("valid prefix"));
                    buf.drain(..valid);
                }
                match err.error_len() {
                    // Genuinely invalid sequence: emit a replacement and skip it.
                    Some(len) => {
                        out.push('\u{FFFD}');
                        buf.drain(..len);
                    }
                    // Incomplete tail: keep the remaining bytes and wait for more.
                    None => break,
                }
            }
        }
    }
    out
}

fn parse_stats_sentinel(text: &str) -> (String, Option<Value>) {
    let Some(start) = text.rfind(STATS_START) else {
        return (text.to_string(), None);
    };
    let Some(end) = text.rfind(STATS_END) else {
        return (text.to_string(), None);
    };
    if end < start {
        return (text.to_string(), None);
    }

    let before = &text[..start];
    let stats_raw = &text[start + STATS_START.len()..end];
    let after = &text[end + STATS_END.len()..];
    let cleaned = format!("{}{}", before, after);
    let stats = serde_json::from_str::<Value>(stats_raw).ok();
    (cleaned, stats)
}

fn map_finish_reason(stats: Option<&Value>) -> &'static str {
    let reason = stats
        .and_then(|v| v.get("done_reason").and_then(Value::as_str))
        .or_else(|| stats.and_then(|v| v.get("reason").and_then(Value::as_str)))
        .unwrap_or("stop")
        .to_ascii_lowercase();
    if reason.contains("length") || reason.contains("max") {
        "length"
    } else if reason.contains("content_filter") {
        "content_filter"
    } else {
        "stop"
    }
}

fn usage_from_stats(stats: Option<&Value>) -> Option<Value> {
    let stats = stats?;
    let prompt = stats.get("prefill_tokens").and_then(Value::as_u64)?;
    let completion = stats.get("decode_tokens").and_then(Value::as_u64)?;
    let total = stats.get("total_tokens").and_then(Value::as_u64)?;
    Some(json!({
        "prompt_tokens": prompt,
        "completion_tokens": completion,
        "total_tokens": total,
    }))
}

fn stream_openai_response(
    upstream: reqwest::Response,
    completion_id: String,
    created: u64,
    model: String,
    include_usage: bool,
) -> Response {
    let data_stream = stream! {
        let mut upstream_stream = upstream.bytes_stream();
        let mut role_sent = false;
        let mut pending = String::new();
        // Raw bytes that have not yet formed a complete UTF-8 sequence are held here so a
        // multibyte char split across chunk boundaries is not corrupted (see take_utf8).
        let mut byte_buf: Vec<u8> = Vec::new();
        let mut stats: Option<Value> = None;
        let marker_lookbehind = STATS_START.len().saturating_sub(1);

        while let Some(chunk_result) = upstream_stream.next().await {
            let chunk = match chunk_result {
                Ok(chunk) => chunk,
                Err(err) => {
                    tracing::warn!("stream chunk read failed: {}", err);
                    break;
                }
            };
            byte_buf.extend_from_slice(&chunk);
            pending.push_str(&take_utf8(&mut byte_buf));

            loop {
                let parse_state = parse_and_emit_stats_marker(
                    &mut pending,
                    &mut role_sent,
                    &mut stats,
                    &completion_id,
                    created,
                    &model,
                );
                if let Some(output) = parse_state {
                    yield Ok::<OutBytes, std::convert::Infallible>(output);
                } else {
                    break;
                }
            }

            if pending.len() > marker_lookbehind && !pending.contains(STATS_START) {
                let split_at = pending.len() - marker_lookbehind;
                let to_emit = pending[..split_at].to_string();
                pending = pending[split_at..].to_string();
                if !to_emit.is_empty() {
                    let payload = chunk_payload(&completion_id, created, &model, &to_emit, &mut role_sent);
                    yield Ok::<OutBytes, std::convert::Infallible>(sse_line(&payload));
                }
            }
        }

        // Stream ended; surface any trailing incomplete bytes (lossily, as a last resort).
        if !byte_buf.is_empty() {
            pending.push_str(&String::from_utf8_lossy(&byte_buf));
            byte_buf.clear();
        }

        loop {
            let parse_state = parse_and_emit_stats_marker(
                &mut pending,
                &mut role_sent,
                &mut stats,
                &completion_id,
                created,
                &model,
            );
            if let Some(output) = parse_state {
                yield Ok::<OutBytes, std::convert::Infallible>(output);
            } else {
                break;
            }
        }

        if !pending.is_empty() {
            let payload = chunk_payload(&completion_id, created, &model, &pending, &mut role_sent);
            yield Ok::<OutBytes, std::convert::Infallible>(sse_line(&payload));
        }

        let done_payload = json!({
            "id": completion_id,
            "object": "chat.completion.chunk",
            "created": created,
            "model": model,
            "choices": [
                {
                    "index": 0,
                    "delta": {},
                    "finish_reason": map_finish_reason(stats.as_ref()),
                }
            ]
        });
        yield Ok::<OutBytes, std::convert::Infallible>(sse_line(&done_payload));

        if include_usage {
            let usage_payload = json!({
                "id": completion_id,
                "object": "chat.completion.chunk",
                "created": created,
                "model": model,
                "choices": [],
                "usage": usage_from_stats(stats.as_ref()),
            });
            yield Ok::<OutBytes, std::convert::Infallible>(sse_line(&usage_payload));
        }

        yield Ok::<OutBytes, std::convert::Infallible>(OutBytes::from_static(b"data: [DONE]\n\n"));
    };

    let mut response = Response::new(Body::from_stream(data_stream));
    *response.status_mut() = StatusCode::OK;
    response.headers_mut().insert(
        axum::http::header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream; charset=utf-8"),
    );
    response.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        HeaderValue::from_static("no-cache, no-transform"),
    );
    response.headers_mut().insert(
        axum::http::header::CONNECTION,
        HeaderValue::from_static("keep-alive"),
    );
    response
        .headers_mut()
        .insert("x-accel-buffering", HeaderValue::from_static("no"));
    response
}

fn parse_and_emit_stats_marker(
    pending: &mut String,
    role_sent: &mut bool,
    stats: &mut Option<Value>,
    completion_id: &str,
    created: u64,
    model: &str,
) -> Option<OutBytes> {
    let start = pending.find(STATS_START)?;

    let before = pending[..start].to_string();
    if !before.is_empty() {
        let payload = chunk_payload(completion_id, created, model, &before, role_sent);
        *pending = pending[start..].to_string();
        return Some(sse_line(&payload));
    }

    let end = pending[start + STATS_START.len()..].find(STATS_END);
    let Some(rel_end) = end else {
        *pending = pending[start..].to_string();
        return None;
    };
    let end_idx = start + STATS_START.len() + rel_end;
    let stats_raw = pending[start + STATS_START.len()..end_idx].to_string();
    *stats = serde_json::from_str::<Value>(&stats_raw).ok();
    *pending = pending[end_idx + STATS_END.len()..].to_string();
    None
}

fn chunk_payload(
    completion_id: &str,
    created: u64,
    model: &str,
    text: &str,
    role_sent: &mut bool,
) -> Value {
    let delta = if *role_sent {
        json!({ "content": text })
    } else {
        *role_sent = true;
        json!({ "role": "assistant", "content": text })
    };

    json!({
        "id": completion_id,
        "object": "chat.completion.chunk",
        "created": created,
        "model": model,
        "choices": [
            {
                "index": 0,
                "delta": delta,
                "finish_reason": Value::Null,
            }
        ]
    })
}

fn sse_line(payload: &Value) -> OutBytes {
    OutBytes::from(format!("data: {}\n\n", payload))
}

fn require_auth(headers: &HeaderMap, cfg: &Config) -> Result<(), ApiError> {
    let Some(expected) = &cfg.proxy_api_key else {
        return Ok(());
    };
    let token = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(extract_bearer_token);
    if token == Some(expected.as_str()) {
        return Ok(());
    }
    Err(ApiError::typed(
        StatusCode::UNAUTHORIZED,
        "Invalid API key",
        "authentication_error",
        Some("invalid_api_key"),
    ))
}

fn extract_bearer_token(value: &str) -> Option<&str> {
    let (scheme, token) = value.split_once(' ')?;
    if scheme.eq_ignore_ascii_case("bearer") {
        Some(token.trim())
    } else {
        None
    }
}

fn extract_upstream_error_message(raw: &str, status: StatusCode) -> String {
    if raw.trim().is_empty() {
        return format!("Upstream returned {}", status.as_u16());
    }
    serde_json::from_str::<Value>(raw)
        .ok()
        .and_then(|v| {
            v.get("error")
                .and_then(Value::as_str)
                .or_else(|| v.get("message").and_then(Value::as_str))
                .map(ToOwned::to_owned)
        })
        .unwrap_or_else(|| raw.to_string())
}

fn map_upstream_error(err: reqwest::Error) -> ApiError {
    if err.is_timeout() {
        return ApiError::typed(
            StatusCode::GATEWAY_TIMEOUT,
            "Upstream request timed out",
            "api_error",
            Some("upstream_timeout"),
        );
    }
    ApiError::typed(
        StatusCode::BAD_GATEWAY,
        format!("Upstream request failed: {}", err),
        "api_error",
        None,
    )
}

fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn parse_top_k_value(value: &Value) -> Option<u64> {
    match value {
        Value::Number(num) => num.as_u64().filter(|v| *v > 0),
        Value::String(text) => text.trim().parse::<u64>().ok().filter(|v| *v > 0),
        _ => None,
    }
}

fn parse_env_u16(name: &str, default: u16) -> u16 {
    env::var(name)
        .ok()
        .and_then(|v| v.parse::<u16>().ok())
        .unwrap_or(default)
}

fn parse_env_u64(name: &str, default: u64) -> u64 {
    env::var(name)
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(default)
}

fn parse_env_usize(name: &str, default: usize) -> usize {
    env::var(name)
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(default)
}

fn parse_optional_positive_u64(name: &str) -> Option<u64> {
    env::var(name)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|v| *v > 0)
}

fn normalize_base_url(mut url: String) -> String {
    while url.ends_with('/') {
        url.pop();
    }
    url
}

fn normalize_path(path: String) -> String {
    if path.starts_with('/') {
        path
    } else {
        format!("/{}", path)
    }
}

fn non_empty(input: String) -> Option<String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn make_id(prefix: &str) -> String {
    format!("{}-{}", prefix, Uuid::new_v4().simple())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_stats_sentinel() {
        let input =
            "hello<|stats|>{\"prefill_tokens\":1,\"decode_tokens\":2,\"total_tokens\":3}<|/stats|>";
        let (text, stats) = parse_stats_sentinel(input);
        assert_eq!(text, "hello");
        let stats = stats.expect("stats should parse");
        assert_eq!(stats["prefill_tokens"], 1);
        assert_eq!(stats["decode_tokens"], 2);
        assert_eq!(stats["total_tokens"], 3);
    }

    #[test]
    fn take_utf8_handles_split_multibyte() {
        // "é" is 0xC3 0xA9 — feed it one byte at a time across two chunks.
        let mut buf: Vec<u8> = vec![0xC3];
        assert_eq!(take_utf8(&mut buf), "");
        assert_eq!(buf, vec![0xC3]); // incomplete tail retained
        buf.push(0xA9);
        assert_eq!(take_utf8(&mut buf), "é");
        assert!(buf.is_empty());
    }

    #[test]
    fn take_utf8_replaces_invalid_byte() {
        let mut buf: Vec<u8> = vec![b'a', 0xFF, b'b'];
        assert_eq!(take_utf8(&mut buf), "a\u{FFFD}b");
        assert!(buf.is_empty());
    }

    #[test]
    fn normalizes_messages() {
        let messages = vec![
            json!({"role":"system","content":"You are concise"}),
            json!({"role":"user","content":"hello"}),
            json!({"role":"foo","content":"bar"}),
        ];
        let (system, normalized) = normalize_messages(&messages);
        assert_eq!(system, "You are concise");
        assert_eq!(normalized.len(), 2);
        assert_eq!(normalized[0]["role"], "user");
        assert_eq!(normalized[0]["content"], "hello");
        assert_eq!(normalized[1]["content"], "[foo] bar");
    }
}
