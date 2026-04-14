//! Codex API 服务器（透传模式）
//!
//! 提供本地网关入口，做最小处理后将请求直接透传到 ChatGPT Codex 上游。

use bytes::Bytes;
use futures::{SinkExt, StreamExt};
use hyper::{Body, Response};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::convert::Infallible;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock};
use std::time::Duration;
use tokio::sync::RwLock;
use warp::http::{HeaderMap, Method, StatusCode};
use warp::path::FullPath;
use warp::{Filter, Rejection, Reply};

use super::{
    executor::{
        CodexExecutor, CodexWebSocketEvent, CodexWebSocketSession, ForwardMeta, ForwardRequest,
        WebSocketForwardRequest, map_upstream_path,
    },
    logger::RequestLogger,
    models::{CodexError, RequestEvent, RequestLog},
    pool::CodexPool,
    storage::CodexLogStorage,
};
use crate::AppState;
use crate::core::gateway_access::GatewayAccessProfile;
use crate::data::storage::common::traits::AccountStorage;

// ==================== 不支持参数缓存 ====================

const UNSUPPORTED_PARAMS_FILE: &str = "codex_unsupported_params.json";

/// 已知的不支持参数，首次启动时预置
const BUILTIN_UNSUPPORTED_PARAMS: &[&str] = &[
    "max_output_tokens",
    "prompt_cache_retention",
    "safety_identifier",
];
const OVERLAPPING_WEBSOCKET_REQUEST_MESSAGE: &str =
    "Received a new websocket request before the previous request completed";
const WEBSOCKET_TRANSPORT_ERROR_PREFIX: &str = "Upstream websocket transport failed: ";
static CODEX_INCOMING_REQUEST_LOGGING_ENABLED: LazyLock<bool> = LazyLock::new(|| {
    std::env::var("ATM_CODEX_DEBUG_REQUESTS")
        .ok()
        .map(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        .unwrap_or(false)
});

fn should_log_codex_incoming_requests() -> bool {
    *CODEX_INCOMING_REQUEST_LOGGING_ENABLED
}

fn is_builtin_unsupported_param(param: &str) -> bool {
    BUILTIN_UNSUPPORTED_PARAMS.contains(&param)
}

fn builtin_unsupported_params() -> HashSet<String> {
    BUILTIN_UNSUPPORTED_PARAMS
        .iter()
        .map(|param| (*param).to_string())
        .collect()
}

fn persist_dynamic_unsupported_params(file_path: &std::path::Path, params: &HashSet<String>) {
    let mut persisted: Vec<String> = params
        .iter()
        .filter(|param| !is_builtin_unsupported_param(param))
        .cloned()
        .collect();
    persisted.sort();

    if persisted.is_empty() {
        let _ = std::fs::remove_file(file_path);
        return;
    }

    if let Ok(json) = serde_json::to_string_pretty(&persisted) {
        if let Some(parent) = file_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(file_path, json);
    }
}

/// 缓存 ChatGPT Codex 后端不支持的请求参数。
/// 内存中用 HashSet 做快速查询，同时持久化到 JSON 文件，重启后自动恢复。
pub struct UnsupportedParamCache {
    params: RwLock<HashSet<String>>,
    file_path: PathBuf,
}

impl UnsupportedParamCache {
    /// 从 JSON 文件加载已知的不支持参数，文件不存在则用内置列表初始化
    pub fn load(app_data_dir: &std::path::Path) -> Self {
        let file_path = app_data_dir.join(UNSUPPORTED_PARAMS_FILE);
        let persisted_params = if file_path.exists() {
            std::fs::read_to_string(&file_path)
                .ok()
                .and_then(|s| serde_json::from_str::<Vec<String>>(&s).ok())
                .map(|v| v.into_iter().collect::<HashSet<String>>())
                .unwrap_or_default()
        } else {
            HashSet::new()
        };
        let cached_dynamic_params: HashSet<String> = persisted_params
            .iter()
            .filter(|param| !is_builtin_unsupported_param(param))
            .cloned()
            .collect();

        if persisted_params != cached_dynamic_params {
            persist_dynamic_unsupported_params(&file_path, &cached_dynamic_params);
        }

        let mut params = builtin_unsupported_params();
        params.extend(cached_dynamic_params);

        Self {
            params: RwLock::new(params),
            file_path,
        }
    }

    /// 添加一个不支持的参数，同时写入磁盘
    pub async fn add(&self, param: String) {
        let mut set = self.params.write().await;
        if set.insert(param.clone()) {
            println!("[Codex] Caching unsupported param: {}", param);
            persist_dynamic_unsupported_params(&self.file_path, &set);
        }
    }

    /// 从 JSON body 中移除所有已知的不支持参数，返回清理后的 body（None 表示无需修改）
    pub async fn strip_known_params(&self, body: &Bytes) -> Option<Bytes> {
        let set = self.params.read().await;
        if set.is_empty() {
            return None;
        }
        let mut root: Value = serde_json::from_slice(body).ok()?;
        let obj = root.as_object_mut()?;
        let mut modified = false;
        for param in set.iter() {
            if obj.remove(param).is_some() {
                modified = true;
            }
        }
        if modified {
            serde_json::to_vec(&root).ok().map(Bytes::from)
        } else {
            None
        }
    }
}

/// Codex API 服务器
pub struct CodexServer {
    port: u16,
}

impl CodexServer {
    pub fn new(port: u16) -> Self {
        Self { port }
    }

    pub fn port(&self) -> u16 {
        self.port
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct UsageStats {
    input_tokens: i64,
    output_tokens: i64,
    total_tokens: i64,
}

const CODEX_STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(300);

/// Codex API 路由
pub fn codex_routes_from_state(
    state: Arc<AppState>,
) -> impl Filter<Extract = (impl Reply,), Error = Rejection> + Clone {
    let state_filter = warp::any().map(move || state.clone());

    // 健康检查
    let health = warp::path!("health")
        .and(warp::get())
        .and(state_filter.clone())
        .map(|state: Arc<AppState>| {
            warp::reply::json(&serde_json::json!({
                "status": "ok",
                "service": "codex-api",
                "enabled": state.codex_server.lock().unwrap().is_some(),
            }))
        });

    // GET /v1/models
    let models = warp::path!("v1" / "models")
        .and(warp::get())
        .and(state_filter.clone())
        .and_then(|state: Arc<AppState>| async move {
            ensure_codex_enabled(&state)?;
            Result::<_, Rejection>::Ok(warp::reply::json(&get_models()))
        });

    // GET /pool/status
    let pool_status = warp::path!("pool" / "status")
        .and(warp::get())
        .and(state_filter.clone())
        .and_then(|state: Arc<AppState>| async move {
            ensure_codex_enabled(&state)?;
            let (pool, _, _, _) = get_runtime_or_reject(&state)?;
            Result::<_, Rejection>::Ok(warp::reply::json(&pool.status().await))
        });

    let responses_websocket = warp::path::full()
        .and(optional_raw_query())
        .and(warp::header::headers_cloned())
        .and(warp::ws())
        .and(state_filter.clone())
        .and_then(handle_responses_websocket);

    // 统一透传入口：仅处理 /v1/* 与 /backend-api/codex/*
    let passthrough = warp::any()
        .and(warp::path::full())
        .and(warp::method())
        .and(optional_raw_query())
        .and(warp::header::headers_cloned())
        .and(warp::body::content_length_limit(20 * 1024 * 1024))
        .and(warp::body::bytes())
        .and(state_filter)
        .and_then(handle_passthrough);

    health
        .or(models)
        .or(pool_status)
        .or(responses_websocket)
        .or(passthrough)
}

fn optional_raw_query() -> impl Filter<Extract = (Option<String>,), Error = Infallible> + Clone {
    warp::query::raw()
        .map(Some)
        .or(warp::any().map(|| None))
        .unify()
}

async fn handle_passthrough(
    full_path: FullPath,
    method: Method,
    query: Option<String>,
    headers: HeaderMap,
    body: Bytes,
    state: Arc<AppState>,
) -> Result<Box<dyn Reply>, Rejection> {
    let path = full_path.as_str().to_string();
    if should_log_codex_incoming_requests() {
        println!("[Codex Server] Incoming request: {} {}", method, path);
    }
    if !is_supported_proxy_path(&path) {
        return Err(warp::reject::not_found());
    }

    ensure_codex_enabled(&state)?;
    let gateway_profile = validate_api_key(&state, &headers)?;

    let (pool, executor, logger, storage) = get_runtime_or_reject(&state)?;
    let request_format = infer_request_format(&path).to_string();
    let request_model =
        extract_model_from_json_bytes(&body).unwrap_or_else(|| "unknown".to_string());
    let fallback_upstream_path = map_upstream_path(&path).ok();
    let forward_failure_log_metadata = build_upstream_log_metadata(
        Some(path.as_str()),
        fallback_upstream_path.as_deref(),
        None,
        None,
    );

    let is_responses = is_responses_family_path(&path);
    let should_normalize_responses = should_normalize_responses_body(&path);

    let (mut body, stream_forced) = if should_normalize_responses {
        let result = normalize_responses_body(&body);
        (result.body.unwrap_or(body), result.stream_forced)
    } else {
        (body, false)
    };

    // 用缓存移除已知的不支持参数
    if is_responses {
        if let Some(stripped) = state
            .codex_unsupported_params
            .strip_known_params(&body)
            .await
        {
            body = stripped;
        }
    }

    // 最多重试 MAX_UNSUPPORTED_PARAM_RETRIES 次以处理未知的不支持参数
    const MAX_UNSUPPORTED_PARAM_RETRIES: usize = 5;
    let mut retries = 0;

    loop {
        let forward_request = ForwardRequest {
            method: method.clone(),
            path: path.clone(),
            query: query.clone(),
            headers: headers.clone(),
            body: body.clone(),
            format: request_format.clone(),
            model: request_model.clone(),
        };

        let (upstream_response, meta) = match executor.forward(forward_request).await {
            Ok(ok) => ok,
            Err(err) => {
                let is_no_account = matches!(err, CodexError::NoAvailableAccount);
                let err_text = err.to_string();
                add_failed_log(
                    logger.clone(),
                    storage.clone(),
                    &request_model,
                    &request_format,
                    err_text.clone(),
                    Some(&forward_failure_log_metadata),
                    gateway_profile.as_ref(),
                )
                .await;

                let rejection = if is_no_account {
                    CodexRejection::NoAvailableAccount
                } else {
                    CodexRejection::ExecutionError(err_text)
                };
                return Err(warp::reject::custom(rejection));
            }
        };

        let upstream_status = StatusCode::from_u16(upstream_response.status().as_u16())
            .unwrap_or(StatusCode::BAD_GATEWAY);
        let upstream_headers = upstream_response.headers().clone();
        let upstream_log_metadata = build_upstream_log_metadata(
            Some(meta.request_path.as_str()),
            Some(meta.upstream_path.as_str()),
            Some(upstream_status),
            Some(&upstream_headers),
        );

        // 如果是 402/403，异步更新数据库中的 forbidden 状态
        if upstream_status == StatusCode::PAYMENT_REQUIRED
            || upstream_status == StatusCode::FORBIDDEN
        {
            let state_clone = state.clone();
            let account_id = meta.account_id.clone();
            tokio::spawn(async move {
                mark_account_forbidden(&state_clone, &account_id).await;
            });
        }

        // 对于非流式响应，检查是否包含 "Unsupported parameter" 错误并自动重试
        if is_responses
            && retries < MAX_UNSUPPORTED_PARAM_RETRIES
            && !is_event_stream(&upstream_headers, &path)
        {
            let peek_bytes = match upstream_response.bytes().await {
                Ok(b) => b,
                Err(err) => {
                    pool.record_failure(&meta.account_id, None).await;
                    let err_text = format!("Failed to read upstream response body: {}", err);
                    add_failed_log(
                        logger,
                        storage,
                        &request_model,
                        &request_format,
                        err_text.clone(),
                        Some(&upstream_log_metadata),
                        gateway_profile.as_ref(),
                    )
                    .await;
                    return Err(warp::reject::custom(CodexRejection::ExecutionError(
                        err_text,
                    )));
                }
            };

            if let Some(param) = extract_unsupported_param(&peek_bytes) {
                println!(
                    "[Codex] Upstream rejected unsupported param '{}', stripping and retrying ({}/{})",
                    param,
                    retries + 1,
                    MAX_UNSUPPORTED_PARAM_RETRIES
                );
                state.codex_unsupported_params.add(param.clone()).await;
                body = remove_json_key(&body, &param);
                retries += 1;
                continue;
            }

            // 不是不支持参数的错误，正常返回
            let usage = extract_usage_from_json_bytes(&peek_bytes);
            if upstream_status.is_success() && usage.total_tokens > 0 {
                pool.record_usage(&meta.account_id, usage.total_tokens)
                    .await;
            }

            let log_model = if request_model == "unknown" {
                extract_model_from_json_bytes(&peek_bytes).unwrap_or(request_model)
            } else {
                request_model
            };
            let error_message = if upstream_status.is_success() {
                None
            } else {
                extract_error_message(&peek_bytes)
            };
            let log = build_request_log(
                &meta,
                log_model,
                if upstream_status.is_success() {
                    "success"
                } else {
                    "error"
                },
                usage,
                error_message,
                Some(&upstream_log_metadata),
                gateway_profile.as_ref(),
            );
            record_log(logger, storage, log).await;

            let response = build_buffered_response(upstream_status, &upstream_headers, peek_bytes)
                .map_err(|e| warp::reject::custom(CodexRejection::InternalError(e.to_string())))?;
            return Ok(Box::new(response) as Box<dyn Reply>);
        }

        // 流式响应或非 responses 格式
        if is_event_stream(&upstream_headers, &path) {
            if stream_forced {
                let response = destream_responses_sse(
                    upstream_status,
                    upstream_response,
                    pool,
                    logger,
                    storage,
                    meta,
                    request_model,
                    upstream_log_metadata.clone(),
                    gateway_profile.clone(),
                )
                .await
                .map_err(|e| warp::reject::custom(CodexRejection::InternalError(e)))?;
                return Ok(Box::new(response) as Box<dyn Reply>);
            }

            let response = build_streaming_response_with_metrics(
                upstream_status,
                &upstream_headers,
                upstream_response,
                pool,
                logger,
                storage,
                meta,
                request_model,
                upstream_log_metadata.clone(),
                gateway_profile.clone(),
            )
            .map_err(|e| warp::reject::custom(CodexRejection::InternalError(e.to_string())))?;
            return Ok(Box::new(response) as Box<dyn Reply>);
        }

        let upstream_bytes = match upstream_response.bytes().await {
            Ok(bytes) => bytes,
            Err(err) => {
                pool.record_failure(&meta.account_id, None).await;
                let err_text = format!("Failed to read upstream response body: {}", err);
                add_failed_log(
                    logger,
                    storage,
                    &request_model,
                    &request_format,
                    err_text.clone(),
                    Some(&upstream_log_metadata),
                    gateway_profile.as_ref(),
                )
                .await;
                return Err(warp::reject::custom(CodexRejection::ExecutionError(
                    err_text,
                )));
            }
        };

        let usage = extract_usage_from_json_bytes(&upstream_bytes);
        if upstream_status.is_success() && usage.total_tokens > 0 {
            pool.record_usage(&meta.account_id, usage.total_tokens)
                .await;
        }

        let log_model = if request_model == "unknown" {
            extract_model_from_json_bytes(&upstream_bytes).unwrap_or(request_model)
        } else {
            request_model
        };
        let error_message = if upstream_status.is_success() {
            None
        } else {
            extract_error_message(&upstream_bytes)
        };
        let log = build_request_log(
            &meta,
            log_model,
            if upstream_status.is_success() {
                "success"
            } else {
                "error"
            },
            usage,
            error_message,
            Some(&upstream_log_metadata),
            gateway_profile.as_ref(),
        );
        record_log(logger, storage, log).await;

        let response = build_buffered_response(upstream_status, &upstream_headers, upstream_bytes)
            .map_err(|e| warp::reject::custom(CodexRejection::InternalError(e.to_string())))?;
        return Ok(Box::new(response) as Box<dyn Reply>);
    }
}

async fn handle_responses_websocket(
    full_path: FullPath,
    query: Option<String>,
    headers: HeaderMap,
    ws: warp::ws::Ws,
    state: Arc<AppState>,
) -> Result<Box<dyn Reply>, Rejection> {
    let path = full_path.as_str().to_string();
    if should_log_codex_incoming_requests() {
        println!("[Codex Server] Incoming websocket upgrade: {}", path);
    }

    if !is_supported_websocket_proxy_path(&path) {
        return Err(warp::reject::not_found());
    }

    ensure_codex_enabled(&state)?;
    let gateway_profile = validate_api_key(&state, &headers)?;
    let (pool, executor, logger, storage) = get_runtime_or_reject(&state)?;
    let request_format = infer_websocket_request_format(&path).to_string();
    let fallback_upstream_path = map_upstream_path(&path).ok();
    let failure_log_metadata = build_upstream_log_metadata(
        Some(path.as_str()),
        fallback_upstream_path.as_deref(),
        Some(StatusCode::SWITCHING_PROTOCOLS),
        None,
    );

    let connect_request = WebSocketForwardRequest {
        path: path.clone(),
        query,
        headers: headers.clone(),
    };

    let (session, handshake_headers) = match executor.connect_websocket(connect_request).await {
        Ok(result) => result,
        Err(err) => {
            let is_no_account = matches!(err, CodexError::NoAvailableAccount);
            let err_text = err.to_string();

            add_failed_log(
                logger,
                storage,
                "unknown",
                &request_format,
                err_text.clone(),
                Some(&failure_log_metadata),
                gateway_profile.as_ref(),
            )
            .await;

            let rejection = if is_no_account {
                CodexRejection::NoAvailableAccount
            } else {
                CodexRejection::ExecutionError(err_text)
            };
            return Err(warp::reject::custom(rejection));
        }
    };

    let upstream_log_metadata = build_upstream_log_metadata(
        Some(path.as_str()),
        Some(session.upstream_path()),
        Some(StatusCode::SWITCHING_PROTOCOLS),
        Some(&handshake_headers),
    );

    let mut response = ws
        .on_upgrade(move |socket| async move {
            relay_responses_websocket(
                socket,
                session,
                pool,
                logger,
                storage,
                request_format,
                upstream_log_metadata,
                gateway_profile,
            )
            .await;
        })
        .into_response();

    for (name, value) in handshake_headers.iter() {
        response.headers_mut().insert(name, value.clone());
    }

    Ok(Box::new(response) as Box<dyn Reply>)
}

#[derive(Default)]
struct WebSocketRequestTracker {
    pending: Option<TrackedWebSocketRequest>,
    last_model: Option<String>,
}

struct TrackedWebSocketRequest {
    meta: ForwardMeta,
    next_event_sequence: i64,
}

struct TrackedWebSocketOutcome {
    meta: ForwardMeta,
    model: String,
    status: &'static str,
    usage: UsageStats,
    error_message: Option<String>,
    upstream_log_metadata: UpstreamLogMetadata,
}

struct DownstreamWebSocketRequestMetadata {
    request_type: String,
    explicit_model: Option<String>,
}

impl DownstreamWebSocketRequestMetadata {
    fn is_responses_request(&self) -> bool {
        matches!(
            self.request_type.as_str(),
            "response.create" | "response.append"
        )
    }

    fn resolved_model(&self, last_model: Option<&str>) -> String {
        resolve_websocket_request_model(self.explicit_model.as_deref(), last_model)
    }
}

#[derive(Default)]
struct ResponsesWebSocketRequestNormalizer {
    last_request: Option<Value>,
    last_response_output: Vec<Value>,
}

impl ResponsesWebSocketRequestNormalizer {
    fn normalize_request(&mut self, payload: &[u8]) -> Result<Vec<u8>, String> {
        let root = serde_json::from_slice::<Value>(payload)
            .map_err(|_| "Invalid downstream websocket JSON payload".to_string())?;

        let request_type = root
            .get("type")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();

        let normalized = match request_type {
            "response.create" => {
                if let Some(last_request) = self.last_request.as_ref() {
                    normalize_subsequent_websocket_request(
                        root,
                        last_request,
                        &self.last_response_output,
                    )?
                } else {
                    normalize_initial_websocket_request(root)?
                }
            }
            "response.append" => {
                let Some(last_request) = self.last_request.as_ref() else {
                    return Err("Websocket request received before response.create".to_string());
                };
                normalize_subsequent_websocket_request(
                    root,
                    last_request,
                    &self.last_response_output,
                )?
            }
            other => {
                return Err(format!(
                    "Unsupported websocket request type: {}",
                    if other.is_empty() { "<missing>" } else { other }
                ));
            }
        };

        let body = serde_json::to_vec(&normalized)
            .map_err(|err| format!("Failed to serialize websocket request: {}", err))?;
        self.last_request = Some(normalized);
        Ok(body)
    }

    fn record_response_payload(&mut self, payload: &[u8]) {
        if let Some(output) = extract_completed_websocket_output(payload) {
            self.last_response_output = output;
        }
    }
}

impl WebSocketRequestTracker {
    fn has_pending(&self) -> bool {
        self.pending.is_some()
    }

    fn start_request(
        &mut self,
        session: &CodexWebSocketSession,
        request_format: &str,
        request_model: String,
        upstream_log_metadata: &UpstreamLogMetadata,
    ) -> Option<TrackedWebSocketOutcome> {
        if request_model != "unknown" {
            self.last_model = Some(request_model.clone());
        }

        let previous = self.pending.replace(TrackedWebSocketRequest {
            meta: ForwardMeta {
                request_id: uuid::Uuid::new_v4().to_string(),
                account_id: session.account_id().to_string(),
                account_email: session.account_email().to_string(),
                format: request_format.to_string(),
                model: request_model,
                request_path: session.request_path().to_string(),
                upstream_path: session.upstream_path().to_string(),
                started_at: std::time::Instant::now(),
            },
            next_event_sequence: 0,
        });

        previous.map(|request| TrackedWebSocketOutcome {
            model: request.meta.model.clone(),
            meta: request.meta,
            status: "error",
            usage: UsageStats::default(),
            error_message: Some(OVERLAPPING_WEBSOCKET_REQUEST_MESSAGE.to_string()),
            upstream_log_metadata: upstream_log_metadata.clone(),
        })
    }

    fn overlap_outcome(
        &self,
        session: &CodexWebSocketSession,
        request_format: &str,
        request_model: String,
        upstream_log_metadata: &UpstreamLogMetadata,
    ) -> TrackedWebSocketOutcome {
        TrackedWebSocketOutcome {
            meta: ForwardMeta {
                request_id: uuid::Uuid::new_v4().to_string(),
                account_id: session.account_id().to_string(),
                account_email: session.account_email().to_string(),
                format: request_format.to_string(),
                model: request_model.clone(),
                request_path: session.request_path().to_string(),
                upstream_path: session.upstream_path().to_string(),
                started_at: std::time::Instant::now(),
            },
            model: request_model,
            status: "error",
            usage: UsageStats::default(),
            error_message: Some(OVERLAPPING_WEBSOCKET_REQUEST_MESSAGE.to_string()),
            upstream_log_metadata: upstream_log_metadata.clone(),
        }
    }

    fn record_pending_event(
        &mut self,
        stage: &str,
        source: &str,
        status: &str,
        event_type: Option<String>,
        message: String,
        upstream_log_metadata: &UpstreamLogMetadata,
    ) -> Option<RequestEvent> {
        let request = self.pending.as_mut()?;
        let sequence = request.next_event_sequence;
        request.next_event_sequence += 1;

        Some(build_request_event(
            &request.meta,
            sequence,
            stage,
            source,
            status,
            event_type,
            message,
            Some(upstream_log_metadata),
        ))
    }

    fn finish_with_payload(
        &mut self,
        payload: &[u8],
        upstream_log_metadata: &UpstreamLogMetadata,
    ) -> Option<TrackedWebSocketOutcome> {
        let value = serde_json::from_slice::<Value>(payload).ok()?;
        let event_type = value.get("type").and_then(Value::as_str);
        if !is_terminal_websocket_event(event_type) {
            return None;
        }

        let request = self.pending.take()?;
        let payload_bytes = Bytes::copy_from_slice(payload);
        let error_message = extract_sse_error_message(&value);
        let status = if matches!(event_type, Some("response.completed")) && error_message.is_none()
        {
            "success"
        } else {
            "error"
        };

        let model = if request.meta.model == "unknown" {
            extract_model_from_json_bytes(&payload_bytes).unwrap_or(request.meta.model.clone())
        } else {
            request.meta.model.clone()
        };

        Some(TrackedWebSocketOutcome {
            meta: request.meta,
            model,
            status,
            usage: extract_usage_from_json_bytes(&payload_bytes),
            error_message,
            upstream_log_metadata: upstream_log_metadata.clone(),
        })
    }

    fn on_upstream_disconnect(
        &mut self,
        message: String,
        upstream_log_metadata: &UpstreamLogMetadata,
    ) -> Option<TrackedWebSocketOutcome> {
        self.take_pending_outcome("error", message, upstream_log_metadata)
    }

    fn cancel_pending(
        &mut self,
        message: String,
        upstream_log_metadata: &UpstreamLogMetadata,
    ) -> Option<TrackedWebSocketOutcome> {
        self.take_pending_outcome("cancelled", message, upstream_log_metadata)
    }

    fn take_pending_outcome(
        &mut self,
        status: &'static str,
        message: String,
        upstream_log_metadata: &UpstreamLogMetadata,
    ) -> Option<TrackedWebSocketOutcome> {
        let request = self.pending.take()?;
        Some(TrackedWebSocketOutcome {
            model: request.meta.model.clone(),
            meta: request.meta,
            status,
            usage: UsageStats::default(),
            error_message: Some(message),
            upstream_log_metadata: upstream_log_metadata.clone(),
        })
    }
}

async fn relay_responses_websocket(
    downstream: warp::ws::WebSocket,
    mut session: CodexWebSocketSession,
    pool: Arc<CodexPool>,
    logger: Arc<RwLock<RequestLogger>>,
    storage: Option<Arc<CodexLogStorage>>,
    request_format: String,
    upstream_log_metadata: UpstreamLogMetadata,
    gateway_profile: Option<GatewayAccessProfile>,
) {
    let (mut downstream_tx, mut downstream_rx) = downstream.split();
    let mut tracker = WebSocketRequestTracker::default();
    let mut normalizer = ResponsesWebSocketRequestNormalizer::default();

    loop {
        if session.has_active_connection() {
            tokio::select! {
                downstream_message = downstream_rx.next() => {
                    let should_continue = handle_downstream_websocket_message(
                        downstream_message,
                        &mut downstream_tx,
                        &mut session,
                        &mut tracker,
                        &mut normalizer,
                        pool.clone(),
                        logger.clone(),
                        storage.clone(),
                        &request_format,
                        &upstream_log_metadata,
                        gateway_profile.as_ref(),
                    ).await;

                    if !should_continue {
                        break;
                    }
                }
                upstream_event = session.next_event() => {
                    let should_continue = handle_upstream_websocket_event(
                        upstream_event,
                        &mut downstream_tx,
                        &mut session,
                        &mut tracker,
                        &mut normalizer,
                        pool.clone(),
                        logger.clone(),
                        storage.clone(),
                        &upstream_log_metadata,
                        gateway_profile.as_ref(),
                    ).await;

                    if !should_continue {
                        break;
                    }
                }
            }
        } else {
            let should_continue = handle_downstream_websocket_message(
                downstream_rx.next().await,
                &mut downstream_tx,
                &mut session,
                &mut tracker,
                &mut normalizer,
                pool.clone(),
                logger.clone(),
                storage.clone(),
                &request_format,
                &upstream_log_metadata,
                gateway_profile.as_ref(),
            )
            .await;

            if !should_continue {
                break;
            }
        }
    }

    session.close().await;
}

async fn handle_downstream_websocket_message(
    downstream_message: Option<Result<warp::ws::Message, warp::Error>>,
    downstream_tx: &mut futures::stream::SplitSink<warp::ws::WebSocket, warp::ws::Message>,
    session: &mut CodexWebSocketSession,
    tracker: &mut WebSocketRequestTracker,
    normalizer: &mut ResponsesWebSocketRequestNormalizer,
    pool: Arc<CodexPool>,
    logger: Arc<RwLock<RequestLogger>>,
    storage: Option<Arc<CodexLogStorage>>,
    request_format: &str,
    upstream_log_metadata: &UpstreamLogMetadata,
    gateway_profile: Option<&GatewayAccessProfile>,
) -> bool {
    let message = match downstream_message {
        Some(Ok(message)) => message,
        Some(Err(err)) => {
            let error_message = format!("Downstream websocket read failed: {}", err);
            record_request_event(
                storage.clone(),
                tracker.record_pending_event(
                    "downstream_disconnect",
                    "downstream",
                    "error",
                    Some("downstream.read_error".to_string()),
                    error_message.clone(),
                    upstream_log_metadata,
                ),
            )
            .await;
            if let Some(outcome) = tracker.cancel_pending(error_message, upstream_log_metadata) {
                record_websocket_outcome(pool, logger, storage, outcome, gateway_profile).await;
            }
            return false;
        }
        None => {
            let error_message = "Downstream websocket disconnected".to_string();
            record_request_event(
                storage.clone(),
                tracker.record_pending_event(
                    "downstream_disconnect",
                    "downstream",
                    "cancelled",
                    Some("downstream.closed".to_string()),
                    error_message.clone(),
                    upstream_log_metadata,
                ),
            )
            .await;
            if let Some(outcome) = tracker.cancel_pending(error_message, upstream_log_metadata) {
                record_websocket_outcome(pool, logger, storage, outcome, gateway_profile).await;
            }
            return false;
        }
    };

    if message.is_ping() {
        return downstream_tx
            .send(warp::ws::Message::pong(message.as_bytes().to_vec()))
            .await
            .is_ok();
    }

    if message.is_pong() {
        return true;
    }

    if message.is_close() {
        let error_message = "Downstream websocket closed before request completed".to_string();
        record_request_event(
            storage.clone(),
            tracker.record_pending_event(
                "downstream_disconnect",
                "downstream",
                "cancelled",
                Some("downstream.close_frame".to_string()),
                error_message.clone(),
                upstream_log_metadata,
            ),
        )
        .await;
        if let Some(outcome) = tracker.cancel_pending(error_message, upstream_log_metadata) {
            record_websocket_outcome(pool, logger, storage, outcome, gateway_profile).await;
        }
        return false;
    }

    if message.is_text() || message.is_binary() {
        let request_metadata = match inspect_downstream_websocket_request(message.as_bytes()) {
            Ok(metadata) => metadata,
            Err(err) => {
                let error_payload = build_websocket_error_event(&err);
                return downstream_tx
                    .send(warp::ws::Message::text(error_payload))
                    .await
                    .is_ok();
            }
        };
        let request_model = request_metadata.resolved_model(tracker.last_model.as_deref());

        let normalized_payload = match normalize_downstream_websocket_request(
            tracker,
            normalizer,
            &request_metadata,
            message.as_bytes(),
        ) {
            Ok(payload) => payload,
            Err(err) => {
                if err == OVERLAPPING_WEBSOCKET_REQUEST_MESSAGE {
                    let outcome = tracker.overlap_outcome(
                        session,
                        request_format,
                        request_model.clone(),
                        upstream_log_metadata,
                    );
                    record_request_event(
                        storage.clone(),
                        Some(build_request_event(
                            &outcome.meta,
                            0,
                            "request_rejected",
                            "downstream",
                            "error",
                            Some("request.rejected.overlap".to_string()),
                            OVERLAPPING_WEBSOCKET_REQUEST_MESSAGE.to_string(),
                            Some(upstream_log_metadata),
                        )),
                    )
                    .await;
                    record_websocket_outcome(
                        pool.clone(),
                        logger.clone(),
                        storage.clone(),
                        outcome,
                        gateway_profile,
                    )
                    .await;
                }

                let error_payload = build_websocket_error_event(&err);
                return downstream_tx
                    .send(warp::ws::Message::text(error_payload))
                    .await
                    .is_ok();
            }
        };

        if let Some(outcome) = tracker.start_request(
            session,
            request_format,
            request_model.clone(),
            upstream_log_metadata,
        ) {
            record_websocket_outcome(
                pool.clone(),
                logger.clone(),
                storage.clone(),
                outcome,
                gateway_profile,
            )
            .await;
        }
        record_request_event(
            storage.clone(),
            tracker.record_pending_event(
                "request_received",
                "downstream",
                "info",
                Some(request_metadata.request_type.clone()),
                "Downstream websocket request accepted".to_string(),
                upstream_log_metadata,
            ),
        )
        .await;
        record_request_event(
            storage.clone(),
            tracker.record_pending_event(
                "request_normalized",
                "normalizer",
                "success",
                Some(request_metadata.request_type.clone()),
                "Downstream websocket request normalized".to_string(),
                upstream_log_metadata,
            ),
        )
        .await;

        let request_type = request_metadata.request_type.clone();
        let send_result = if message.is_text() {
            match String::from_utf8(normalized_payload.clone()) {
                Ok(text) => session.send_text(text).await,
                Err(_) => Err("Normalized websocket text payload is not valid UTF-8".to_string()),
            }
        } else {
            session.send_binary(normalized_payload).await
        };

        match send_result {
            Ok(send_outcome) => {
                if send_outcome.reconnected {
                    record_request_event(
                        storage.clone(),
                        tracker.record_pending_event(
                            "upstream_reconnect",
                            "upstream",
                            "success",
                            Some(request_type.clone()),
                            format!(
                                "Re-established upstream websocket connection before forwarding {}",
                                request_type
                            ),
                            upstream_log_metadata,
                        ),
                    )
                    .await;
                }

                record_request_event(
                    storage.clone(),
                    tracker.record_pending_event(
                        "upstream_send",
                        "upstream",
                        "success",
                        Some(request_type),
                        "Forwarded websocket request to upstream".to_string(),
                        upstream_log_metadata,
                    ),
                )
                .await;
            }
            Err(err) => {
                record_request_event(
                    storage.clone(),
                    tracker.record_pending_event(
                        "upstream_send",
                        "upstream",
                        "error",
                        Some("upstream.send_failed".to_string()),
                        format!("Failed to forward websocket request to upstream: {}", err),
                        upstream_log_metadata,
                    ),
                )
                .await;
                if let Some(outcome) =
                    tracker.on_upstream_disconnect(err.clone(), upstream_log_metadata)
                {
                    record_websocket_outcome(
                        pool.clone(),
                        logger.clone(),
                        storage.clone(),
                        outcome,
                        gateway_profile,
                    )
                    .await;
                }

                let error_payload = build_websocket_error_event(&err);
                return downstream_tx
                    .send(warp::ws::Message::text(error_payload))
                    .await
                    .is_ok();
            }
        }
    }

    true
}

async fn handle_upstream_websocket_event(
    upstream_event: Option<CodexWebSocketEvent>,
    downstream_tx: &mut futures::stream::SplitSink<warp::ws::WebSocket, warp::ws::Message>,
    session: &mut CodexWebSocketSession,
    tracker: &mut WebSocketRequestTracker,
    normalizer: &mut ResponsesWebSocketRequestNormalizer,
    pool: Arc<CodexPool>,
    logger: Arc<RwLock<RequestLogger>>,
    storage: Option<Arc<CodexLogStorage>>,
    upstream_log_metadata: &UpstreamLogMetadata,
    gateway_profile: Option<&GatewayAccessProfile>,
) -> bool {
    let Some(upstream_event) = upstream_event else {
        return true;
    };

    match upstream_event {
        CodexWebSocketEvent::Text(payload) => {
            normalizer.record_response_payload(payload.as_bytes());
            record_request_event(
                storage.clone(),
                inspect_terminal_websocket_payload(payload.as_bytes()).and_then(
                    |(event_type, status, message)| {
                        tracker.record_pending_event(
                            "upstream_terminal",
                            "upstream",
                            status,
                            Some(event_type),
                            message,
                            upstream_log_metadata,
                        )
                    },
                ),
            )
            .await;
            if let Some(outcome) =
                tracker.finish_with_payload(payload.as_bytes(), upstream_log_metadata)
            {
                record_websocket_outcome(
                    pool.clone(),
                    logger.clone(),
                    storage.clone(),
                    outcome,
                    gateway_profile,
                )
                .await;
            }

            downstream_tx
                .send(warp::ws::Message::text(payload))
                .await
                .is_ok()
        }
        CodexWebSocketEvent::Binary(payload) => {
            normalizer.record_response_payload(&payload);
            record_request_event(
                storage.clone(),
                inspect_terminal_websocket_payload(&payload).and_then(
                    |(event_type, status, message)| {
                        tracker.record_pending_event(
                            "upstream_terminal",
                            "upstream",
                            status,
                            Some(event_type),
                            message,
                            upstream_log_metadata,
                        )
                    },
                ),
            )
            .await;
            if let Some(outcome) = tracker.finish_with_payload(&payload, upstream_log_metadata) {
                record_websocket_outcome(
                    pool.clone(),
                    logger.clone(),
                    storage.clone(),
                    outcome,
                    gateway_profile,
                )
                .await;
            }

            downstream_tx
                .send(warp::ws::Message::binary(payload))
                .await
                .is_ok()
        }
        CodexWebSocketEvent::Closed(reason) => {
            if let Some(message) = reason.or_else(|| Some("Upstream websocket closed".to_string()))
            {
                record_request_event(
                    storage.clone(),
                    tracker.record_pending_event(
                        "upstream_disconnect",
                        "upstream",
                        "error",
                        Some("upstream.closed".to_string()),
                        message.clone(),
                        upstream_log_metadata,
                    ),
                )
                .await;
                if let Some(outcome) =
                    tracker.on_upstream_disconnect(message.clone(), upstream_log_metadata)
                {
                    record_websocket_outcome(
                        pool.clone(),
                        logger.clone(),
                        storage.clone(),
                        outcome,
                        gateway_profile,
                    )
                    .await;

                    let error_payload = build_websocket_error_event(&message);
                    if downstream_tx
                        .send(warp::ws::Message::text(error_payload))
                        .await
                        .is_err()
                    {
                        session.close().await;
                        return false;
                    }
                }
            }

            true
        }
        CodexWebSocketEvent::Error(message) => {
            record_request_event(
                storage.clone(),
                tracker.record_pending_event(
                    "upstream_disconnect",
                    "upstream",
                    "error",
                    Some("upstream.error".to_string()),
                    message.clone(),
                    upstream_log_metadata,
                ),
            )
            .await;
            if let Some(outcome) =
                tracker.on_upstream_disconnect(message.clone(), upstream_log_metadata)
            {
                record_websocket_outcome(
                    pool.clone(),
                    logger.clone(),
                    storage.clone(),
                    outcome,
                    gateway_profile,
                )
                .await;

                let error_payload = build_websocket_error_event(&message);
                if downstream_tx
                    .send(warp::ws::Message::text(error_payload))
                    .await
                    .is_err()
                {
                    session.close().await;
                    return false;
                }
            }

            true
        }
    }
}

async fn record_websocket_outcome(
    pool: Arc<CodexPool>,
    logger: Arc<RwLock<RequestLogger>>,
    storage: Option<Arc<CodexLogStorage>>,
    outcome: TrackedWebSocketOutcome,
    gateway_profile: Option<&GatewayAccessProfile>,
) {
    if outcome.status == "success" && outcome.usage.total_tokens > 0 {
        pool.record_usage(&outcome.meta.account_id, outcome.usage.total_tokens)
            .await;
    }

    let log = build_request_log(
        &outcome.meta,
        outcome.model,
        outcome.status,
        outcome.usage,
        outcome.error_message,
        Some(&outcome.upstream_log_metadata),
        gateway_profile,
    );
    record_log(logger, storage, log).await;
}

fn is_terminal_websocket_event(event_type: Option<&str>) -> bool {
    matches!(event_type, Some("response.completed" | "error"))
        || event_type.is_some_and(|kind| kind.ends_with(".failed"))
}

fn inspect_terminal_websocket_payload(payload: &[u8]) -> Option<(String, &'static str, String)> {
    let value = serde_json::from_slice::<Value>(payload).ok()?;
    let event_type = value.get("type").and_then(Value::as_str)?.trim();
    if event_type.is_empty() || !is_terminal_websocket_event(Some(event_type)) {
        return None;
    }

    let error_message = extract_sse_error_message(&value);
    let status = if event_type == "response.completed" && error_message.is_none() {
        "success"
    } else {
        "error"
    };

    let message = error_message.unwrap_or_else(|| match status {
        "success" => "Upstream websocket request completed".to_string(),
        _ => format!("Upstream websocket returned terminal event: {}", event_type),
    });

    Some((event_type.to_string(), status, message))
}

fn build_websocket_error_event(message: &str) -> String {
    json!({
        "type": "error",
        "error": {
            "message": message,
        }
    })
    .to_string()
}

fn inspect_downstream_websocket_request(
    payload: &[u8],
) -> Result<DownstreamWebSocketRequestMetadata, String> {
    let root = serde_json::from_slice::<Value>(payload)
        .map_err(|_| "Invalid downstream websocket JSON payload".to_string())?;

    Ok(DownstreamWebSocketRequestMetadata {
        request_type: root
            .get("type")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default()
            .to_string(),
        explicit_model: extract_explicit_model_from_json_value(&root),
    })
}

fn normalize_downstream_websocket_request(
    tracker: &WebSocketRequestTracker,
    normalizer: &mut ResponsesWebSocketRequestNormalizer,
    request_metadata: &DownstreamWebSocketRequestMetadata,
    payload: &[u8],
) -> Result<Vec<u8>, String> {
    if tracker.has_pending() && request_metadata.is_responses_request() {
        return Err(OVERLAPPING_WEBSOCKET_REQUEST_MESSAGE.to_string());
    }

    normalizer.normalize_request(payload)
}

fn normalize_initial_websocket_request(root: Value) -> Result<Value, String> {
    let mut root = normalize_websocket_request_envelope(root)?;
    let Some(obj) = root.as_object_mut() else {
        return Err("Websocket request payload must be a JSON object".to_string());
    };

    ensure_websocket_request_input_array(obj, true)?;

    let model = obj
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    if model.is_empty() {
        return Err("Missing model in response.create request".to_string());
    }

    Ok(root)
}

fn normalize_subsequent_websocket_request(
    root: Value,
    last_request: &Value,
    last_response_output: &[Value],
) -> Result<Value, String> {
    let mut root = normalize_websocket_request_envelope(root)?;
    let Some(obj) = root.as_object_mut() else {
        return Err("Websocket request payload must be a JSON object".to_string());
    };

    ensure_websocket_request_input_array(obj, false)?;

    if should_replace_websocket_transcript(obj) {
        inherit_request_defaults(obj, last_request);
        return Ok(root);
    }

    let has_previous_response_id = obj
        .get("previous_response_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .is_some_and(|value| !value.is_empty());

    inherit_request_defaults(obj, last_request);

    if has_previous_response_id {
        return Ok(root);
    }

    let Some(next_input) = obj.get("input").and_then(Value::as_array) else {
        return Err("Websocket request requires array field: input".to_string());
    };

    let mut merged_input = last_request
        .get("input")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    merged_input.extend(last_response_output.iter().cloned());
    merged_input.extend(next_input.iter().cloned());
    dedupe_function_calls_by_call_id(&mut merged_input);
    obj.insert("input".to_string(), Value::Array(merged_input));
    obj.remove("previous_response_id");

    Ok(root)
}

fn normalize_websocket_request_envelope(root: Value) -> Result<Value, String> {
    let Some(_obj) = root.as_object() else {
        return Err("Websocket request payload must be a JSON object".to_string());
    };

    Ok(root)
}

fn ensure_websocket_request_input_array(
    obj: &mut serde_json::Map<String, Value>,
    allow_missing: bool,
) -> Result<(), String> {
    match obj.get("input") {
        Some(Value::String(text)) => {
            let text = text.clone();
            obj.insert(
                "input".to_string(),
                json!([{
                    "role": "user",
                    "content": [{"type": "input_text", "text": text}]
                }]),
            );
            Ok(())
        }
        Some(Value::Array(_)) => Ok(()),
        Some(_) => Err("Websocket request requires array field: input".to_string()),
        None if allow_missing => {
            obj.insert("input".to_string(), Value::Array(Vec::new()));
            Ok(())
        }
        None => Err("Websocket request requires array field: input".to_string()),
    }
}

fn inherit_request_defaults(obj: &mut serde_json::Map<String, Value>, last_request: &Value) {
    if !obj.contains_key("model") {
        if let Some(model) = last_request.get("model").cloned() {
            obj.insert("model".to_string(), model);
        }
    }

    if !obj.contains_key("instructions") {
        if let Some(instructions) = last_request.get("instructions").cloned() {
            obj.insert("instructions".to_string(), instructions);
        }
    }
}

fn should_replace_websocket_transcript(obj: &serde_json::Map<String, Value>) -> bool {
    if obj
        .get("previous_response_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .is_some_and(|value| !value.is_empty())
    {
        return false;
    }

    let Some(items) = obj.get("input").and_then(Value::as_array) else {
        return false;
    };

    items.iter().any(|item| {
        let Some(item_obj) = item.as_object() else {
            return false;
        };

        match item_obj.get("type").and_then(Value::as_str).map(str::trim) {
            Some("function_call") | Some("custom_tool_call") => true,
            Some("message") => {
                item_obj.get("role").and_then(Value::as_str).map(str::trim) == Some("assistant")
            }
            _ => false,
        }
    })
}

fn dedupe_function_calls_by_call_id(items: &mut Vec<Value>) {
    let mut seen_call_ids = HashSet::new();
    items.retain(|item| {
        let Some(item_obj) = item.as_object() else {
            return true;
        };
        let item_type = item_obj
            .get("type")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();

        if !matches!(item_type, "function_call" | "custom_tool_call") {
            return true;
        }

        let Some(call_id) = item_obj
            .get("call_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
        else {
            return true;
        };

        seen_call_ids.insert(call_id.to_string())
    });
}

fn extract_completed_websocket_output(payload: &[u8]) -> Option<Vec<Value>> {
    let root = serde_json::from_slice::<Value>(payload).ok()?;
    let event_type = root.get("type").and_then(Value::as_str).map(str::trim);
    if !matches!(event_type, Some("response.completed" | "response.done")) {
        return None;
    }

    root.get("response")
        .and_then(|response| response.get("output"))
        .and_then(Value::as_array)
        .cloned()
}

/// 收集上游 SSE 流，提取 response.completed 事件中的完整响应对象，
/// 以普通 JSON 返回给不需要流式的客户端。
async fn destream_responses_sse(
    status: StatusCode,
    response: reqwest::Response,
    pool: Arc<CodexPool>,
    logger: Arc<RwLock<RequestLogger>>,
    storage: Option<Arc<CodexLogStorage>>,
    meta: ForwardMeta,
    request_model: String,
    upstream_log_metadata: UpstreamLogMetadata,
    gateway_profile: Option<GatewayAccessProfile>,
) -> Result<Response<Body>, String> {
    let mut stream = response.bytes_stream();
    let mut extractor = SseMetricsExtractor::default();
    let mut all_data = String::new();

    loop {
        match next_stream_item(&mut stream).await {
            Ok(Some(Ok(bytes))) => {
                extractor.ingest_chunk(&bytes);
                all_data.push_str(&String::from_utf8_lossy(&bytes));
            }
            Ok(Some(Err(err))) => {
                extractor.record_stream_error(format!("Failed to read upstream stream: {}", err));
                break;
            }
            Ok(None) => break,
            Err(_) => {
                extractor.record_stream_error(stream_idle_timeout_message());
                break;
            }
        }
    }
    let finalized = finalize_sse_metrics(status, request_model, &mut extractor);

    // 记录 usage
    if finalized.log_status == "success" && finalized.usage.total_tokens > 0 {
        pool.record_usage(&meta.account_id, finalized.usage.total_tokens)
            .await;
    }

    let log = build_request_log(
        &meta,
        finalized.model,
        finalized.log_status,
        finalized.usage,
        finalized.error_message.clone(),
        Some(&upstream_log_metadata),
        gateway_profile.as_ref(),
    );
    record_log(logger, storage, log).await;

    if status.is_success() && finalized.log_status != "success" {
        return Err(finalized
            .error_message
            .unwrap_or_else(|| "Failed to read upstream SSE stream".to_string()));
    }

    // 从 SSE 事件中提取 response.completed 的 response 对象
    let response_json = extract_completed_response(&all_data)
        .unwrap_or_else(|| json!({"error": "Failed to extract response from SSE stream"}));

    let body_bytes = serde_json::to_vec(&response_json)
        .map_err(|e| format!("Failed to serialize response: {}", e))?;

    Response::builder()
        .status(status)
        .header("content-type", "application/json")
        .body(Body::from(body_bytes))
        .map_err(|e| format!("Failed to build destreamed response: {}", e))
}

/// 从 SSE 文本中提取 response.completed 事件的 response 对象
fn extract_completed_response(sse_text: &str) -> Option<Value> {
    // 按双换行分割事件块
    for block in sse_text.split("\n\n") {
        let mut event_type = None;
        let mut data_lines = Vec::new();

        for line in block.lines() {
            let line = line.trim_start();
            if let Some(rest) = line.strip_prefix("event:") {
                event_type = Some(rest.trim());
            } else if let Some(rest) = line.strip_prefix("data:") {
                data_lines.push(rest.trim_start());
            }
        }

        // 查找 response.completed 事件
        if event_type == Some("response.completed") || event_type == Some("response.done") {
            if data_lines.is_empty() {
                continue;
            }
            let data = data_lines.join("\n");
            if let Ok(value) = serde_json::from_str::<Value>(&data) {
                // response.completed 事件的 data 中有 response 字段
                if let Some(resp) = value.get("response").cloned() {
                    return Some(resp);
                }
                // 如果没有 response 字段，整个 data 可能就是响应
                return Some(value);
            }
        }
    }

    // 也尝试 \r\n\r\n 分割
    for block in sse_text.split("\r\n\r\n") {
        let mut event_type = None;
        let mut data_lines = Vec::new();

        for line in block.lines() {
            let line = line.trim_start();
            if let Some(rest) = line.strip_prefix("event:") {
                event_type = Some(rest.trim());
            } else if let Some(rest) = line.strip_prefix("data:") {
                data_lines.push(rest.trim_start());
            }
        }

        if event_type == Some("response.completed") || event_type == Some("response.done") {
            if data_lines.is_empty() {
                continue;
            }
            let data = data_lines.join("\n");
            if let Ok(value) = serde_json::from_str::<Value>(&data) {
                if let Some(resp) = value.get("response").cloned() {
                    return Some(resp);
                }
                return Some(value);
            }
        }
    }

    None
}

fn build_streaming_response_with_metrics(
    status: StatusCode,
    headers: &HeaderMap,
    response: reqwest::Response,
    pool: Arc<CodexPool>,
    logger: Arc<RwLock<RequestLogger>>,
    storage: Option<Arc<CodexLogStorage>>,
    meta: ForwardMeta,
    request_model: String,
    upstream_log_metadata: UpstreamLogMetadata,
    gateway_profile: Option<GatewayAccessProfile>,
) -> Result<Response<Body>, String> {
    let mut builder = Response::builder().status(status);
    for (name, value) in headers.iter() {
        if should_strip_response_header(name.as_str()) {
            continue;
        }
        builder = builder.header(name, value);
    }

    let mut upstream_stream = response.bytes_stream();
    let (mut tx, rx) = futures::channel::mpsc::channel::<Result<Bytes, std::io::Error>>(16);

    tokio::spawn(async move {
        let mut extractor = SseMetricsExtractor::default();
        let mut stream_error_sent = false;
        let mut downstream_closed = false;

        loop {
            match next_stream_item(&mut upstream_stream).await {
                Ok(Some(Ok(bytes))) => {
                    extractor.ingest_chunk(&bytes);
                    if tx.send(Ok(bytes)).await.is_err() {
                        downstream_closed = true;
                        break;
                    }
                }
                Ok(Some(Err(err))) => {
                    let err_text = format!("Failed to read upstream stream chunk: {}", err);
                    extractor.record_stream_error(err_text.clone());
                    stream_error_sent = true;
                    let _ = tx
                        .send(Err(std::io::Error::new(
                            std::io::ErrorKind::Other,
                            err_text,
                        )))
                        .await;
                    break;
                }
                Ok(None) => break,
                Err(_) => {
                    let err_text = stream_idle_timeout_message();
                    extractor.record_stream_error(err_text.clone());
                    stream_error_sent = true;
                    let _ = tx
                        .send(Err(std::io::Error::new(
                            std::io::ErrorKind::TimedOut,
                            err_text,
                        )))
                        .await;
                    break;
                }
            }
        }

        if downstream_closed {
            let finalized = finalize_sse_metrics(status, request_model, &mut extractor);
            let log = build_request_log(
                &meta,
                finalized.model,
                "cancelled",
                finalized.usage,
                Some("Downstream client disconnected before stream completed".to_string()),
                Some(&upstream_log_metadata),
                gateway_profile.as_ref(),
            );
            record_log(logger, storage, log).await;
            return;
        }

        let finalized = finalize_sse_metrics(status, request_model, &mut extractor);
        if status.is_success() && finalized.log_status != "success" && !stream_error_sent {
            let err_text = finalized.error_message.clone().unwrap_or_else(|| {
                "Upstream SSE stream closed before response.completed".to_string()
            });
            let _ = tx
                .send(Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    err_text,
                )))
                .await;
        }

        if finalized.log_status == "success" && finalized.usage.total_tokens > 0 {
            pool.record_usage(&meta.account_id, finalized.usage.total_tokens)
                .await;
        }

        let log = build_request_log(
            &meta,
            finalized.model,
            finalized.log_status,
            finalized.usage,
            finalized.error_message,
            Some(&upstream_log_metadata),
            gateway_profile.as_ref(),
        );
        record_log(logger, storage, log).await;
    });

    builder
        .body(Body::wrap_stream(rx))
        .map_err(|e| format!("Failed to build streaming response: {}", e))
}

#[derive(Default)]
struct SseMetricsExtractor {
    pending: String,
    usage: UsageStats,
    model: Option<String>,
    error_message: Option<String>,
    completed: bool,
}

impl SseMetricsExtractor {
    fn ingest_chunk(&mut self, chunk: &Bytes) {
        let text = String::from_utf8_lossy(chunk);
        self.pending.push_str(&text);

        while let Some(idx) = self.pending.find("\n\n") {
            let event = self.pending[..idx].to_string();
            self.pending.drain(..idx + 2);
            self.parse_event_block(&event);
        }

        while let Some(idx) = self.pending.find("\r\n\r\n") {
            let event = self.pending[..idx].to_string();
            self.pending.drain(..idx + 4);
            self.parse_event_block(&event);
        }
    }

    fn finish(&mut self) {
        if !self.pending.trim().is_empty() {
            let event = std::mem::take(&mut self.pending);
            self.parse_event_block(&event);
        }
    }

    fn record_stream_error(&mut self, message: String) {
        self.error_message.get_or_insert(message);
    }

    fn parse_event_block(&mut self, block: &str) {
        let mut data_lines = Vec::new();
        let mut event_type = None;

        for line in block.lines() {
            let line = line.trim_start();
            if let Some(rest) = line.strip_prefix("event:") {
                event_type = Some(rest.trim());
            } else if let Some(rest) = line.strip_prefix("data:") {
                data_lines.push(rest.trim_start());
            }
        }

        if is_completion_event(event_type, None) {
            self.completed = true;
        }

        if data_lines.is_empty() {
            return;
        }

        let data = data_lines.join("\n");
        if data.trim() == "[DONE]" {
            return;
        }

        let Ok(value) = serde_json::from_str::<Value>(&data) else {
            return;
        };

        self.extract_fields(&value);
    }

    fn extract_fields(&mut self, value: &Value) {
        // 提取 model
        if self.model.is_none() {
            self.model = value
                .pointer("/response/model")
                .or_else(|| value.get("model"))
                .and_then(|v| v.as_str())
                .map(|v| v.to_string());
        }

        if is_completion_event(None, Some(value)) {
            self.completed = true;
        }

        // 提取 usage - ChatGPT Codex 流式响应中 usage 在 response.completed 事件的 response.usage 下
        if let Some(usage) = value
            .pointer("/response/usage")
            .or_else(|| value.get("usage"))
        {
            let input_tokens = to_i64(
                usage
                    .get("input_tokens")
                    .or_else(|| usage.get("prompt_tokens")),
            );
            let output_tokens = to_i64(
                usage
                    .get("output_tokens")
                    .or_else(|| usage.get("completion_tokens")),
            );
            let total_tokens = {
                let explicit_total = to_i64(usage.get("total_tokens"));
                if explicit_total > 0 {
                    explicit_total
                } else {
                    input_tokens + output_tokens
                }
            };

            self.usage = UsageStats {
                input_tokens,
                output_tokens,
                total_tokens,
            };
        }

        // 提取错误信息
        if self.error_message.is_none() {
            self.error_message = extract_sse_error_message(value);
        }
    }
}

#[derive(Debug)]
struct FinalizedSseMetrics {
    usage: UsageStats,
    model: String,
    log_status: &'static str,
    error_message: Option<String>,
}

fn finalize_sse_metrics(
    status: StatusCode,
    request_model: String,
    extractor: &mut SseMetricsExtractor,
) -> FinalizedSseMetrics {
    extractor.finish();

    if status.is_success() && !extractor.completed && extractor.error_message.is_none() {
        extractor.error_message =
            Some("Upstream SSE stream closed before response.completed".to_string());
    }

    let log_status =
        if status.is_success() && extractor.completed && extractor.error_message.is_none() {
            "success"
        } else {
            "error"
        };

    let model = if request_model == "unknown" {
        extractor.model.clone().unwrap_or(request_model)
    } else {
        request_model
    };

    let error_message = if log_status == "success" {
        None
    } else {
        extractor.error_message.clone()
    };

    FinalizedSseMetrics {
        usage: extractor.usage,
        model,
        log_status,
        error_message,
    }
}

async fn next_stream_item<S, T, E>(
    stream: &mut S,
) -> Result<Option<Result<T, E>>, tokio::time::error::Elapsed>
where
    S: futures::Stream<Item = Result<T, E>> + Unpin,
{
    tokio::time::timeout(CODEX_STREAM_IDLE_TIMEOUT, stream.next()).await
}

fn stream_idle_timeout_message() -> String {
    format!(
        "Upstream SSE stream idle timeout after {}s without data",
        CODEX_STREAM_IDLE_TIMEOUT.as_secs()
    )
}

fn is_completion_event(event_type: Option<&str>, value: Option<&Value>) -> bool {
    matches!(event_type, Some("response.completed" | "response.done"))
        || matches!(
            value
                .and_then(|payload| payload.get("type"))
                .and_then(Value::as_str),
            Some("response.completed" | "response.done")
        )
}

fn extract_sse_error_message(value: &Value) -> Option<String> {
    if let Some(message) = value
        .pointer("/response/error/message")
        .or_else(|| value.pointer("/error/message"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|message| !message.is_empty())
    {
        return Some(message.to_string());
    }

    let payload_type = value.get("type").and_then(Value::as_str);
    let generic_message_is_error = value.pointer("/response/error").is_some()
        || value.get("error").is_some()
        || matches!(payload_type, Some(kind) if kind.contains("error") || kind.contains("failed"));

    if generic_message_is_error {
        return value
            .get("message")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|message| !message.is_empty())
            .map(str::to_string);
    }

    None
}

fn build_buffered_response(
    status: StatusCode,
    headers: &HeaderMap,
    body: Bytes,
) -> Result<Response<Body>, String> {
    let mut builder = Response::builder().status(status);
    for (name, value) in headers.iter() {
        if should_strip_response_header(name.as_str()) {
            continue;
        }
        builder = builder.header(name, value);
    }

    builder
        .body(Body::from(body))
        .map_err(|e| format!("Failed to build response: {}", e))
}

fn should_strip_response_header(header_name: &str) -> bool {
    matches!(
        header_name.to_ascii_lowercase().as_str(),
        "content-length"
            | "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
    )
}

fn is_event_stream(headers: &HeaderMap, path: &str) -> bool {
    // 普通 /responses 缺少 content-type 时，按 ChatGPT Codex 的 SSE 默认处理；
    // /responses/compact 与 /memories/trace_summarize 都是一次性 JSON，不能在缺头时误判为 SSE。
    headers
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.to_ascii_lowercase().contains("text/event-stream"))
        .unwrap_or_else(|| is_streaming_responses_path(path))
}

fn is_responses_family_path(path: &str) -> bool {
    matches!(
        path,
        "/v1/responses"
            | "/backend-api/codex/responses"
            | "/v1/responses/compact"
            | "/backend-api/codex/responses/compact"
    )
}

fn is_streaming_responses_path(path: &str) -> bool {
    matches!(path, "/v1/responses" | "/backend-api/codex/responses")
}

fn should_normalize_responses_body(path: &str) -> bool {
    is_streaming_responses_path(path)
}

fn is_supported_proxy_path(path: &str) -> bool {
    path == "/v1"
        || path.starts_with("/v1/")
        || path == "/backend-api/codex"
        || path.starts_with("/backend-api/codex/")
}

fn is_supported_websocket_proxy_path(path: &str) -> bool {
    matches!(path, "/v1/responses" | "/backend-api/codex/responses")
}

fn infer_request_format(path: &str) -> &'static str {
    if path.ends_with("/chat/completions") {
        "openai-chat"
    } else if path.ends_with("/responses/compact") {
        "openai-responses-compact"
    } else if path.ends_with("/memories/trace_summarize") {
        "openai-memories-trace-summarize"
    } else if path.ends_with("/messages") {
        "claude"
    } else if path.ends_with("/responses") {
        "openai-responses"
    } else {
        "passthrough"
    }
}

fn infer_websocket_request_format(path: &str) -> &'static str {
    if is_supported_websocket_proxy_path(path) {
        "responses-websocket"
    } else {
        infer_request_format(path)
    }
}

/// 规范化 Responses API 请求体的结果
struct NormalizeResult {
    /// 规范化后的 body（None 表示无需修改）
    body: Option<Bytes>,
    /// 是否强制将 stream 从 false/缺失 改为 true
    stream_forced: bool,
}

/// 规范化流式 Responses API 请求体，使其兼容 ChatGPT Codex 后端：
/// - 将字符串 `input` 转换为消息对象数组
/// - 补充缺失的 `instructions` 字段
/// - 强制 `stream: true`
fn normalize_responses_body(body: &Bytes) -> NormalizeResult {
    let Some(mut root) = serde_json::from_slice::<Value>(body).ok() else {
        return NormalizeResult {
            body: None,
            stream_forced: false,
        };
    };
    let Some(obj) = root.as_object_mut() else {
        return NormalizeResult {
            body: None,
            stream_forced: false,
        };
    };
    let mut modified = false;
    let mut stream_forced = false;

    // input 字符串 → 数组
    if let Some(input) = obj.get("input") {
        if let Some(text) = input.as_str() {
            let text = text.to_string();
            obj.insert(
                "input".to_string(),
                json!([{
                    "role": "user",
                    "content": [{"type": "input_text", "text": text}]
                }]),
            );
            modified = true;
        }
    }

    // 补充缺失的 instructions
    if !obj.contains_key("instructions") {
        obj.insert(
            "instructions".to_string(),
            json!("You are a helpful assistant."),
        );
        modified = true;
    }

    // ChatGPT Codex 后端要求 stream 必须为 true
    match obj.get("stream") {
        Some(v) if v.as_bool() == Some(true) => {}
        _ => {
            obj.insert("stream".to_string(), json!(true));
            stream_forced = true;
            modified = true;
        }
    }

    let new_body = if modified {
        serde_json::to_vec(&root).ok().map(Bytes::from)
    } else {
        None
    };

    NormalizeResult {
        body: new_body,
        stream_forced,
    }
}

/// 从上游错误响应中提取 "Unsupported parameter" 的参数名
fn extract_unsupported_param(body: &Bytes) -> Option<String> {
    let text = String::from_utf8_lossy(body);
    // 在整个响应文本中搜索 "Unsupported parameter:" 模式
    // 上游错误格式可能是 JSON 也可能不是，直接做文本匹配更稳健
    let prefix = "Unsupported parameter:";
    let idx = text.find(prefix)?;
    let rest = &text[idx + prefix.len()..];
    // 取冒号后面的参数名，去掉引号和空格
    let param: String = rest
        .trim()
        .trim_start_matches(|c: char| c == '\'' || c == '"' || c == '`')
        .chars()
        .take_while(|c| c.is_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    if param.is_empty() { None } else { Some(param) }
}

/// 从 JSON body 中移除指定的 key
fn remove_json_key(body: &Bytes, key: &str) -> Bytes {
    if let Ok(mut root) = serde_json::from_slice::<Value>(body) {
        if let Some(obj) = root.as_object_mut() {
            obj.remove(key);
            if let Ok(new_body) = serde_json::to_vec(&root) {
                return Bytes::from(new_body);
            }
        }
    }
    body.clone()
}

fn extract_explicit_model_from_json_value(root: &Value) -> Option<String> {
    root.get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|model| !model.is_empty() && *model != "unknown")
        .map(str::to_string)
}

fn resolve_websocket_request_model(
    explicit_model: Option<&str>,
    last_model: Option<&str>,
) -> String {
    explicit_model
        .map(str::trim)
        .filter(|model| !model.is_empty() && *model != "unknown")
        .or_else(|| {
            last_model
                .map(str::trim)
                .filter(|model| !model.is_empty() && *model != "unknown")
        })
        .unwrap_or("unknown")
        .to_string()
}

fn extract_model_from_json_bytes(body: &Bytes) -> Option<String> {
    serde_json::from_slice::<Value>(body).ok().and_then(|v| {
        v.get("model")
            .and_then(|m| m.as_str())
            .map(|m| m.to_string())
    })
}

fn extract_usage_from_json_bytes(body: &Bytes) -> UsageStats {
    let Ok(root) = serde_json::from_slice::<Value>(body) else {
        return UsageStats::default();
    };

    let Some(usage) = root
        .get("usage")
        .or_else(|| root.get("response").and_then(|v| v.get("usage")))
    else {
        return UsageStats::default();
    };

    let input_tokens = to_i64(
        usage
            .get("input_tokens")
            .or_else(|| usage.get("prompt_tokens")),
    );
    let output_tokens = to_i64(
        usage
            .get("output_tokens")
            .or_else(|| usage.get("completion_tokens")),
    );
    let total_tokens = {
        let explicit_total = to_i64(usage.get("total_tokens"));
        if explicit_total > 0 {
            explicit_total
        } else {
            input_tokens + output_tokens
        }
    };

    UsageStats {
        input_tokens,
        output_tokens,
        total_tokens,
    }
}

fn extract_error_message(body: &Bytes) -> Option<String> {
    if let Ok(root) = serde_json::from_slice::<Value>(body) {
        if let Some(msg) = root
            .pointer("/error/message")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            return Some(msg.to_string());
        }

        if let Some(msg) = root
            .get("message")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            return Some(msg.to_string());
        }

        if let Some(msg) = root
            .get("detail")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            return Some(msg.to_string());
        }
    }

    let text = String::from_utf8_lossy(body).trim().to_string();
    if text.is_empty() {
        None
    } else {
        Some(text.chars().take(300).collect())
    }
}

fn to_i64(value: Option<&Value>) -> i64 {
    value
        .and_then(|v| {
            v.as_i64()
                .or_else(|| v.as_u64().and_then(|n| i64::try_from(n).ok()))
        })
        .unwrap_or(0)
}

#[derive(Default)]
struct GatewayProfileLogMetadata {
    gateway_profile_id: Option<String>,
    gateway_profile_name: Option<String>,
    member_code: Option<String>,
    role_title: Option<String>,
    display_label: Option<String>,
    api_key_suffix: Option<String>,
    color: Option<String>,
}

#[derive(Debug, Clone, Default)]
struct UpstreamLogMetadata {
    request_path: Option<String>,
    upstream_path: Option<String>,
    upstream_status_code: Option<u16>,
    upstream_request_id: Option<String>,
    upstream_cf_ray: Option<String>,
    websocket_stage: Option<String>,
    websocket_proxy_type: Option<String>,
    websocket_proxy_endpoint: Option<String>,
    websocket_upstream_target: Option<String>,
    websocket_retryable: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct WebSocketTransportLogMetadata {
    websocket_stage: Option<String>,
    websocket_proxy_type: Option<String>,
    websocket_proxy_endpoint: Option<String>,
    websocket_upstream_target: Option<String>,
    websocket_retryable: Option<bool>,
}

fn trimmed_profile_value(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn build_gateway_profile_display_label(
    name: Option<&str>,
    member_code: Option<&str>,
    role_title: Option<&str>,
) -> Option<String> {
    let mut parts = Vec::new();

    if let Some(name) = trimmed_profile_value(name) {
        parts.push(name);
    }
    if let Some(member_code) = trimmed_profile_value(member_code) {
        parts.push(member_code);
    }
    if let Some(role_title) = trimmed_profile_value(role_title) {
        parts.push(role_title);
    }

    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" · "))
    }
}

fn extract_gateway_api_key_suffix(api_key: &str) -> Option<String> {
    let trimmed = api_key.trim();
    if trimmed.is_empty() {
        return None;
    }

    trimmed
        .rsplit('-')
        .next()
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn build_gateway_profile_log_metadata(
    gateway_profile: Option<&GatewayAccessProfile>,
) -> GatewayProfileLogMetadata {
    let Some(profile) = gateway_profile else {
        return GatewayProfileLogMetadata::default();
    };

    let gateway_profile_name = trimmed_profile_value(Some(profile.name.as_str()));
    let member_code = trimmed_profile_value(profile.member_code.as_deref());
    let role_title = trimmed_profile_value(profile.role_title.as_deref());

    GatewayProfileLogMetadata {
        gateway_profile_id: trimmed_profile_value(Some(profile.id.as_str())),
        gateway_profile_name: gateway_profile_name.clone(),
        member_code: member_code.clone(),
        role_title: role_title.clone(),
        display_label: build_gateway_profile_display_label(
            gateway_profile_name.as_deref(),
            member_code.as_deref(),
            role_title.as_deref(),
        ),
        api_key_suffix: extract_gateway_api_key_suffix(&profile.api_key),
        color: trimmed_profile_value(profile.color.as_deref()),
    }
}

fn extract_header_text(headers: &HeaderMap, names: &[&str]) -> Option<String> {
    for name in names {
        if let Some(value) = headers
            .get(*name)
            .and_then(|value| value.to_str().ok())
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            return Some(value.to_string());
        }
    }

    None
}

fn build_upstream_log_metadata(
    request_path: Option<&str>,
    upstream_path: Option<&str>,
    status: Option<StatusCode>,
    headers: Option<&HeaderMap>,
) -> UpstreamLogMetadata {
    UpstreamLogMetadata {
        request_path: trimmed_profile_value(request_path),
        upstream_path: trimmed_profile_value(upstream_path),
        upstream_status_code: status.map(|status| status.as_u16()),
        upstream_request_id: headers.and_then(|headers| {
            extract_header_text(headers, &["x-request-id", "x-oai-request-id"])
        }),
        upstream_cf_ray: headers.and_then(|headers| extract_header_text(headers, &["cf-ray"])),
        websocket_stage: None,
        websocket_proxy_type: None,
        websocket_proxy_endpoint: None,
        websocket_upstream_target: None,
        websocket_retryable: None,
    }
}

fn parse_transport_error_field<'a>(remaining: &'a str, field: &str) -> Option<(&'a str, &'a str)> {
    let prefix = format!("{field}=");
    let rest = remaining.strip_prefix(prefix.as_str())?;
    let (value, rest) = rest.split_once(", ")?;
    Some((value, rest))
}

fn parse_websocket_transport_log_metadata(message: &str) -> Option<WebSocketTransportLogMetadata> {
    let remaining = message
        .trim()
        .strip_prefix(WEBSOCKET_TRANSPORT_ERROR_PREFIX)?;
    let (stage, remaining) = parse_transport_error_field(remaining, "stage")?;
    let (proxy_type, remaining) = parse_transport_error_field(remaining, "proxy_type")?;
    let (proxy_endpoint, remaining) = parse_transport_error_field(remaining, "proxy_endpoint")?;
    let (upstream_target, remaining) = parse_transport_error_field(remaining, "upstream_target")?;
    let (retryable, remaining) = parse_transport_error_field(remaining, "retryable")?;
    let _detail = remaining.strip_prefix("detail=")?;

    Some(WebSocketTransportLogMetadata {
        websocket_stage: trimmed_profile_value(Some(stage)),
        websocket_proxy_type: trimmed_profile_value(Some(proxy_type)),
        websocket_proxy_endpoint: trimmed_profile_value(Some(proxy_endpoint)),
        websocket_upstream_target: trimmed_profile_value(Some(upstream_target)),
        websocket_retryable: retryable.trim().parse::<bool>().ok(),
    })
}

fn merge_websocket_transport_metadata(
    upstream: UpstreamLogMetadata,
    error_message: Option<&str>,
) -> UpstreamLogMetadata {
    let Some(websocket) = error_message.and_then(parse_websocket_transport_log_metadata) else {
        return upstream;
    };

    UpstreamLogMetadata {
        request_path: upstream.request_path,
        upstream_path: upstream.upstream_path,
        upstream_status_code: upstream.upstream_status_code,
        upstream_request_id: upstream.upstream_request_id,
        upstream_cf_ray: upstream.upstream_cf_ray,
        websocket_stage: websocket.websocket_stage.or(upstream.websocket_stage),
        websocket_proxy_type: websocket
            .websocket_proxy_type
            .or(upstream.websocket_proxy_type),
        websocket_proxy_endpoint: websocket
            .websocket_proxy_endpoint
            .or(upstream.websocket_proxy_endpoint),
        websocket_upstream_target: websocket
            .websocket_upstream_target
            .or(upstream.websocket_upstream_target),
        websocket_retryable: websocket
            .websocket_retryable
            .or(upstream.websocket_retryable),
    }
}

fn build_request_log(
    meta: &ForwardMeta,
    model: String,
    status: &str,
    usage: UsageStats,
    error_message: Option<String>,
    upstream_log_metadata: Option<&UpstreamLogMetadata>,
    gateway_profile: Option<&GatewayAccessProfile>,
) -> RequestLog {
    let metadata = build_gateway_profile_log_metadata(gateway_profile);
    let upstream = merge_websocket_transport_metadata(
        upstream_log_metadata.cloned().unwrap_or_default(),
        error_message.as_deref(),
    );

    RequestLog {
        id: meta.request_id.clone(),
        timestamp: chrono::Utc::now().timestamp(),
        account_id: meta.account_id.clone(),
        account_email: meta.account_email.clone(),
        model,
        format: meta.format.clone(),
        input_tokens: usage.input_tokens,
        output_tokens: usage.output_tokens,
        total_tokens: usage.total_tokens,
        status: status.to_string(),
        error_message,
        request_duration_ms: Some(meta.started_at.elapsed().as_millis() as i64),
        request_path: upstream.request_path,
        upstream_path: upstream.upstream_path,
        upstream_status_code: upstream.upstream_status_code,
        upstream_request_id: upstream.upstream_request_id,
        upstream_cf_ray: upstream.upstream_cf_ray,
        websocket_stage: upstream.websocket_stage,
        websocket_proxy_type: upstream.websocket_proxy_type,
        websocket_proxy_endpoint: upstream.websocket_proxy_endpoint,
        websocket_upstream_target: upstream.websocket_upstream_target,
        websocket_retryable: upstream.websocket_retryable,
        gateway_profile_id: metadata.gateway_profile_id,
        gateway_profile_name: metadata.gateway_profile_name,
        member_code: metadata.member_code,
        role_title: metadata.role_title,
        display_label: metadata.display_label,
        api_key_suffix: metadata.api_key_suffix,
        color: metadata.color,
    }
}

fn build_request_event(
    meta: &ForwardMeta,
    sequence: i64,
    stage: &str,
    source: &str,
    status: &str,
    event_type: Option<String>,
    message: String,
    upstream_log_metadata: Option<&UpstreamLogMetadata>,
) -> RequestEvent {
    let upstream = merge_websocket_transport_metadata(
        upstream_log_metadata.cloned().unwrap_or_default(),
        Some(message.as_str()),
    );

    RequestEvent {
        id: uuid::Uuid::new_v4().to_string(),
        request_id: meta.request_id.clone(),
        timestamp_ms: chrono::Utc::now().timestamp_millis(),
        sequence,
        stage: stage.to_string(),
        source: source.to_string(),
        event_type,
        status: status.to_string(),
        message,
        upstream_status_code: upstream.upstream_status_code,
        upstream_request_id: upstream.upstream_request_id,
        upstream_cf_ray: upstream.upstream_cf_ray,
        websocket_stage: upstream.websocket_stage,
        websocket_proxy_type: upstream.websocket_proxy_type,
        websocket_proxy_endpoint: upstream.websocket_proxy_endpoint,
        websocket_upstream_target: upstream.websocket_upstream_target,
        websocket_retryable: upstream.websocket_retryable,
    }
}

async fn record_request_event(storage: Option<Arc<CodexLogStorage>>, event: Option<RequestEvent>) {
    let (Some(storage), Some(event)) = (storage, event) else {
        return;
    };

    storage.add_request_event(event).await;
}

async fn record_log(
    logger: Arc<RwLock<RequestLogger>>,
    storage: Option<Arc<CodexLogStorage>>,
    log: RequestLog,
) {
    let mut guard = logger.write().await;
    guard.add_log(log.clone());

    // 同时写入 SQLite 存储
    if let Some(s) = storage {
        s.add_log(log).await;
    }
}

/// 更新账户的 forbidden 状态到数据库
async fn mark_account_forbidden(state: &Arc<AppState>, account_id: &str) {
    let storage = {
        let guard = state.openai_storage_manager.lock().unwrap();
        guard.clone()
    };
    let Some(storage) = storage else {
        return;
    };

    // 获取账户并更新 quota.is_forbidden
    if let Ok(Some(mut account)) = storage.get_account(account_id).await {
        if let Some(ref mut quota) = account.quota {
            quota.is_forbidden = true;
        } else {
            let mut quota = crate::platforms::openai::models::QuotaData::new();
            quota.is_forbidden = true;
            account.quota = Some(quota);
        }
        let _ = storage.update_account(&account).await;
    }
}

async fn add_failed_log(
    logger: Arc<RwLock<RequestLogger>>,
    storage: Option<Arc<CodexLogStorage>>,
    model: &str,
    format: &str,
    error: String,
    upstream_log_metadata: Option<&UpstreamLogMetadata>,
    gateway_profile: Option<&GatewayAccessProfile>,
) {
    let metadata = build_gateway_profile_log_metadata(gateway_profile);
    let upstream = merge_websocket_transport_metadata(
        upstream_log_metadata.cloned().unwrap_or_default(),
        Some(error.as_str()),
    );
    let log = RequestLog {
        id: uuid::Uuid::new_v4().to_string(),
        timestamp: chrono::Utc::now().timestamp(),
        account_id: String::new(),
        account_email: String::new(),
        model: model.to_string(),
        format: format.to_string(),
        input_tokens: 0,
        output_tokens: 0,
        total_tokens: 0,
        status: "error".to_string(),
        error_message: Some(error),
        request_duration_ms: None,
        request_path: upstream.request_path,
        upstream_path: upstream.upstream_path,
        upstream_status_code: upstream.upstream_status_code,
        upstream_request_id: upstream.upstream_request_id,
        upstream_cf_ray: upstream.upstream_cf_ray,
        websocket_stage: upstream.websocket_stage,
        websocket_proxy_type: upstream.websocket_proxy_type,
        websocket_proxy_endpoint: upstream.websocket_proxy_endpoint,
        websocket_upstream_target: upstream.websocket_upstream_target,
        websocket_retryable: upstream.websocket_retryable,
        gateway_profile_id: metadata.gateway_profile_id,
        gateway_profile_name: metadata.gateway_profile_name,
        member_code: metadata.member_code,
        role_title: metadata.role_title,
        display_label: metadata.display_label,
        api_key_suffix: metadata.api_key_suffix,
        color: metadata.color,
    };
    let mut guard = logger.write().await;
    guard.add_log(log.clone());

    // 同时写入 SQLite 存储
    if let Some(s) = storage {
        s.add_log(log).await;
    }
}

fn ensure_codex_enabled(state: &Arc<AppState>) -> Result<(), Rejection> {
    if state.codex_server.lock().unwrap().is_some() {
        return Ok(());
    }

    Err(warp::reject::custom(CodexRejection::ServiceUnavailable(
        "Codex service is disabled".to_string(),
    )))
}

fn get_runtime_or_reject(
    state: &Arc<AppState>,
) -> Result<
    (
        Arc<CodexPool>,
        Arc<CodexExecutor>,
        Arc<RwLock<RequestLogger>>,
        Option<Arc<CodexLogStorage>>,
    ),
    Rejection,
> {
    let pool = state.codex_pool.lock().unwrap().clone().ok_or_else(|| {
        warp::reject::custom(CodexRejection::ServiceUnavailable(
            "Codex pool is not initialized".to_string(),
        ))
    })?;

    let executor = state
        .codex_executor
        .lock()
        .unwrap()
        .clone()
        .ok_or_else(|| {
            warp::reject::custom(CodexRejection::ServiceUnavailable(
                "Codex executor is not initialized".to_string(),
            ))
        })?;

    let logger = state.codex_logger.lock().unwrap().clone().ok_or_else(|| {
        warp::reject::custom(CodexRejection::ServiceUnavailable(
            "Codex logger is not initialized".to_string(),
        ))
    })?;

    let storage = state.codex_log_storage.lock().unwrap().clone();

    Ok((pool, executor, logger, storage))
}

fn validate_api_key(
    state: &Arc<AppState>,
    headers: &HeaderMap,
) -> Result<Option<GatewayAccessProfile>, Rejection> {
    let profiles = crate::core::gateway_access::get_or_load_gateway_access_profiles(
        &state.app_handle,
        state.as_ref(),
    )
    .map_err(|err| {
        warp::reject::custom(CodexRejection::InternalError(format!(
            "Failed to load gateway access profiles: {}",
            err
        )))
    })?;

    if profiles
        .list_by_target(crate::core::gateway_access::GatewayTarget::Codex)
        .is_empty()
    {
        return Err(warp::reject::custom(CodexRejection::ExecutionError(
            "Unauthorized: API key not configured".to_string(),
        )));
    }

    let mut candidates: Vec<&str> = Vec::new();

    if let Some(auth) = headers.get("authorization").and_then(|v| v.to_str().ok()) {
        if let Some(token) = extract_bearer_token(auth) {
            candidates.push(token);
        }
    }

    if let Some(key) = headers
        .get("x-api-key")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        candidates.push(key);
    }

    for provided in candidates {
        if let Some(profile) = profiles.find_by_key(provided).cloned() {
            return Ok(Some(profile));
        }
    }

    Err(warp::reject::custom(CodexRejection::ExecutionError(
        "Unauthorized: invalid API key".to_string(),
    )))
}

fn extract_bearer_token(header: &str) -> Option<&str> {
    let trimmed = header.trim();
    if trimmed.len() < 7 {
        return None;
    }

    let (scheme, rest) = trimmed.split_at(7);
    if !scheme.eq_ignore_ascii_case("bearer ") {
        return None;
    }

    let token = rest.trim();
    if token.is_empty() { None } else { Some(token) }
}

fn get_models() -> serde_json::Value {
    json!({
        "object": "list",
        "data": [
            {
                "id": "gpt-5",
                "object": "model",
                "created": 1728000000,
                "owned_by": "openai"
            },
            {
                "id": "gpt-5-codex",
                "object": "model",
                "created": 1728000000,
                "owned_by": "openai"
            },
            {
                "id": "gpt-4.1",
                "object": "model",
                "created": 1728000000,
                "owned_by": "openai"
            },
            {
                "id": "gpt-4o",
                "object": "model",
                "created": 1728000000,
                "owned_by": "openai"
            }
        ]
    })
}

// ==================== 错误类型 ====================

#[derive(Debug)]
pub enum CodexRejection {
    NoAvailableAccount,
    InvalidRequest(String),
    TranslationError(String),
    ExecutionError(String),
    ServiceUnavailable(String),
    InternalError(String),
}

impl warp::reject::Reject for CodexRejection {}

#[cfg(test)]
mod tests {
    use super::*;
    use warp::http::HeaderValue;

    #[test]
    fn websocket_initial_create_preserves_websocket_event_envelope() {
        let mut normalizer = ResponsesWebSocketRequestNormalizer::default();

        let normalized = normalizer
            .normalize_request(br#"{"type":"response.create","model":"gpt-5","input":"hello"}"#)
            .unwrap();
        let root: Value = serde_json::from_slice(&normalized).unwrap();

        assert_eq!(
            root.get("type").and_then(Value::as_str),
            Some("response.create")
        );
        assert_eq!(root.get("stream"), None);
        assert_eq!(root.get("model").and_then(Value::as_str), Some("gpt-5"));
        assert_eq!(
            root.pointer("/input/0/role").and_then(Value::as_str),
            Some("user")
        );
        assert_eq!(
            root.pointer("/input/0/content/0/text")
                .and_then(Value::as_str),
            Some("hello")
        );
    }

    #[test]
    fn websocket_append_merges_previous_output_and_dedupes_function_calls() {
        let mut normalizer = ResponsesWebSocketRequestNormalizer::default();

        normalizer
            .normalize_request(
                br#"{"type":"response.create","model":"gpt-5","instructions":"system","input":[{"type":"message","role":"user","content":[{"type":"input_text","text":"hi"}]}]}"#,
            )
            .unwrap();

        normalizer.record_response_payload(
            br#"{"type":"response.completed","response":{"output":[{"type":"function_call","call_id":"call_1","name":"lookup","arguments":"{}"},{"type":"message","role":"assistant","content":[{"type":"output_text","text":"done"}]}]}}"#,
        );

        let normalized = normalizer
            .normalize_request(
                br#"{"type":"response.append","input":[{"type":"message","role":"user","content":[{"type":"input_text","text":"continue"}]}]}"#,
            )
            .unwrap();
        let root: Value = serde_json::from_slice(&normalized).unwrap();
        let input = root.get("input").and_then(Value::as_array).unwrap();

        assert_eq!(
            root.get("type").and_then(Value::as_str),
            Some("response.append")
        );
        assert_eq!(root.get("model").and_then(Value::as_str), Some("gpt-5"));
        assert_eq!(
            root.get("instructions").and_then(Value::as_str),
            Some("system")
        );
        assert_eq!(input.len(), 4);
        assert_eq!(
            input
                .iter()
                .filter(|item| item.get("type").and_then(Value::as_str) == Some("function_call"))
                .count(),
            1
        );
        assert_eq!(
            input
                .last()
                .and_then(|item| item.pointer("/content/0/text"))
                .and_then(Value::as_str),
            Some("continue")
        );
    }

    #[test]
    fn websocket_compact_transcript_replacement_skips_old_output_merge() {
        let mut normalizer = ResponsesWebSocketRequestNormalizer::default();

        normalizer
            .normalize_request(
                br#"{"type":"response.create","model":"gpt-5","instructions":"system","input":[{"type":"message","role":"user","content":[{"type":"input_text","text":"first"}]}]}"#,
            )
            .unwrap();

        normalizer.record_response_payload(
            br#"{"type":"response.completed","response":{"output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"old assistant turn"}]}]}}"#,
        );

        let normalized = normalizer
            .normalize_request(
                br#"{"type":"response.create","input":[{"type":"message","role":"user","content":[{"type":"input_text","text":"summary"}]},{"type":"message","role":"assistant","content":[{"type":"output_text","text":"compact assistant"}]},{"type":"function_call","call_id":"call_replaced","name":"tool","arguments":"{}"}]}"#,
            )
            .unwrap();
        let root: Value = serde_json::from_slice(&normalized).unwrap();
        let input = root.get("input").and_then(Value::as_array).unwrap();

        assert_eq!(root.get("model").and_then(Value::as_str), Some("gpt-5"));
        assert_eq!(
            root.get("instructions").and_then(Value::as_str),
            Some("system")
        );
        assert_eq!(input.len(), 3);
        assert_eq!(
            input
                .get(1)
                .and_then(|item| item.pointer("/content/0/text"))
                .and_then(Value::as_str),
            Some("compact assistant")
        );
    }

    #[test]
    fn websocket_previous_response_id_keeps_incremental_input() {
        let mut normalizer = ResponsesWebSocketRequestNormalizer::default();

        normalizer
            .normalize_request(
                br#"{"type":"response.create","model":"gpt-5","instructions":"system","input":[{"type":"message","role":"user","content":[{"type":"input_text","text":"first"}]}]}"#,
            )
            .unwrap();

        normalizer.record_response_payload(
            br#"{"type":"response.completed","response":{"output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"old assistant turn"}]}]}}"#,
        );

        let normalized = normalizer
            .normalize_request(
                br#"{"type":"response.create","previous_response_id":"resp_123","input":[{"type":"message","role":"user","content":[{"type":"input_text","text":"delta"}]}]}"#,
            )
            .unwrap();
        let root: Value = serde_json::from_slice(&normalized).unwrap();
        let input = root.get("input").and_then(Value::as_array).unwrap();

        assert_eq!(
            root.get("previous_response_id").and_then(Value::as_str),
            Some("resp_123")
        );
        assert_eq!(input.len(), 1);
        assert_eq!(
            input
                .first()
                .and_then(|item| item.pointer("/content/0/text"))
                .and_then(Value::as_str),
            Some("delta")
        );
    }

    #[test]
    fn websocket_overlap_rejection_does_not_pollute_normalizer_state() {
        let mut normalizer = ResponsesWebSocketRequestNormalizer::default();

        normalizer
            .normalize_request(
                br#"{"type":"response.create","model":"gpt-5","instructions":"system1","input":[{"type":"message","role":"user","content":[{"type":"input_text","text":"first"}]}]}"#,
            )
            .unwrap();
        normalizer.record_response_payload(
            br#"{"type":"response.completed","response":{"output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"old assistant turn"}]}]}}"#,
        );

        let tracker = WebSocketRequestTracker {
            pending: Some(TrackedWebSocketRequest {
                meta: ForwardMeta {
                    request_id: "req_1".to_string(),
                    account_id: "acct_1".to_string(),
                    account_email: "user@example.com".to_string(),
                    format: "responses-websocket".to_string(),
                    model: "gpt-5".to_string(),
                    request_path: "/v1/responses".to_string(),
                    upstream_path: "/backend-api/codex/responses".to_string(),
                    started_at: std::time::Instant::now(),
                },
                next_event_sequence: 0,
            }),
            last_model: Some("gpt-5".to_string()),
        };

        let overlap_payload = br#"{"type":"response.create","model":"gpt-4.1","instructions":"system2","input":"replacement"}"#;
        let request_metadata = inspect_downstream_websocket_request(overlap_payload).unwrap();
        let err = normalize_downstream_websocket_request(
            &tracker,
            &mut normalizer,
            &request_metadata,
            overlap_payload,
        )
        .unwrap_err();
        assert_eq!(err, OVERLAPPING_WEBSOCKET_REQUEST_MESSAGE);

        let normalized = normalizer
            .normalize_request(
                br#"{"type":"response.append","input":[{"type":"message","role":"user","content":[{"type":"input_text","text":"continue"}]}]}"#,
            )
            .unwrap();
        let root: Value = serde_json::from_slice(&normalized).unwrap();

        assert_eq!(root.get("model").and_then(Value::as_str), Some("gpt-5"));
        assert_eq!(
            root.get("instructions").and_then(Value::as_str),
            Some("system1")
        );
    }

    #[test]
    fn websocket_overlap_model_resolution_falls_back_to_last_model() {
        let request_metadata =
            inspect_downstream_websocket_request(br#"{"type":"response.create","input":"hello"}"#)
                .unwrap();

        assert_eq!(request_metadata.explicit_model, None);
        assert_eq!(request_metadata.resolved_model(Some("gpt-5")), "gpt-5");
    }

    #[test]
    fn sse_extractor_marks_completed_stream_as_success() {
        let mut extractor = SseMetricsExtractor::default();
        extractor.ingest_chunk(&Bytes::from_static(
            b"event: response.completed\ndata: {\"response\":{\"model\":\"gpt-5\",\"usage\":{\"input_tokens\":1,\"output_tokens\":2,\"total_tokens\":3}}}\n\n",
        ));

        let finalized = finalize_sse_metrics(StatusCode::OK, "unknown".to_string(), &mut extractor);

        assert_eq!(finalized.log_status, "success");
        assert_eq!(finalized.model, "gpt-5");
        assert_eq!(finalized.usage.total_tokens, 3);
        assert_eq!(finalized.error_message, None);
    }

    #[test]
    fn sse_extractor_marks_missing_completion_as_error() {
        let mut extractor = SseMetricsExtractor::default();
        extractor.ingest_chunk(&Bytes::from_static(
            b"data: {\"type\":\"response.output_text.delta\",\"delta\":\"hi\"}\n\n",
        ));

        let finalized = finalize_sse_metrics(StatusCode::OK, "gpt-5".to_string(), &mut extractor);

        assert_eq!(finalized.log_status, "error");
        assert_eq!(
            finalized.error_message.as_deref(),
            Some("Upstream SSE stream closed before response.completed")
        );
    }

    #[test]
    fn sse_extractor_ignores_generic_message_without_error_context() {
        let mut extractor = SseMetricsExtractor::default();
        extractor.ingest_chunk(&Bytes::from_static(
            b"data: {\"type\":\"response.output_text.delta\",\"message\":\"hello\"}\n\n",
        ));

        assert_eq!(extractor.error_message, None);
    }

    #[test]
    fn normalize_responses_body_only_applies_to_streaming_responses_endpoint() {
        assert!(should_normalize_responses_body("/v1/responses"));
        assert!(should_normalize_responses_body(
            "/backend-api/codex/responses"
        ));
        assert!(!should_normalize_responses_body("/v1/responses/compact"));
        assert!(!should_normalize_responses_body(
            "/v1/memories/trace_summarize"
        ));
    }

    #[test]
    fn event_stream_defaults_to_sse_only_for_streaming_responses_path() {
        let headers = HeaderMap::new();

        assert!(is_event_stream(&headers, "/v1/responses"));
        assert!(!is_event_stream(&headers, "/v1/responses/compact"));
        assert!(!is_event_stream(&headers, "/v1/memories/trace_summarize"));
    }

    #[test]
    fn event_stream_respects_explicit_content_type_header() {
        let mut headers = HeaderMap::new();
        headers.insert("content-type", HeaderValue::from_static("application/json"));
        assert!(!is_event_stream(&headers, "/v1/responses"));

        headers.insert(
            "content-type",
            HeaderValue::from_static("text/event-stream"),
        );
        assert!(is_event_stream(&headers, "/v1/responses/compact"));
    }

    #[test]
    fn infer_request_format_distinguishes_compact_and_memory_endpoints() {
        assert_eq!(infer_request_format("/v1/responses"), "openai-responses");
        assert_eq!(
            infer_request_format("/v1/responses/compact"),
            "openai-responses-compact"
        );
        assert_eq!(
            infer_request_format("/v1/memories/trace_summarize"),
            "openai-memories-trace-summarize"
        );
    }

    #[test]
    fn infer_websocket_request_format_marks_responses_websocket_route() {
        assert_eq!(
            infer_websocket_request_format("/v1/responses"),
            "responses-websocket"
        );
        assert_eq!(
            infer_websocket_request_format("/backend-api/codex/responses"),
            "responses-websocket"
        );
    }

    #[test]
    fn responses_family_includes_compact_endpoint() {
        assert!(is_responses_family_path("/v1/responses"));
        assert!(is_responses_family_path("/v1/responses/compact"));
        assert!(!is_responses_family_path("/v1/memories/trace_summarize"));
    }

    #[test]
    fn websocket_proxy_path_is_limited_to_streaming_responses_endpoints() {
        assert!(is_supported_websocket_proxy_path("/v1/responses"));
        assert!(is_supported_websocket_proxy_path(
            "/backend-api/codex/responses"
        ));
        assert!(!is_supported_websocket_proxy_path("/v1/responses/compact"));
        assert!(!is_supported_websocket_proxy_path(
            "/backend-api/codex/responses/compact"
        ));
    }

    #[test]
    fn upstream_log_metadata_extracts_status_and_identity_headers() {
        let mut headers = HeaderMap::new();
        headers.insert(
            "x-oai-request-id",
            HeaderValue::from_static("req-upstream-123"),
        );
        headers.insert("cf-ray", HeaderValue::from_static("ray-upstream-456"));

        let metadata = build_upstream_log_metadata(
            Some("/v1/responses"),
            Some("/backend-api/codex/responses"),
            Some(StatusCode::BAD_GATEWAY),
            Some(&headers),
        );

        assert_eq!(metadata.request_path.as_deref(), Some("/v1/responses"));
        assert_eq!(
            metadata.upstream_path.as_deref(),
            Some("/backend-api/codex/responses")
        );
        assert_eq!(metadata.upstream_status_code, Some(502));
        assert_eq!(
            metadata.upstream_request_id.as_deref(),
            Some("req-upstream-123")
        );
        assert_eq!(
            metadata.upstream_cf_ray.as_deref(),
            Some("ray-upstream-456")
        );
    }

    #[test]
    fn websocket_transport_log_metadata_parser_extracts_canonical_fields() {
        let parsed = parse_websocket_transport_log_metadata(
            "Upstream websocket transport failed: stage=transport_dial, proxy_type=http, proxy_endpoint=127.0.0.1:7890, upstream_target=chatgpt.com:443, retryable=true, detail=dial failed, retrying next account",
        )
        .unwrap();

        assert_eq!(parsed.websocket_stage.as_deref(), Some("transport_dial"));
        assert_eq!(parsed.websocket_proxy_type.as_deref(), Some("http"));
        assert_eq!(
            parsed.websocket_proxy_endpoint.as_deref(),
            Some("127.0.0.1:7890")
        );
        assert_eq!(
            parsed.websocket_upstream_target.as_deref(),
            Some("chatgpt.com:443")
        );
        assert_eq!(parsed.websocket_retryable, Some(true));
    }

    #[test]
    fn websocket_transport_log_metadata_parser_ignores_non_canonical_errors() {
        assert_eq!(
            parse_websocket_transport_log_metadata("Upstream websocket error: connection reset"),
            None
        );
        assert_eq!(
            parse_websocket_transport_log_metadata(
                "Upstream websocket transport failed: stage=transport_dial, detail=missing fields"
            ),
            None
        );
    }

    #[test]
    fn build_request_log_promotes_websocket_transport_fields_from_error_message() {
        let meta = ForwardMeta {
            request_id: "req_1".to_string(),
            account_id: "acct_1".to_string(),
            account_email: "user@example.com".to_string(),
            format: "responses-websocket".to_string(),
            model: "gpt-5".to_string(),
            request_path: "/v1/responses".to_string(),
            upstream_path: "/backend-api/codex/responses".to_string(),
            started_at: std::time::Instant::now(),
        };
        let upstream = build_upstream_log_metadata(
            Some("/v1/responses"),
            Some("/backend-api/codex/responses"),
            Some(StatusCode::BAD_GATEWAY),
            None,
        );
        let error_message = "Upstream websocket transport failed: stage=websocket_handshake, proxy_type=socks5, proxy_endpoint=127.0.0.1:1080, upstream_target=chatgpt.com:443, retryable=false, detail=handshake rejected".to_string();

        let log = build_request_log(
            &meta,
            "gpt-5".to_string(),
            "error",
            UsageStats::default(),
            Some(error_message),
            Some(&upstream),
            None,
        );

        assert_eq!(log.request_path.as_deref(), Some("/v1/responses"));
        assert_eq!(
            log.upstream_path.as_deref(),
            Some("/backend-api/codex/responses")
        );
        assert_eq!(log.upstream_status_code, Some(502));
        assert_eq!(log.websocket_stage.as_deref(), Some("websocket_handshake"));
        assert_eq!(log.websocket_proxy_type.as_deref(), Some("socks5"));
        assert_eq!(
            log.websocket_proxy_endpoint.as_deref(),
            Some("127.0.0.1:1080")
        );
        assert_eq!(
            log.websocket_upstream_target.as_deref(),
            Some("chatgpt.com:443")
        );
        assert_eq!(log.websocket_retryable, Some(false));
    }
}
