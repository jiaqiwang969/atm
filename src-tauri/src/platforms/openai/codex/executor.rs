//! Codex 透传执行器
//!
//! 负责将本地请求透传到 ChatGPT Codex 上游，并使用账号池进行鉴权与失败切换。

use std::collections::HashSet;
#[cfg(test)]
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine as _;
use bytes::Bytes;
use futures::{SinkExt, StreamExt};
use native_tls::TlsConnector as NativeTlsConnector;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::{Method, RequestBuilder, StatusCode};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot};
use tokio_native_tls::TlsConnector as TokioNativeTlsConnector;
use tokio_socks::tcp::Socks5Stream;
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, client_async_tls_with_config,
    tungstenite::{
        self, Message,
        client::IntoClientRequest,
        http::{
            HeaderMap as WsHeaderMap, HeaderName as WsHeaderName, HeaderValue as WsHeaderValue,
        },
    },
};
use url::Url;

use super::pool::CodexPool;
use crate::http_client::{active_proxy_config, create_codex_streaming_proxy_client};
use crate::platforms::openai::codex::models::{CodexError, CodexPoolAccount};
use crate::proxy_config::{ProxyConfig, ProxyType};
use crate::proxy_helper::ProxyClient;

const DEFAULT_USER_AGENT: &str = "codex_cli_rs/0.98.0";
const DEFAULT_ORIGINATOR: &str = "codex_cli_rs";
const RESPONSES_WS_BETA_HEADER_VALUE: &str = "responses_websockets=2026-02-06";
const UPSTREAM_WEBSOCKET_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const UPSTREAM_WEBSOCKET_IDLE_TIMEOUT: Duration = Duration::from_secs(300);
const HTTP_CONNECT_RESPONSE_HEADER_LIMIT: usize = 16 * 1024;
const X_CODEX_TURN_STATE_HEADER: &str = "x-codex-turn-state";
const X_MODELS_ETAG_HEADER: &str = "x-models-etag";
const X_REASONING_INCLUDED_HEADER: &str = "x-reasoning-included";
const OPENAI_MODEL_HEADER: &str = "openai-model";

/// 透传请求上下文
#[derive(Debug, Clone)]
pub struct ForwardRequest {
    pub method: Method,
    pub path: String,
    pub query: Option<String>,
    pub headers: HeaderMap,
    pub body: Bytes,
    pub format: String,
    pub model: String,
}

/// WebSocket 握手请求上下文
#[derive(Debug, Clone)]
pub struct WebSocketForwardRequest {
    pub path: String,
    pub query: Option<String>,
    pub headers: HeaderMap,
}

/// 透传执行元数据（供上层记录日志）
#[derive(Debug, Clone)]
pub struct ForwardMeta {
    pub request_id: String,
    pub account_id: String,
    pub account_email: String,
    pub format: String,
    pub model: String,
    pub request_path: String,
    pub upstream_path: String,
    pub started_at: Instant,
}

#[derive(Debug, PartialEq, Eq)]
pub enum CodexWebSocketEvent {
    Text(String),
    Binary(Vec<u8>),
    Closed(Option<String>),
    Error(String),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WebSocketSendOutcome {
    pub reconnected: bool,
}

/// Codex API 执行器
pub struct CodexExecutor {
    pool: Arc<CodexPool>,
    client: ProxyClient,
    upstream_origin: String,
}

impl CodexExecutor {
    pub fn new(pool: Arc<CodexPool>) -> Result<Self, String> {
        let client = create_codex_streaming_proxy_client()?;

        Ok(Self {
            pool,
            client,
            upstream_origin: "https://chatgpt.com".to_string(),
        })
    }

    /// 透传执行：返回上游响应（包含原始状态码与头）
    pub async fn forward(
        &self,
        request: ForwardRequest,
    ) -> Result<(reqwest::Response, ForwardMeta), CodexError> {
        let active_count = self.pool.active_count().await;
        if active_count == 0 {
            return Err(CodexError::NoAvailableAccount);
        }

        let mapped_path = map_upstream_path(&request.path)?;
        let upstream_url = build_upstream_url(
            &self.upstream_origin,
            &mapped_path,
            request.query.as_deref(),
        );

        let mut attempted_ids = HashSet::new();
        let mut selection_budget = active_count.saturating_mul(3).max(1);
        let mut last_transport_error: Option<reqwest::Error> = None;

        while attempted_ids.len() < active_count && selection_budget > 0 {
            selection_budget -= 1;

            let Some(account) = self.pool.next_account().await else {
                break;
            };
            if !attempted_ids.insert(account.id.clone()) {
                continue;
            }

            let meta = ForwardMeta {
                request_id: uuid::Uuid::new_v4().to_string(),
                account_id: account.id.clone(),
                account_email: account.email.clone(),
                format: request.format.clone(),
                model: request.model.clone(),
                request_path: request.path.clone(),
                upstream_path: mapped_path.clone(),
                started_at: Instant::now(),
            };

            let response = match self.send_once(&upstream_url, &request, &account).await {
                Ok(resp) => resp,
                Err(err) => {
                    self.pool.record_failure(&account.id, None).await;
                    if is_retryable_transport_error(&err) && attempted_ids.len() < active_count {
                        last_transport_error = Some(err);
                        continue;
                    }
                    return Err(CodexError::ExecutionError(format_transport_error(&err)));
                }
            };

            let status = response.status();
            if status.is_success() {
                self.pool.record_success(&account.id).await;
                return Ok((response, meta));
            }

            self.pool
                .record_failure(&account.id, Some(status.as_u16()))
                .await;

            if should_retry_status(status) && attempted_ids.len() < active_count {
                continue;
            }

            return Ok((response, meta));
        }

        if let Some(err) = last_transport_error {
            return Err(CodexError::ExecutionError(format_transport_error(&err)));
        }

        Err(CodexError::NoAvailableAccount)
    }

    pub async fn connect_websocket(
        &self,
        request: WebSocketForwardRequest,
    ) -> Result<(CodexWebSocketSession, HeaderMap), CodexError> {
        let active_count = self.pool.active_count().await;
        if active_count == 0 {
            return Err(CodexError::NoAvailableAccount);
        }

        let mapped_path = map_upstream_path(&request.path)?;
        let upstream_url = build_upstream_websocket_url(
            &self.upstream_origin,
            &mapped_path,
            request.query.as_deref(),
        )?;

        let mut attempted_ids = HashSet::new();
        let mut selection_budget = active_count.saturating_mul(3).max(1);
        let mut last_transport_error: Option<String> = None;

        while attempted_ids.len() < active_count && selection_budget > 0 {
            selection_budget -= 1;

            let Some(account) = self.pool.next_account().await else {
                break;
            };
            if !attempted_ids.insert(account.id.clone()) {
                continue;
            }

            let upstream_headers =
                build_websocket_request_headers(&request.headers, &account, None)
                    .map_err(CodexError::ExecutionError)?;
            let proxy_config =
                resolve_active_websocket_proxy_config().map_err(CodexError::ExecutionError)?;

            match open_upstream_websocket(&upstream_url, &upstream_headers, proxy_config.as_ref())
                .await
            {
                Ok((connection, response_headers)) => {
                    self.pool.record_success(&account.id).await;

                    let mut session = CodexWebSocketSession::new(
                        self.pool.clone(),
                        account,
                        request.path,
                        mapped_path,
                        upstream_url,
                        upstream_headers,
                        proxy_config.clone(),
                        connection,
                    );
                    let downstream_headers = session.update_handshake_state(&response_headers);
                    return Ok((session, downstream_headers));
                }
                Err(WebSocketConnectError::Http { status, message }) => {
                    self.pool
                        .record_failure(&account.id, Some(status.as_u16()))
                        .await;

                    if should_retry_status(status) && attempted_ids.len() < active_count {
                        continue;
                    }

                    return Err(CodexError::ExecutionError(message));
                }
                Err(WebSocketConnectError::Transport { message, retryable }) => {
                    self.pool.record_failure(&account.id, None).await;

                    if retryable && attempted_ids.len() < active_count {
                        last_transport_error = Some(message);
                        continue;
                    }

                    return Err(CodexError::ExecutionError(message));
                }
            }
        }

        if let Some(message) = last_transport_error {
            return Err(CodexError::ExecutionError(message));
        }

        Err(CodexError::NoAvailableAccount)
    }

    async fn send_once(
        &self,
        url: &str,
        request: &ForwardRequest,
        account: &CodexPoolAccount,
    ) -> Result<reqwest::Response, reqwest::Error> {
        let builder = self.client.request(request.method.clone(), url);
        let builder = apply_forward_headers(builder, &request.headers, account);

        builder.body(request.body.clone()).send().await
    }
}

pub struct CodexWebSocketSession {
    pool: Arc<CodexPool>,
    account: CodexPoolAccount,
    request_path: String,
    upstream_path: String,
    upstream_url: String,
    upstream_request_headers: HeaderMap,
    proxy_config: Option<ProxyConfig>,
    turn_state: Option<String>,
    connection: Option<UpstreamWebSocketConnection>,
}

impl CodexWebSocketSession {
    fn new(
        pool: Arc<CodexPool>,
        account: CodexPoolAccount,
        request_path: String,
        upstream_path: String,
        upstream_url: String,
        upstream_request_headers: HeaderMap,
        proxy_config: Option<ProxyConfig>,
        connection: UpstreamWebSocketConnection,
    ) -> Self {
        Self {
            pool,
            account,
            request_path,
            upstream_path,
            upstream_url,
            upstream_request_headers,
            proxy_config,
            turn_state: None,
            connection: Some(connection),
        }
    }

    pub fn account_id(&self) -> &str {
        &self.account.id
    }

    pub fn account_email(&self) -> &str {
        &self.account.email
    }

    pub fn request_path(&self) -> &str {
        &self.request_path
    }

    pub fn upstream_path(&self) -> &str {
        &self.upstream_path
    }

    pub fn has_active_connection(&self) -> bool {
        self.connection.is_some()
    }

    pub async fn send_text(&mut self, text: String) -> Result<WebSocketSendOutcome, String> {
        let outcome = self.ensure_connected().await?;
        let Some(connection) = self.connection.as_ref() else {
            return Err("Upstream websocket is not connected".to_string());
        };

        connection.send(Message::Text(text)).await.map_err(|err| {
            self.connection = None;
            format_websocket_send_error(&err)
        })?;

        Ok(outcome)
    }

    pub async fn send_binary(&mut self, payload: Vec<u8>) -> Result<WebSocketSendOutcome, String> {
        let outcome = self.ensure_connected().await?;
        let Some(connection) = self.connection.as_ref() else {
            return Err("Upstream websocket is not connected".to_string());
        };

        connection
            .send(Message::Binary(payload))
            .await
            .map_err(|err| {
                self.connection = None;
                format_websocket_send_error(&err)
            })?;

        Ok(outcome)
    }

    pub async fn close(&mut self) {
        if let Some(connection) = self.connection.take() {
            let _ = connection.close().await;
        }
    }

    pub async fn next_event(&mut self) -> Option<CodexWebSocketEvent> {
        self.next_event_with_idle_timeout(UPSTREAM_WEBSOCKET_IDLE_TIMEOUT)
            .await
    }

    async fn next_event_with_idle_timeout(
        &mut self,
        idle_timeout: Duration,
    ) -> Option<CodexWebSocketEvent> {
        loop {
            let next = {
                let connection = self.connection.as_mut()?;
                tokio::time::timeout(idle_timeout, connection.next()).await
            };

            match next {
                Ok(Some(Ok(message))) => match normalize_upstream_websocket_message(message) {
                    Ok(Message::Text(text)) => return Some(CodexWebSocketEvent::Text(text)),
                    Ok(Message::Binary(data)) => return Some(CodexWebSocketEvent::Binary(data)),
                    Ok(Message::Close(frame)) => {
                        self.connection = None;
                        return Some(CodexWebSocketEvent::Closed(close_reason(frame)));
                    }
                    Ok(Message::Ping(_)) | Ok(Message::Pong(_)) | Ok(Message::Frame(_)) => {
                        continue;
                    }
                    Err(message) => {
                        self.connection = None;
                        return Some(CodexWebSocketEvent::Error(message));
                    }
                },
                Ok(Some(Err(err))) => {
                    self.connection = None;
                    return Some(CodexWebSocketEvent::Error(format_websocket_error(&err)));
                }
                Ok(None) => {
                    self.connection = None;
                    return Some(CodexWebSocketEvent::Closed(Some(
                        "Upstream websocket closed".to_string(),
                    )));
                }
                Err(_) => {
                    self.connection = None;
                    return Some(CodexWebSocketEvent::Error(format_websocket_idle_timeout(
                        idle_timeout,
                    )));
                }
            }
        }
    }

    fn update_handshake_state(&mut self, response_headers: &HeaderMap) -> HeaderMap {
        if let Some(turn_state) = response_headers
            .get(X_CODEX_TURN_STATE_HEADER)
            .and_then(|value| value.to_str().ok())
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            self.turn_state = Some(turn_state.to_string());
        }

        extract_forwardable_handshake_headers(response_headers)
    }

    async fn ensure_connected(&mut self) -> Result<WebSocketSendOutcome, String> {
        if self.connection.is_some() {
            return Ok(WebSocketSendOutcome { reconnected: false });
        }

        let proxy_config = resolve_active_websocket_proxy_config()?;
        let mut headers = self.upstream_request_headers.clone();
        if let Some(turn_state) = self.turn_state.as_deref() {
            insert_header_value(&mut headers, X_CODEX_TURN_STATE_HEADER, turn_state)?;
        }

        let (connection, response_headers) =
            open_upstream_websocket(&self.upstream_url, &headers, proxy_config.as_ref())
                .await
                .map_err(|err| match err {
                    WebSocketConnectError::Http { message, .. } => message,
                    WebSocketConnectError::Transport { message, .. } => message,
                })?;

        self.pool.record_success(&self.account.id).await;
        self.proxy_config = proxy_config;
        self.connection = Some(connection);
        self.update_handshake_state(&response_headers);
        Ok(WebSocketSendOutcome { reconnected: true })
    }

    #[cfg(test)]
    async fn ensure_connected_with_test<LoadProxyConfig, OpenWebSocket, OpenFuture>(
        &mut self,
        load_proxy_config: LoadProxyConfig,
        open_websocket: OpenWebSocket,
    ) -> Result<WebSocketSendOutcome, String>
    where
        LoadProxyConfig: Fn() -> Result<Option<ProxyConfig>, String>,
        OpenWebSocket: Fn(String, HeaderMap, Option<ProxyConfig>) -> OpenFuture,
        OpenFuture: Future<
            Output = Result<(UpstreamWebSocketConnection, HeaderMap), WebSocketConnectError>,
        >,
    {
        if self.connection.is_some() {
            return Ok(WebSocketSendOutcome { reconnected: false });
        }

        let proxy_config = load_proxy_config()?;
        let mut headers = self.upstream_request_headers.clone();
        if let Some(turn_state) = self.turn_state.as_deref() {
            insert_header_value(&mut headers, X_CODEX_TURN_STATE_HEADER, turn_state)?;
        }

        let (connection, response_headers) =
            open_websocket(self.upstream_url.clone(), headers, proxy_config.clone())
                .await
                .map_err(|err| match err {
                    WebSocketConnectError::Http { message, .. } => message,
                    WebSocketConnectError::Transport { message, .. } => message,
                })?;

        self.pool.record_success(&self.account.id).await;
        self.proxy_config = proxy_config;
        self.connection = Some(connection);
        self.update_handshake_state(&response_headers);
        Ok(WebSocketSendOutcome { reconnected: true })
    }
}

trait AsyncReadWrite: AsyncRead + AsyncWrite {}

impl<T> AsyncReadWrite for T where T: AsyncRead + AsyncWrite + ?Sized {}

type UpstreamTransportStream = Box<dyn AsyncReadWrite + Send + Unpin>;
type UpstreamWebSocketStream = WebSocketStream<MaybeTlsStream<UpstreamTransportStream>>;

struct UpstreamWebSocketConnection {
    tx_command: mpsc::Sender<UpstreamWebSocketCommand>,
    rx_event: mpsc::UnboundedReceiver<Result<Message, tungstenite::Error>>,
    pump_task: tokio::task::JoinHandle<()>,
}

enum UpstreamWebSocketCommand {
    Send {
        message: Message,
        tx_result: oneshot::Sender<Result<(), tungstenite::Error>>,
    },
    Close {
        tx_result: oneshot::Sender<Result<(), tungstenite::Error>>,
    },
}

impl UpstreamWebSocketConnection {
    fn new(inner: UpstreamWebSocketStream) -> Self {
        let (tx_command, mut rx_command) = mpsc::channel::<UpstreamWebSocketCommand>(32);
        let (tx_event, rx_event) = mpsc::unbounded_channel::<Result<Message, tungstenite::Error>>();

        let pump_task = tokio::spawn(async move {
            let mut inner = inner;

            loop {
                tokio::select! {
                    command = rx_command.recv() => {
                        let Some(command) = command else {
                            break;
                        };

                        match command {
                            UpstreamWebSocketCommand::Send { message, tx_result } => {
                                let result = inner.send(message).await;
                                let should_break = result.is_err();
                                let _ = tx_result.send(result);
                                if should_break {
                                    break;
                                }
                            }
                            UpstreamWebSocketCommand::Close { tx_result } => {
                                let result = inner.send(Message::Close(None)).await;
                                let _ = tx_result.send(result);
                                break;
                            }
                        }
                    }
                    message = inner.next() => {
                        let Some(message) = message else {
                            break;
                        };

                        match message {
                            Ok(Message::Ping(payload)) => {
                                if let Err(err) = inner.send(Message::Pong(payload)).await {
                                    let _ = tx_event.send(Err(err));
                                    break;
                                }
                            }
                            Ok(Message::Pong(_)) | Ok(Message::Frame(_)) => {}
                            Ok(message @ (Message::Text(_) | Message::Binary(_) | Message::Close(_))) => {
                                let is_close = matches!(message, Message::Close(_));
                                if tx_event.send(Ok(message)).is_err() {
                                    break;
                                }
                                if is_close {
                                    break;
                                }
                            }
                            Err(err) => {
                                let _ = tx_event.send(Err(err));
                                break;
                            }
                        }
                    }
                }
            }
        });

        Self {
            tx_command,
            rx_event,
            pump_task,
        }
    }

    async fn send(&self, message: Message) -> Result<(), tungstenite::Error> {
        self.request(|tx_result| UpstreamWebSocketCommand::Send { message, tx_result })
            .await
    }

    async fn close(self) -> Result<(), tungstenite::Error> {
        self.request(|tx_result| UpstreamWebSocketCommand::Close { tx_result })
            .await
    }

    async fn next(&mut self) -> Option<Result<Message, tungstenite::Error>> {
        self.rx_event.recv().await
    }

    async fn request(
        &self,
        make_command: impl FnOnce(
            oneshot::Sender<Result<(), tungstenite::Error>>,
        ) -> UpstreamWebSocketCommand,
    ) -> Result<(), tungstenite::Error> {
        let (tx_result, rx_result) = oneshot::channel();

        if self.tx_command.send(make_command(tx_result)).await.is_err() {
            return Err(tungstenite::Error::ConnectionClosed);
        }

        rx_result
            .await
            .unwrap_or(Err(tungstenite::Error::ConnectionClosed))
    }

    #[cfg(test)]
    fn from_test_receiver(
        rx_event: mpsc::UnboundedReceiver<Result<Message, tungstenite::Error>>,
    ) -> Self {
        let (tx_command, _rx_command) = mpsc::channel::<UpstreamWebSocketCommand>(1);
        let pump_task = tokio::spawn(std::future::pending());

        Self {
            tx_command,
            rx_event,
            pump_task,
        }
    }
}

impl Drop for UpstreamWebSocketConnection {
    fn drop(&mut self) {
        self.pump_task.abort();
    }
}

enum WebSocketConnectError {
    Http { status: StatusCode, message: String },
    Transport { message: String, retryable: bool },
}

pub(crate) fn map_upstream_path(path: &str) -> Result<String, CodexError> {
    if path == "/v1" {
        return Ok("/backend-api/codex".to_string());
    }

    if let Some(tail) = path.strip_prefix("/v1/") {
        return Ok(format!("/backend-api/codex/{}", tail));
    }

    if path == "/backend-api/codex" || path.starts_with("/backend-api/codex/") {
        return Ok(path.to_string());
    }

    Err(CodexError::InvalidRequest(format!(
        "Unsupported Codex path: {}",
        path
    )))
}

pub(crate) fn build_upstream_websocket_url(
    origin: &str,
    path: &str,
    raw_query: Option<&str>,
) -> Result<String, CodexError> {
    let http_url = build_upstream_url(origin, path, raw_query);
    let mut parsed = Url::parse(&http_url)
        .map_err(|err| CodexError::InvalidRequest(format!("Invalid upstream URL: {}", err)))?;

    let target_scheme = match parsed.scheme() {
        "https" => "wss",
        "http" => "ws",
        other => {
            return Err(CodexError::InvalidRequest(format!(
                "Unsupported upstream websocket scheme: {}",
                other
            )));
        }
    };

    parsed.set_scheme(target_scheme).map_err(|_| {
        CodexError::InvalidRequest("Failed to convert upstream websocket scheme".to_string())
    })?;

    Ok(parsed.to_string())
}

fn build_upstream_url(origin: &str, path: &str, raw_query: Option<&str>) -> String {
    let mut url = format!("{}{}", origin, path);
    if let Some(query) = raw_query.map(str::trim).filter(|q| !q.is_empty()) {
        url.push('?');
        url.push_str(query);
    }
    url
}

fn apply_forward_headers(
    mut builder: RequestBuilder,
    headers: &HeaderMap,
    account: &CodexPoolAccount,
) -> RequestBuilder {
    let mut has_user_agent = false;
    let mut has_openai_beta = false;
    let mut has_originator = false;

    for (name, value) in headers.iter() {
        if should_strip_request_header(name.as_str()) {
            continue;
        }

        if name.as_str().eq_ignore_ascii_case("user-agent") {
            has_user_agent = true;
        }
        if name.as_str().eq_ignore_ascii_case("openai-beta") {
            has_openai_beta = true;
        }
        if name.as_str().eq_ignore_ascii_case("originator") {
            has_originator = true;
        }

        builder = builder.header(name, value.clone());
    }

    builder = builder
        .header("Authorization", format!("Bearer {}", account.access_token))
        .header("chatgpt-account-id", account.chatgpt_account_id.clone());

    if !has_user_agent {
        builder = builder.header("User-Agent", DEFAULT_USER_AGENT);
    }
    if !has_openai_beta {
        builder = builder.header("OpenAI-Beta", "responses=experimental");
    }
    if !has_originator {
        builder = builder.header("originator", DEFAULT_ORIGINATOR);
    }

    builder
}

fn build_websocket_request_headers(
    headers: &HeaderMap,
    account: &CodexPoolAccount,
    turn_state: Option<&str>,
) -> Result<HeaderMap, String> {
    let mut forwarded = HeaderMap::new();
    let mut has_user_agent = false;
    let mut has_originator = false;

    for (name, value) in headers.iter() {
        if should_strip_websocket_request_header(name.as_str()) {
            continue;
        }

        if name.as_str().eq_ignore_ascii_case("user-agent") {
            has_user_agent = true;
        }
        if name.as_str().eq_ignore_ascii_case("originator") {
            has_originator = true;
        }

        forwarded.append(name.clone(), value.clone());
    }

    insert_header_value(
        &mut forwarded,
        "Authorization",
        &format!("Bearer {}", account.access_token),
    )?;
    insert_header_value(
        &mut forwarded,
        "chatgpt-account-id",
        &account.chatgpt_account_id,
    )?;

    if !has_user_agent {
        insert_header_value(&mut forwarded, "User-Agent", DEFAULT_USER_AGENT)?;
    }
    if !has_originator {
        insert_header_value(&mut forwarded, "originator", DEFAULT_ORIGINATOR)?;
    }

    ensure_websocket_beta_header(&mut forwarded)?;

    if let Some(turn_state) = turn_state.map(str::trim).filter(|value| !value.is_empty()) {
        insert_header_value(&mut forwarded, X_CODEX_TURN_STATE_HEADER, turn_state)?;
    }

    Ok(forwarded)
}

fn should_strip_request_header(header_name: &str) -> bool {
    matches!(
        header_name.to_ascii_lowercase().as_str(),
        "host"
            | "content-length"
            | "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
            | "authorization"
            | "x-api-key"
            | "chatgpt-account-id"
    )
}

fn should_strip_websocket_request_header(header_name: &str) -> bool {
    let lowered = header_name.to_ascii_lowercase();
    lowered.starts_with("sec-websocket-")
        || matches!(
            lowered.as_str(),
            "host"
                | "content-length"
                | "connection"
                | "keep-alive"
                | "proxy-authenticate"
                | "proxy-authorization"
                | "te"
                | "trailer"
                | "transfer-encoding"
                | "upgrade"
                | "authorization"
                | "x-api-key"
                | "chatgpt-account-id"
                | "cookie"
        )
}

fn should_retry_status(status: StatusCode) -> bool {
    matches!(
        status.as_u16(),
        401 | 403 | 408 | 429 | 500 | 502 | 503 | 504
    )
}

fn is_retryable_transport_error(err: &reqwest::Error) -> bool {
    err.is_timeout() || err.is_connect()
}

fn format_transport_error(err: &reqwest::Error) -> String {
    if err.is_timeout() || err.is_connect() {
        return format!(
            "Request failed: {}. Upstream connection timed out; check proxy settings and network reachability.",
            err
        );
    }

    format!("Request failed: {}", err)
}

fn resolve_active_websocket_proxy_config() -> Result<Option<ProxyConfig>, String> {
    let proxy_config = active_proxy_config();
    validate_websocket_proxy_support(proxy_config.as_ref())?;
    Ok(proxy_config)
}

fn validate_websocket_proxy_support(config: Option<&ProxyConfig>) -> Result<(), String> {
    let Some(config) = config else {
        return Ok(());
    };

    if !config.enabled {
        return Ok(());
    }

    match &config.proxy_type {
        ProxyType::Http | ProxyType::Https | ProxyType::Socks5 => Ok(()),
        ProxyType::System => Err(
            "Responses websocket passthrough does not support ATM system proxy mode yet because websocket dialing cannot currently resolve and reuse the system proxy endpoint."
                .to_string(),
        ),
        ProxyType::CustomUrl => Err(
            "Responses websocket passthrough does not support ATM custom_url proxy mode because CustomUrl is an HTTP path-rewrite relay, not a transparent websocket proxy."
                .to_string(),
        ),
    }
}

fn insert_header_value(
    headers: &mut HeaderMap,
    name: &'static str,
    value: &str,
) -> Result<(), String> {
    let header_value = HeaderValue::from_str(value)
        .map_err(|err| format!("Invalid header value for {}: {}", name, err))?;
    headers.insert(name, header_value);
    Ok(())
}

fn ensure_websocket_beta_header(headers: &mut HeaderMap) -> Result<(), String> {
    let existing = headers
        .get("openai-beta")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty());

    let header_value = match existing {
        Some(existing)
            if existing
                .split(',')
                .any(|entry| entry.trim() == RESPONSES_WS_BETA_HEADER_VALUE) =>
        {
            existing.to_string()
        }
        Some(existing) => format!("{}, {}", existing, RESPONSES_WS_BETA_HEADER_VALUE),
        None => RESPONSES_WS_BETA_HEADER_VALUE.to_string(),
    };

    insert_header_value(headers, "OpenAI-Beta", &header_value)
}

fn copy_headers_to_ws_request(target: &mut WsHeaderMap, source: &HeaderMap) -> Result<(), String> {
    for (name, value) in source.iter() {
        let ws_name = WsHeaderName::from_bytes(name.as_str().as_bytes())
            .map_err(|err| format!("Invalid websocket header name {}: {}", name, err))?;
        let ws_value = WsHeaderValue::from_bytes(value.as_bytes())
            .map_err(|err| format!("Invalid websocket header value for {}: {}", name, err))?;
        target.insert(ws_name, ws_value);
    }

    Ok(())
}

fn convert_ws_headers(source: &WsHeaderMap) -> Result<HeaderMap, String> {
    let mut converted = HeaderMap::new();

    for (name, value) in source.iter() {
        let header_name = HeaderName::from_bytes(name.as_str().as_bytes())
            .map_err(|err| format!("Invalid upstream websocket header name {}: {}", name, err))?;
        let header_value = HeaderValue::from_bytes(value.as_bytes()).map_err(|err| {
            format!(
                "Invalid upstream websocket header value for {}: {}",
                name, err
            )
        })?;
        converted.insert(header_name, header_value);
    }

    Ok(converted)
}

fn extract_forwardable_handshake_headers(headers: &HeaderMap) -> HeaderMap {
    let mut forwarded = HeaderMap::new();

    for name in [
        X_CODEX_TURN_STATE_HEADER,
        X_MODELS_ETAG_HEADER,
        X_REASONING_INCLUDED_HEADER,
        OPENAI_MODEL_HEADER,
    ] {
        if let Some(value) = headers.get(name) {
            forwarded.insert(name, value.clone());
        }
    }

    forwarded
}

#[derive(Debug, Clone)]
struct UpstreamSocketTarget {
    host: String,
    port: u16,
}

impl UpstreamSocketTarget {
    fn authority(&self) -> String {
        if self.host.contains(':') && !self.host.starts_with('[') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }
}

fn parse_upstream_socket_target(
    upstream_url: &str,
) -> Result<UpstreamSocketTarget, WebSocketConnectError> {
    let parsed = Url::parse(upstream_url).map_err(|err| WebSocketConnectError::Transport {
        message: format!("Invalid upstream websocket URL: {}", err),
        retryable: false,
    })?;

    let host = parsed
        .host_str()
        .map(str::to_string)
        .filter(|host| !host.is_empty())
        .ok_or_else(|| WebSocketConnectError::Transport {
            message: "Upstream websocket URL is missing a host".to_string(),
            retryable: false,
        })?;
    let port = parsed
        .port_or_known_default()
        .ok_or_else(|| WebSocketConnectError::Transport {
            message: "Upstream websocket URL is missing a port".to_string(),
            retryable: false,
        })?;

    Ok(UpstreamSocketTarget { host, port })
}

fn validate_proxy_endpoint(config: &ProxyConfig) -> Result<(), WebSocketConnectError> {
    if config.host.trim().is_empty() {
        return Err(WebSocketConnectError::Transport {
            message: format!(
                "ATM {} proxy is enabled but proxy host is empty",
                proxy_type_label(&config.proxy_type)
            ),
            retryable: false,
        });
    }

    Ok(())
}

fn proxy_type_label(proxy_type: &ProxyType) -> &'static str {
    match proxy_type {
        ProxyType::System => "system",
        ProxyType::Http => "http",
        ProxyType::Https => "https",
        ProxyType::Socks5 => "socks5",
        ProxyType::CustomUrl => "custom_url",
    }
}

fn active_proxy_type_label(proxy_config: Option<&ProxyConfig>) -> &'static str {
    match proxy_config {
        Some(config) if config.enabled => proxy_type_label(&config.proxy_type),
        _ => "direct",
    }
}

fn active_proxy_endpoint_label(proxy_config: Option<&ProxyConfig>) -> String {
    match proxy_config {
        Some(config) if config.enabled => match &config.proxy_type {
            ProxyType::Http | ProxyType::Https | ProxyType::Socks5 => {
                format!("{}:{}", config.host, config.port)
            }
            ProxyType::System => "system".to_string(),
            ProxyType::CustomUrl => config
                .custom_url
                .as_deref()
                .filter(|value| !value.trim().is_empty())
                .unwrap_or("custom_url")
                .to_string(),
        },
        _ => "direct".to_string(),
    }
}

fn format_websocket_transport_error_context(
    stage: &'static str,
    upstream_target: &str,
    proxy_config: Option<&ProxyConfig>,
    retryable: bool,
    detail: &str,
) -> String {
    format!(
        "Upstream websocket transport failed: stage={}, proxy_type={}, proxy_endpoint={}, upstream_target={}, retryable={}, detail={}",
        stage,
        active_proxy_type_label(proxy_config),
        active_proxy_endpoint_label(proxy_config),
        upstream_target,
        retryable,
        detail
    )
}

fn websocket_transport_error(
    stage: &'static str,
    upstream_target: &str,
    proxy_config: Option<&ProxyConfig>,
    retryable: bool,
    detail: impl Into<String>,
) -> WebSocketConnectError {
    let detail = detail.into();
    WebSocketConnectError::Transport {
        message: format_websocket_transport_error_context(
            stage,
            upstream_target,
            proxy_config,
            retryable,
            &detail,
        ),
        retryable,
    }
}

fn with_transport_context(
    err: WebSocketConnectError,
    stage: &'static str,
    upstream_target: &str,
    proxy_config: Option<&ProxyConfig>,
) -> WebSocketConnectError {
    match err {
        WebSocketConnectError::Http { .. } => err,
        WebSocketConnectError::Transport { message, retryable } => {
            websocket_transport_error(stage, upstream_target, proxy_config, retryable, message)
        }
    }
}

async fn dial_direct_upstream(
    target: &UpstreamSocketTarget,
) -> Result<UpstreamTransportStream, WebSocketConnectError> {
    let stream = TcpStream::connect((target.host.as_str(), target.port))
        .await
        .map_err(|err| WebSocketConnectError::Transport {
            message: format!(
                "Failed to connect to upstream websocket {}: {}",
                target.authority(),
                err
            ),
            retryable: true,
        })?;

    Ok(Box::new(stream))
}

async fn dial_http_proxy_upstream(
    target: &UpstreamSocketTarget,
    config: &ProxyConfig,
) -> Result<UpstreamTransportStream, WebSocketConnectError> {
    validate_proxy_endpoint(config)?;

    let stream = TcpStream::connect((config.host.as_str(), config.port))
        .await
        .map_err(|err| WebSocketConnectError::Transport {
            message: format!(
                "Failed to connect to ATM http proxy {}:{}: {}",
                config.host, config.port, err
            ),
            retryable: true,
        })?;
    let tunnel = establish_http_connect_tunnel(stream, target, config).await?;

    Ok(Box::new(tunnel))
}

async fn dial_https_proxy_upstream(
    target: &UpstreamSocketTarget,
    config: &ProxyConfig,
) -> Result<UpstreamTransportStream, WebSocketConnectError> {
    validate_proxy_endpoint(config)?;

    let stream = TcpStream::connect((config.host.as_str(), config.port))
        .await
        .map_err(|err| WebSocketConnectError::Transport {
            message: format!(
                "Failed to connect to ATM https proxy {}:{}: {}",
                config.host, config.port, err
            ),
            retryable: true,
        })?;

    let tls_connector =
        NativeTlsConnector::builder()
            .build()
            .map_err(|err| WebSocketConnectError::Transport {
                message: format!("Failed to build TLS connector for ATM https proxy: {}", err),
                retryable: false,
            })?;
    let tls_connector = TokioNativeTlsConnector::from(tls_connector);
    let tls_stream = tls_connector
        .connect(config.host.as_str(), stream)
        .await
        .map_err(|err| WebSocketConnectError::Transport {
            message: format!(
                "Failed to establish TLS with ATM https proxy {}:{}: {}",
                config.host, config.port, err
            ),
            retryable: true,
        })?;
    let tunnel = establish_http_connect_tunnel(tls_stream, target, config).await?;

    Ok(Box::new(tunnel))
}

async fn dial_socks5_proxy_upstream(
    target: &UpstreamSocketTarget,
    config: &ProxyConfig,
) -> Result<UpstreamTransportStream, WebSocketConnectError> {
    validate_proxy_endpoint(config)?;

    let stream = match config.username.as_deref() {
        Some(username) => {
            Socks5Stream::connect_with_password(
                (config.host.as_str(), config.port),
                (target.host.as_str(), target.port),
                username,
                config.password.as_deref().unwrap_or_default(),
            )
            .await
        }
        None => {
            Socks5Stream::connect(
                (config.host.as_str(), config.port),
                (target.host.as_str(), target.port),
            )
            .await
        }
    }
    .map_err(|err| WebSocketConnectError::Transport {
        message: format!(
            "Failed to connect to upstream websocket through ATM socks5 proxy {}:{}: {}",
            config.host, config.port, err
        ),
        retryable: true,
    })?;

    Ok(Box::new(stream))
}

async fn dial_upstream_transport(
    target: &UpstreamSocketTarget,
    proxy_config: Option<&ProxyConfig>,
) -> Result<UpstreamTransportStream, WebSocketConnectError> {
    match proxy_config {
        None => dial_direct_upstream(target).await,
        Some(config) if !config.enabled => dial_direct_upstream(target).await,
        Some(config) => match &config.proxy_type {
            ProxyType::Http => dial_http_proxy_upstream(target, config).await,
            ProxyType::Https => dial_https_proxy_upstream(target, config).await,
            ProxyType::Socks5 => dial_socks5_proxy_upstream(target, config).await,
            ProxyType::System => Err(WebSocketConnectError::Transport {
                message:
                    "Responses websocket passthrough does not support ATM system proxy mode yet because websocket dialing cannot currently resolve and reuse the system proxy endpoint."
                        .to_string(),
                retryable: false,
            }),
            ProxyType::CustomUrl => Err(WebSocketConnectError::Transport {
                message:
                    "Responses websocket passthrough does not support ATM custom_url proxy mode because CustomUrl is an HTTP path-rewrite relay, not a transparent websocket proxy."
                        .to_string(),
                retryable: false,
            }),
        },
    }
}

fn build_http_connect_request(target: &UpstreamSocketTarget, config: &ProxyConfig) -> String {
    let authority = target.authority();
    let mut request = format!(
        "CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\nProxy-Connection: Keep-Alive\r\n"
    );

    if let Some(proxy_authorization) = build_proxy_authorization_header(config) {
        request.push_str("Proxy-Authorization: ");
        request.push_str(&proxy_authorization);
        request.push_str("\r\n");
    }

    request.push_str("\r\n");
    request
}

fn build_proxy_authorization_header(config: &ProxyConfig) -> Option<String> {
    config.username.as_deref().map(|username| {
        let password = config.password.as_deref().unwrap_or_default();
        let credentials = format!("{}:{}", username, password);
        let encoded = base64::engine::general_purpose::STANDARD.encode(credentials);
        format!("Basic {}", encoded)
    })
}

async fn establish_http_connect_tunnel<S>(
    mut stream: S,
    target: &UpstreamSocketTarget,
    config: &ProxyConfig,
) -> Result<S, WebSocketConnectError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let request = build_http_connect_request(target, config);
    stream
        .write_all(request.as_bytes())
        .await
        .map_err(|err| WebSocketConnectError::Transport {
            message: format!(
                "Failed to send CONNECT request to ATM {} proxy {}:{}: {}",
                proxy_type_label(&config.proxy_type),
                config.host,
                config.port,
                err
            ),
            retryable: true,
        })?;
    stream
        .flush()
        .await
        .map_err(|err| WebSocketConnectError::Transport {
            message: format!(
                "Failed to flush CONNECT request to ATM {} proxy {}:{}: {}",
                proxy_type_label(&config.proxy_type),
                config.host,
                config.port,
                err
            ),
            retryable: true,
        })?;

    let response = read_http_connect_response(&mut stream)
        .await
        .map_err(|message| WebSocketConnectError::Transport {
            message,
            retryable: true,
        })?;
    let status = parse_http_connect_response_status(&response).map_err(|message| {
        WebSocketConnectError::Transport {
            message,
            retryable: false,
        }
    })?;

    if status != StatusCode::OK {
        let status_text = status.canonical_reason().unwrap_or("unknown");
        return Err(WebSocketConnectError::Transport {
            message: format!(
                "ATM {} proxy CONNECT tunnel failed with status {} {}",
                proxy_type_label(&config.proxy_type),
                status.as_u16(),
                status_text
            ),
            retryable: false,
        });
    }

    Ok(stream)
}

async fn read_http_connect_response<S>(stream: &mut S) -> Result<Vec<u8>, String>
where
    S: AsyncRead + Unpin,
{
    let mut response = Vec::with_capacity(1024);
    let mut chunk = [0_u8; 1024];

    loop {
        let read = stream
            .read(&mut chunk)
            .await
            .map_err(|err| format!("Failed to read CONNECT response from proxy: {}", err))?;
        if read == 0 {
            return Err("Proxy closed the CONNECT response before completing headers".to_string());
        }

        response.extend_from_slice(&chunk[..read]);
        if response.windows(4).any(|window| window == b"\r\n\r\n") {
            return Ok(response);
        }
        if response.len() > HTTP_CONNECT_RESPONSE_HEADER_LIMIT {
            return Err(format!(
                "CONNECT response headers exceeded {} bytes",
                HTTP_CONNECT_RESPONSE_HEADER_LIMIT
            ));
        }
    }
}

fn parse_http_connect_response_status(response: &[u8]) -> Result<StatusCode, String> {
    let header_end = response
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|index| index + 4)
        .ok_or_else(|| "CONNECT response headers were incomplete".to_string())?;
    let head = std::str::from_utf8(&response[..header_end])
        .map_err(|err| format!("CONNECT response was not valid UTF-8: {}", err))?;
    let status_line = head
        .lines()
        .next()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .ok_or_else(|| "CONNECT response was missing a status line".to_string())?;
    let mut parts = status_line.split_whitespace();
    let version = parts
        .next()
        .ok_or_else(|| "CONNECT response was missing an HTTP version".to_string())?;
    if !version.starts_with("HTTP/") {
        return Err(format!(
            "CONNECT response did not start with an HTTP status line: {}",
            status_line
        ));
    }
    let status = parts
        .next()
        .ok_or_else(|| "CONNECT response was missing a status code".to_string())?;
    let status = status
        .parse::<u16>()
        .map_err(|err| format!("CONNECT response status code was invalid: {}", err))?;

    StatusCode::from_u16(status)
        .map_err(|err| format!("CONNECT response status code was invalid: {}", err))
}

async fn open_upstream_websocket(
    upstream_url: &str,
    headers: &HeaderMap,
    proxy_config: Option<&ProxyConfig>,
) -> Result<(UpstreamWebSocketConnection, HeaderMap), WebSocketConnectError> {
    let mut request = upstream_url.into_client_request().map_err(|err| {
        websocket_transport_error(
            "request_build",
            upstream_url,
            proxy_config,
            false,
            format!("Failed to build upstream websocket request: {}", err),
        )
    })?;

    copy_headers_to_ws_request(request.headers_mut(), headers).map_err(|message| {
        websocket_transport_error(
            "request_headers",
            upstream_url,
            proxy_config,
            false,
            message,
        )
    })?;

    let upstream_target = parse_upstream_socket_target(upstream_url)
        .map_err(|err| with_transport_context(err, "resolve_target", upstream_url, proxy_config))?;
    let upstream_target_label = upstream_target.authority();
    let handshake_target = upstream_target_label.clone();
    let connect_result = tokio::time::timeout(UPSTREAM_WEBSOCKET_CONNECT_TIMEOUT, async {
        let stream = dial_upstream_transport(&upstream_target, proxy_config)
            .await
            .map_err(|err| {
                with_transport_context(err, "transport_dial", &handshake_target, proxy_config)
            })?;
        client_async_tls_with_config(request, stream, None, None)
            .await
            .map_err(map_websocket_connect_error)
            .map_err(|err| {
                with_transport_context(err, "websocket_handshake", &handshake_target, proxy_config)
            })
    })
    .await;

    let (stream, response) = match connect_result {
        Ok(Ok(pair)) => pair,
        Ok(Err(err)) => return Err(err),
        Err(_) => {
            return Err(websocket_transport_error(
                "connect_timeout",
                &upstream_target_label,
                proxy_config,
                true,
                format!(
                    "Upstream websocket connect timed out after {}s",
                    UPSTREAM_WEBSOCKET_CONNECT_TIMEOUT.as_secs()
                ),
            ));
        }
    };

    let response_headers = convert_ws_headers(response.headers()).map_err(|message| {
        websocket_transport_error(
            "response_headers",
            &upstream_target_label,
            proxy_config,
            false,
            message,
        )
    })?;

    Ok((UpstreamWebSocketConnection::new(stream), response_headers))
}

fn map_websocket_connect_error(err: tungstenite::Error) -> WebSocketConnectError {
    match err {
        tungstenite::Error::Http(response) => {
            let status =
                StatusCode::from_u16(response.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
            WebSocketConnectError::Http {
                status,
                message: format!(
                    "Upstream websocket handshake rejected with status {}",
                    status
                ),
            }
        }
        other => WebSocketConnectError::Transport {
            message: format_websocket_error(&other),
            retryable: is_retryable_websocket_transport_error(&other),
        },
    }
}

fn is_retryable_websocket_transport_error(err: &tungstenite::Error) -> bool {
    matches!(
        err,
        tungstenite::Error::ConnectionClosed
            | tungstenite::Error::AlreadyClosed
            | tungstenite::Error::Io(_)
            | tungstenite::Error::Tls(_)
    )
}

fn format_websocket_error(err: &tungstenite::Error) -> String {
    match err {
        tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed => {
            "Upstream websocket connection closed".to_string()
        }
        _ => format!("Upstream websocket error: {}", err),
    }
}

fn format_websocket_idle_timeout(idle_timeout: Duration) -> String {
    format!(
        "Upstream websocket idle timeout after {}s",
        idle_timeout.as_secs()
    )
}

fn format_websocket_send_error(err: &tungstenite::Error) -> String {
    match err {
        tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed => {
            "Failed to send websocket request because the upstream connection is closed".to_string()
        }
        _ => format!("Failed to send websocket request: {}", err),
    }
}

fn normalize_upstream_websocket_message(message: Message) -> Result<Message, String> {
    match message {
        Message::Text(text) => normalize_upstream_websocket_text(text).map(Message::Text),
        other => Ok(other),
    }
}

fn normalize_upstream_websocket_text(text: String) -> Result<String, String> {
    let Ok(mut value) = serde_json::from_str::<serde_json::Value>(&text) else {
        return Ok(text);
    };

    let Some(payload_type) = value.get("type").and_then(|value| value.as_str()) else {
        return Ok(text);
    };

    if payload_type != "response.done" {
        return Ok(text);
    }

    if let Some(slot) = value.get_mut("type") {
        *slot = serde_json::Value::String("response.completed".to_string());
    }

    serde_json::to_string(&value)
        .map_err(|err| format!("Failed to normalize upstream websocket payload: {}", err))
}

fn close_reason(frame: Option<tungstenite::protocol::CloseFrame<'static>>) -> Option<String> {
    frame
        .map(|frame| frame.reason.to_string())
        .map(|reason| reason.trim().to_string())
        .filter(|reason| !reason.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use warp::http::HeaderValue;

    fn sample_account() -> CodexPoolAccount {
        CodexPoolAccount {
            id: "acc_1".to_string(),
            email: "user@example.com".to_string(),
            access_token: "token_123".to_string(),
            refresh_token: None,
            id_token: None,
            expires_at: i64::MAX,
            chatgpt_account_id: "cgpt_acc".to_string(),
            chatgpt_user_id: None,
            organization_id: None,
            is_active: true,
            is_forbidden: false,
            last_used: None,
            last_refresh: None,
            cooldown_until: None,
            unavailable_reason: None,
            last_error_status: None,
            daily_quota: None,
            used_quota: 0,
            total_tokens_used: 0,
            codex_5h_used_percent: None,
            codex_7d_used_percent: None,
            plan_type: None,
            subscription_expires_at: None,
            tag: None,
            tag_color: None,
        }
    }

    fn sample_proxy_config(proxy_type: ProxyType, host: &str, port: u16) -> ProxyConfig {
        ProxyConfig {
            enabled: true,
            proxy_type,
            host: host.to_string(),
            port,
            username: None,
            password: None,
            custom_url: None,
        }
    }

    #[test]
    fn build_upstream_websocket_url_converts_https_to_wss() {
        let url = build_upstream_websocket_url(
            "https://chatgpt.com",
            "/backend-api/codex/responses",
            Some("a=1&b=2"),
        )
        .unwrap();

        assert_eq!(url, "wss://chatgpt.com/backend-api/codex/responses?a=1&b=2");
    }

    #[test]
    fn websocket_request_headers_strip_client_upgrade_headers_and_inject_auth() {
        let mut incoming = HeaderMap::new();
        incoming.insert("host", HeaderValue::from_static("localhost:8080"));
        incoming.insert("connection", HeaderValue::from_static("Upgrade"));
        incoming.insert("upgrade", HeaderValue::from_static("websocket"));
        incoming.insert("sec-websocket-key", HeaderValue::from_static("abc"));
        incoming.insert(
            "authorization",
            HeaderValue::from_static("Bearer downstream"),
        );
        incoming.insert("x-api-key", HeaderValue::from_static("key"));
        incoming.insert("originator", HeaderValue::from_static("custom-originator"));
        incoming.insert("OpenAI-Beta", HeaderValue::from_static("foo=bar"));

        let account = sample_account();

        let headers = build_websocket_request_headers(&incoming, &account, Some("turn_1")).unwrap();

        assert!(headers.get("host").is_none());
        assert!(headers.get("connection").is_none());
        assert!(headers.get("upgrade").is_none());
        assert!(headers.get("sec-websocket-key").is_none());
        assert!(headers.get("authorization").is_some());
        assert_eq!(
            headers
                .get("authorization")
                .and_then(|value| value.to_str().ok()),
            Some("Bearer token_123")
        );
        assert_eq!(
            headers
                .get("chatgpt-account-id")
                .and_then(|value| value.to_str().ok()),
            Some("cgpt_acc")
        );
        assert_eq!(
            headers
                .get("originator")
                .and_then(|value| value.to_str().ok()),
            Some("custom-originator")
        );
        assert_eq!(
            headers
                .get("x-codex-turn-state")
                .and_then(|value| value.to_str().ok()),
            Some("turn_1")
        );
        assert_eq!(
            headers
                .get("openai-beta")
                .and_then(|value| value.to_str().ok()),
            Some("foo=bar, responses_websockets=2026-02-06")
        );
    }

    #[test]
    fn normalize_upstream_websocket_text_maps_response_done_to_completed() {
        let payload = normalize_upstream_websocket_text(
            "{\"type\":\"response.done\",\"response\":{\"id\":\"resp_1\"}}".to_string(),
        )
        .unwrap();

        let value: serde_json::Value = serde_json::from_str(&payload).unwrap();
        assert_eq!(
            value.get("type").and_then(|value| value.as_str()),
            Some("response.completed")
        );
    }

    #[test]
    fn supported_proxy_types_are_allowed_for_websocket_passthrough() {
        for proxy_type in [ProxyType::Http, ProxyType::Https, ProxyType::Socks5] {
            let config = ProxyConfig {
                enabled: true,
                proxy_type,
                host: "127.0.0.1".to_string(),
                port: 7890,
                username: None,
                password: None,
                custom_url: None,
            };

            assert!(validate_websocket_proxy_support(Some(&config)).is_ok());
        }
    }

    #[test]
    fn system_proxy_is_rejected_for_websocket_passthrough() {
        let config = ProxyConfig {
            enabled: true,
            proxy_type: ProxyType::System,
            host: String::new(),
            port: 0,
            username: None,
            password: None,
            custom_url: None,
        };

        let error = validate_websocket_proxy_support(Some(&config)).unwrap_err();
        assert!(error.contains("system proxy mode"));
    }

    #[test]
    fn custom_url_proxy_is_rejected_for_websocket_passthrough() {
        let config = ProxyConfig {
            enabled: true,
            proxy_type: ProxyType::CustomUrl,
            host: String::new(),
            port: 0,
            username: None,
            password: None,
            custom_url: Some("https://example.com/proxy".to_string()),
        };

        let error = validate_websocket_proxy_support(Some(&config)).unwrap_err();
        assert!(error.contains("custom_url proxy mode"));
        assert!(error.contains("transparent websocket proxy"));
    }

    #[test]
    fn websocket_transport_context_includes_stage_and_proxy_metadata() {
        let proxy_config = sample_proxy_config(ProxyType::Http, "127.0.0.1", 7890);
        let error = websocket_transport_error(
            "transport_dial",
            "chatgpt.com:443",
            Some(&proxy_config),
            true,
            "dial failed",
        );

        match error {
            WebSocketConnectError::Transport { message, retryable } => {
                assert!(retryable);
                assert!(message.contains("stage=transport_dial"));
                assert!(message.contains("proxy_type=http"));
                assert!(message.contains("proxy_endpoint=127.0.0.1:7890"));
                assert!(message.contains("upstream_target=chatgpt.com:443"));
                assert!(message.contains("retryable=true"));
                assert!(message.contains("detail=dial failed"));
            }
            WebSocketConnectError::Http { .. } => panic!("expected transport error"),
        }
    }

    #[test]
    fn http_connect_request_includes_proxy_authorization_when_present() {
        let target = UpstreamSocketTarget {
            host: "chatgpt.com".to_string(),
            port: 443,
        };
        let config = ProxyConfig {
            enabled: true,
            proxy_type: ProxyType::Http,
            host: "proxy.example.com".to_string(),
            port: 8080,
            username: Some("user".to_string()),
            password: Some("pass".to_string()),
            custom_url: None,
        };

        let request = build_http_connect_request(&target, &config);

        assert!(
            request.starts_with("CONNECT chatgpt.com:443 HTTP/1.1\r\nHost: chatgpt.com:443\r\n")
        );
        assert!(request.contains("Proxy-Connection: Keep-Alive\r\n"));
        assert!(request.contains("Proxy-Authorization: Basic dXNlcjpwYXNz\r\n"));
        assert!(request.ends_with("\r\n\r\n"));
    }

    #[test]
    fn parse_http_connect_response_status_reads_status_code() {
        let status = parse_http_connect_response_status(
            b"HTTP/1.1 200 Connection established\r\nProxy-Agent: test\r\n\r\n",
        )
        .unwrap();
        assert_eq!(status, StatusCode::OK);

        let status = parse_http_connect_response_status(
            b"HTTP/1.1 407 Proxy Authentication Required\r\n\r\n",
        )
        .unwrap();
        assert_eq!(status, StatusCode::PROXY_AUTHENTICATION_REQUIRED);
    }

    #[tokio::test]
    async fn websocket_session_reconnect_uses_latest_proxy_config() {
        let (_tx_event, rx_event) = mpsc::unbounded_channel();
        let connection = UpstreamWebSocketConnection::from_test_receiver(rx_event);
        let initial_proxy = sample_proxy_config(ProxyType::Http, "127.0.0.1", 7890);
        let latest_proxy = sample_proxy_config(ProxyType::Socks5, "127.0.0.1", 1080);
        let mut session = CodexWebSocketSession::new(
            Arc::new(CodexPool::new()),
            sample_account(),
            "/v1/responses".to_string(),
            "/backend-api/codex/responses".to_string(),
            "wss://chatgpt.com/backend-api/codex/responses".to_string(),
            HeaderMap::new(),
            Some(initial_proxy),
            connection,
        );
        session.connection = None;

        let observed_proxy = Arc::new(Mutex::new(Vec::<Option<ProxyConfig>>::new()));
        let outcome = session
            .ensure_connected_with_test(|| Ok(Some(latest_proxy.clone())), {
                let observed_proxy = observed_proxy.clone();
                move |_url, _headers, proxy_config| {
                    observed_proxy.lock().unwrap().push(proxy_config);
                    let (_tx_event, rx_event) = mpsc::unbounded_channel();
                    std::future::ready(Ok((
                        UpstreamWebSocketConnection::from_test_receiver(rx_event),
                        HeaderMap::new(),
                    )))
                }
            })
            .await
            .unwrap();

        assert!(outcome.reconnected);
        let observed_proxy = observed_proxy.lock().unwrap();
        assert_eq!(observed_proxy.len(), 1);
        assert_eq!(
            observed_proxy[0].as_ref().map(|config| &config.proxy_type),
            Some(&ProxyType::Socks5)
        );
        assert_eq!(
            observed_proxy[0]
                .as_ref()
                .map(|config| config.host.as_str()),
            Some("127.0.0.1")
        );
        assert_eq!(
            observed_proxy[0].as_ref().map(|config| config.port),
            Some(1080)
        );
        assert_eq!(
            session
                .proxy_config
                .as_ref()
                .map(|config| &config.proxy_type),
            Some(&ProxyType::Socks5)
        );
        assert!(session.has_active_connection());
    }

    #[tokio::test]
    async fn websocket_session_reconnect_rejects_latest_unsupported_proxy_config() {
        let (_tx_event, rx_event) = mpsc::unbounded_channel();
        let connection = UpstreamWebSocketConnection::from_test_receiver(rx_event);
        let initial_proxy = sample_proxy_config(ProxyType::Http, "127.0.0.1", 7890);
        let unsupported_proxy = ProxyConfig {
            enabled: true,
            proxy_type: ProxyType::System,
            host: String::new(),
            port: 0,
            username: None,
            password: None,
            custom_url: None,
        };
        let mut session = CodexWebSocketSession::new(
            Arc::new(CodexPool::new()),
            sample_account(),
            "/v1/responses".to_string(),
            "/backend-api/codex/responses".to_string(),
            "wss://chatgpt.com/backend-api/codex/responses".to_string(),
            HeaderMap::new(),
            Some(initial_proxy),
            connection,
        );
        session.connection = None;

        let open_calls = Arc::new(Mutex::new(0_usize));
        let err = session
            .ensure_connected_with_test(
                || {
                    let proxy_config = Some(unsupported_proxy.clone());
                    validate_websocket_proxy_support(proxy_config.as_ref())?;
                    Ok(proxy_config)
                },
                {
                    let open_calls = open_calls.clone();
                    move |_url, _headers, _proxy_config| {
                        *open_calls.lock().unwrap() += 1;
                        let (_tx_event, rx_event) = mpsc::unbounded_channel();
                        std::future::ready(Ok((
                            UpstreamWebSocketConnection::from_test_receiver(rx_event),
                            HeaderMap::new(),
                        )))
                    }
                },
            )
            .await
            .unwrap_err();

        assert!(err.contains("system proxy mode"));
        assert_eq!(*open_calls.lock().unwrap(), 0);
        assert!(!session.has_active_connection());
        assert_eq!(
            session
                .proxy_config
                .as_ref()
                .map(|config| &config.proxy_type),
            Some(&ProxyType::Http)
        );
    }

    #[tokio::test]
    async fn websocket_session_can_reconnect_multiple_times() {
        let (_tx_event, rx_event) = mpsc::unbounded_channel();
        let connection = UpstreamWebSocketConnection::from_test_receiver(rx_event);
        let initial_proxy = sample_proxy_config(ProxyType::Http, "127.0.0.1", 7890);
        let reconnect_proxy_one = sample_proxy_config(ProxyType::Socks5, "127.0.0.1", 1080);
        let reconnect_proxy_two = sample_proxy_config(ProxyType::Https, "127.0.0.1", 8443);
        let mut session = CodexWebSocketSession::new(
            Arc::new(CodexPool::new()),
            sample_account(),
            "/v1/responses".to_string(),
            "/backend-api/codex/responses".to_string(),
            "wss://chatgpt.com/backend-api/codex/responses".to_string(),
            HeaderMap::new(),
            Some(initial_proxy),
            connection,
        );

        let open_calls = Arc::new(Mutex::new(Vec::<Option<ProxyConfig>>::new()));
        session.connection = None;
        let first_outcome = session
            .ensure_connected_with_test(|| Ok(Some(reconnect_proxy_one.clone())), {
                let open_calls = open_calls.clone();
                move |_url, _headers, proxy_config| {
                    open_calls.lock().unwrap().push(proxy_config);
                    let (_tx_event, rx_event) = mpsc::unbounded_channel();
                    std::future::ready(Ok((
                        UpstreamWebSocketConnection::from_test_receiver(rx_event),
                        HeaderMap::new(),
                    )))
                }
            })
            .await
            .unwrap();
        assert!(first_outcome.reconnected);
        assert!(session.has_active_connection());

        session.connection = None;
        let second_outcome = session
            .ensure_connected_with_test(|| Ok(Some(reconnect_proxy_two.clone())), {
                let open_calls = open_calls.clone();
                move |_url, _headers, proxy_config| {
                    open_calls.lock().unwrap().push(proxy_config);
                    let (_tx_event, rx_event) = mpsc::unbounded_channel();
                    std::future::ready(Ok((
                        UpstreamWebSocketConnection::from_test_receiver(rx_event),
                        HeaderMap::new(),
                    )))
                }
            })
            .await
            .unwrap();
        assert!(second_outcome.reconnected);
        assert!(session.has_active_connection());

        let open_calls = open_calls.lock().unwrap();
        assert_eq!(open_calls.len(), 2);
        assert_eq!(
            open_calls[0].as_ref().map(|config| &config.proxy_type),
            Some(&ProxyType::Socks5)
        );
        assert_eq!(
            open_calls[1].as_ref().map(|config| &config.proxy_type),
            Some(&ProxyType::Https)
        );
        assert_eq!(
            session
                .proxy_config
                .as_ref()
                .map(|config| &config.proxy_type),
            Some(&ProxyType::Https)
        );
    }

    #[tokio::test]
    async fn websocket_session_marks_connection_dead_after_idle_timeout() {
        let (_tx_event, rx_event) = mpsc::unbounded_channel();
        let connection = UpstreamWebSocketConnection::from_test_receiver(rx_event);
        let mut session = CodexWebSocketSession::new(
            Arc::new(CodexPool::new()),
            sample_account(),
            "/v1/responses".to_string(),
            "/backend-api/codex/responses".to_string(),
            "wss://chatgpt.com/backend-api/codex/responses".to_string(),
            HeaderMap::new(),
            None,
            connection,
        );

        let idle_timeout = Duration::from_millis(20);
        let event = session.next_event_with_idle_timeout(idle_timeout).await;

        assert_eq!(
            event,
            Some(CodexWebSocketEvent::Error(format_websocket_idle_timeout(
                idle_timeout
            )))
        );
        assert!(!session.has_active_connection());
    }
}
