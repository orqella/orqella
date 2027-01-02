//! Native-only scoped module WebSocket facade.
//!
//! This module has no browser listener or UI. A future native bridge consumes
//! `ScopedSocket` directly; handshakes use only the fixed coordinator-derived
//! loopback target and sealed page material through `DispatchPermit`, reusing
//! the owner connection epoch across handshake, frame reads, sends, and close.
//! Candidate/host permits can never open module sockets.

use super::dispatch::{DispatchCancelled, DispatchClass, DispatchPermit};
use super::transport::{
    ConnectionFence, VerifiedLocalHubTarget, mark_connection_seen, subscribe_connection,
    sync_connection, valid_module_id, valid_relative_module_path, wait_connection_change,
};
use crate::scoped_approvals::Destination;
use futures_util::{SinkExt, StreamExt};
use std::fmt;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::Instant as TokioInstant;
use tokio_tungstenite::connect_async_with_config;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::{HeaderValue, header};
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, WebSocketConfig};
use tokio_tungstenite::tungstenite::{Error as WsError, Message};

/// Matches the app broker's documented 32 MiB body/socket budget
/// (`docs/shell/WIRE.md`; `shell-kit/broker.js` `MAX_BODY`). Message and frame
/// bounds are equal so a normal unfragmented peer message at that budget is
/// not rejected below the message bound: this client's effective unfragmented
/// cap is 32 MiB. Core's intermediate WebSocket upgrade uses tungstenite
/// defaults (64 MiB message, 16 MiB frame), so end-to-end unfragmented frames
/// through Core remain limited to 16 MiB; larger payloads must be fragmented.
pub(crate) const MAX_SOCKET_MESSAGE_BYTES: usize = 32 * 1024 * 1024;
pub(crate) const MAX_SOCKET_FRAME_BYTES: usize = MAX_SOCKET_MESSAGE_BYTES;
const MAX_SOCKET_PROTOCOLS: usize = 32;
const MAX_SOCKET_PROTOCOL_BYTES: usize = 4096;
const MAX_SOCKET_QUERY_BYTES: usize = 2048;
const MAX_SOCKET_TOKEN_BYTES: usize = 256;
const MAX_SOCKET_PATH_BYTES: usize = 4096;
const MAX_SOCKET_QUERY_PAIRS: usize = 32;
const MAX_CONCURRENT_SOCKETS: usize = 64;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
const MESSAGE_SEND_TIMEOUT: Duration = Duration::from_secs(15);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(1);
const CONTROL_FLUSH_TIMEOUT: Duration = Duration::from_millis(250);

type LocalWebSocket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ScopedSocketRequest {
    module_id: String,
    relative_path: String,
    sidecar_query: Vec<(String, String)>,
    ws_token: String,
    protocols: Vec<String>,
}

impl fmt::Debug for ScopedSocketRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScopedSocketRequest")
            .field("module_id", &self.module_id)
            .field("relative_path", &self.relative_path)
            .field("sidecar_query_count", &self.sidecar_query.len())
            .field("ws_token", &"[redacted]")
            .field("protocols", &self.protocols)
            .finish()
    }
}

impl ScopedSocketRequest {
    /// Parse and validate the trusted host's `/m/{module}/ws/...` path and
    /// query. The `__orqella_ws` token is retained privately and never exposed
    /// by Debug or getters; other reserved `__orqella*` parameters are rejected.
    pub(crate) fn from_path_and_query(
        path_and_query: &str,
        protocols: Vec<String>,
    ) -> Result<Self, ScopedSocketError> {
        if path_and_query.is_empty()
            || path_and_query.len() > MAX_SOCKET_PATH_BYTES
            || path_and_query.contains('#')
            || path_and_query
                .bytes()
                .any(|byte| byte.is_ascii_control() || byte.is_ascii_whitespace())
        {
            return Err(ScopedSocketError::InvalidRequest(
                "invalid module socket path",
            ));
        }
        let (path, raw_query) = match path_and_query.split_once('?') {
            Some((path, query)) => (path, Some(query)),
            None => (path_and_query, None),
        };
        let Some(rest) = path.strip_prefix("/m/") else {
            return Err(ScopedSocketError::InvalidRequest(
                "module socket route requires /m/{module}/ws/...",
            ));
        };
        let Some((module_id, relative_path)) = rest.split_once("/ws/") else {
            return Err(ScopedSocketError::InvalidRequest(
                "module socket route requires /m/{module}/ws/...",
            ));
        };
        let valid_relative = valid_relative_module_path(relative_path)
            || (relative_path.ends_with('/')
                && valid_relative_module_path(relative_path.trim_end_matches('/')));
        if !valid_module_id(module_id) || !valid_relative {
            return Err(ScopedSocketError::InvalidRequest(
                "invalid module socket route",
            ));
        }
        let raw_query = raw_query.ok_or(ScopedSocketError::InvalidRequest(
            "module socket token is required",
        ))?;
        if raw_query.is_empty() || raw_query.len() > MAX_SOCKET_QUERY_BYTES {
            return Err(ScopedSocketError::InvalidRequest(
                "invalid module socket query",
            ));
        }
        if raw_query.contains(['#', '\\'])
            || raw_query
                .bytes()
                .any(|byte| byte.is_ascii_control() || byte.is_ascii_whitespace())
        {
            return Err(ScopedSocketError::InvalidRequest(
                "invalid module socket query",
            ));
        }
        let mut bytes = raw_query.bytes();
        while let Some(byte) = bytes.next() {
            if byte == b'%'
                && !matches!(
                    (bytes.next(), bytes.next()),
                    (Some(a), Some(b)) if a.is_ascii_hexdigit() && b.is_ascii_hexdigit()
                )
            {
                return Err(ScopedSocketError::InvalidRequest(
                    "invalid module socket query",
                ));
            }
        }
        let mut token = None;
        let mut sidecar_query = Vec::new();
        for (key, value) in url::form_urlencoded::parse(raw_query.as_bytes()) {
            if key.is_empty()
                || key.len() > 128
                || value.len() > 2048
                || key.chars().any(char::is_control)
                || value.chars().any(char::is_control)
            {
                return Err(ScopedSocketError::InvalidRequest(
                    "invalid module socket query",
                ));
            }
            if key == "__orqella_ws" {
                if token.is_some()
                    || value.is_empty()
                    || value.len() > MAX_SOCKET_TOKEN_BYTES
                    || value
                        .bytes()
                        .any(|byte| byte.is_ascii_control() || byte.is_ascii_whitespace())
                {
                    return Err(ScopedSocketError::InvalidRequest(
                        "invalid module socket token",
                    ));
                }
                token = Some(value.into_owned());
            } else if key.starts_with("__orqella") {
                return Err(ScopedSocketError::InvalidRequest(
                    "reserved module socket query parameter",
                ));
            } else {
                sidecar_query.push((key.into_owned(), value.into_owned()));
                if sidecar_query.len() > MAX_SOCKET_QUERY_PAIRS {
                    return Err(ScopedSocketError::InvalidRequest(
                        "too many module socket query parameters",
                    ));
                }
            }
        }
        let ws_token = token.ok_or(ScopedSocketError::InvalidRequest(
            "module socket token is required",
        ))?;
        validate_protocols(&protocols)?;
        Ok(Self {
            module_id: module_id.to_owned(),
            relative_path: relative_path.to_owned(),
            sidecar_query,
            ws_token,
            protocols,
        })
    }

    pub(crate) fn new(
        path_and_query: &str,
        protocols: Vec<String>,
    ) -> Result<Self, ScopedSocketError> {
        Self::from_path_and_query(path_and_query, protocols)
    }

    fn path_and_query(&self) -> Result<String, ScopedSocketError> {
        let mut serializer = url::form_urlencoded::Serializer::new(String::new());
        for (key, value) in &self.sidecar_query {
            serializer.append_pair(key, value);
        }
        serializer.append_pair("__orqella_ws", &self.ws_token);
        let query = serializer.finish();
        if query.len() > MAX_SOCKET_QUERY_BYTES {
            return Err(ScopedSocketError::InvalidRequest(
                "invalid module socket query",
            ));
        }
        let path_and_query = format!("/m/{}/ws/{}?{}", self.module_id, self.relative_path, query);
        if path_and_query.len() > MAX_SOCKET_PATH_BYTES {
            return Err(ScopedSocketError::InvalidRequest(
                "module socket path exceeds bound",
            ));
        }
        Ok(path_and_query)
    }
}

fn validate_protocols(protocols: &[String]) -> Result<(), ScopedSocketError> {
    if protocols.len() > MAX_SOCKET_PROTOCOLS {
        return Err(ScopedSocketError::InvalidRequest(
            "too many module socket protocols",
        ));
    }
    let mut total = 0usize;
    for protocol in protocols {
        if protocol.is_empty()
            || protocol.len() > 1024
            || protocol
                .bytes()
                .any(|byte| !byte.is_ascii_graphic() || byte == b',')
        {
            return Err(ScopedSocketError::InvalidRequest(
                "invalid module socket protocol",
            ));
        }
        total = total.saturating_add(protocol.len());
    }
    if total > MAX_SOCKET_PROTOCOL_BYTES {
        return Err(ScopedSocketError::InvalidRequest(
            "module socket protocols exceed bound",
        ));
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SocketMessage {
    Text(String),
    Binary(Vec<u8>),
    Close { code: Option<u16>, reason: String },
}

#[derive(Debug)]
pub(crate) enum ScopedSocketError {
    InvalidRequest(&'static str),
    RoleDenied,
    HandshakeFailed,
    HandshakeRejected(u16),
    RedirectBlocked,
    Cancelled(DispatchCancelled),
    Unavailable,
    Timeout,
    Closed,
    MessageTooLarge,
    Backpressure,
    Protocol,
    Transport,
}

impl fmt::Display for ScopedSocketError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRequest(reason) => write!(f, "scoped socket request is invalid: {reason}"),
            Self::RoleDenied => f.write_str("module sockets require an active module permit"),
            Self::HandshakeFailed => f.write_str("scoped module socket handshake failed"),
            Self::HandshakeRejected(status) => {
                write!(f, "scoped module socket handshake rejected ({status})")
            }
            Self::RedirectBlocked => f.write_str("scoped module socket redirect was refused"),
            Self::Cancelled(reason) => write!(f, "scoped module socket cancelled: {reason}"),
            Self::Unavailable => f.write_str("scoped module socket slots are unavailable"),
            Self::Timeout => f.write_str("scoped module socket operation timed out"),
            Self::Closed => f.write_str("scoped module socket is closed"),
            Self::MessageTooLarge => f.write_str("scoped module socket message is too large"),
            Self::Backpressure => f.write_str("scoped module socket write backpressure"),
            Self::Protocol => f.write_str("scoped module socket protocol violation"),
            Self::Transport => f.write_str("scoped module socket transport closed"),
        }
    }
}

impl std::error::Error for ScopedSocketError {}

impl From<DispatchCancelled> for ScopedSocketError {
    fn from(reason: DispatchCancelled) -> Self {
        Self::Cancelled(reason)
    }
}

fn map_handshake_error(error: WsError) -> ScopedSocketError {
    match error {
        WsError::Http(response) => {
            let status = response.status();
            if status.is_redirection() {
                ScopedSocketError::RedirectBlocked
            } else {
                ScopedSocketError::HandshakeRejected(status.as_u16())
            }
        }
        _ => ScopedSocketError::HandshakeFailed,
    }
}

fn map_runtime_error(error: WsError) -> ScopedSocketError {
    match error {
        WsError::ConnectionClosed | WsError::AlreadyClosed => ScopedSocketError::Closed,
        WsError::Capacity(_) => ScopedSocketError::MessageTooLarge,
        WsError::WriteBufferFull(_) => ScopedSocketError::Backpressure,
        WsError::Protocol(_) | WsError::AttackAttempt | WsError::Utf8(_) => {
            ScopedSocketError::Protocol
        }
        WsError::Io(_) | WsError::Url(_) | WsError::Http(_) | WsError::HttpFormat(_) => {
            ScopedSocketError::Transport
        }
        _ => ScopedSocketError::Transport,
    }
}

fn socket_config() -> WebSocketConfig {
    WebSocketConfig::default()
        .read_buffer_size(16 * 1024)
        .write_buffer_size(16 * 1024)
        .max_write_buffer_size(2 * MAX_SOCKET_MESSAGE_BYTES + 64 * 1024)
        .max_message_size(Some(MAX_SOCKET_MESSAGE_BYTES))
        .max_frame_size(Some(MAX_SOCKET_FRAME_BYTES))
        .accept_unmasked_frames(false)
}

pub(super) struct ScopedSocketFacade {
    target: VerifiedLocalHubTarget,
    slots: Arc<Semaphore>,
}

impl ScopedSocketFacade {
    pub(super) fn new(target: VerifiedLocalHubTarget) -> Self {
        Self {
            target,
            slots: Arc::new(Semaphore::new(MAX_CONCURRENT_SOCKETS)),
        }
    }

    pub(super) async fn open(
        &self,
        mut permit: DispatchPermit,
        request: ScopedSocketRequest,
        connection_fence: Arc<dyn ConnectionFence>,
    ) -> Result<ScopedSocket, ScopedSocketError> {
        if permit.class() != DispatchClass::ActiveModule {
            return Err(ScopedSocketError::RoleDenied);
        }
        let destination_module = permit
            .with_material(|material| match material.destination() {
                Destination::Module { id } => id.clone(),
            })
            .map_err(ScopedSocketError::Cancelled)?;
        if destination_module != request.module_id {
            return Err(ScopedSocketError::InvalidRequest(
                "module socket route does not match lease destination",
            ));
        }
        let path_and_query = request.path_and_query()?;
        let mut connection_rx = subscribe_connection(Some(&connection_fence));
        let acquired = loop {
            mark_connection_seen(&mut connection_rx);
            sync_connection(Some(&connection_fence));
            if let Err(reason) = permit.check_alive() {
                return Err(ScopedSocketError::Cancelled(reason));
            }
            let slots = self.slots.clone();
            tokio::select! {
                biased;
                reason = permit.wait_cancelled() => {
                    return Err(ScopedSocketError::Cancelled(reason));
                }
                _ = wait_connection_change(&mut connection_rx) => {
                    sync_connection(Some(&connection_fence));
                    continue;
                }
                slot = slots.acquire_owned() => {
                    break slot.map_err(|_| ScopedSocketError::Unavailable)?;
                }
            }
        };
        sync_connection(Some(&connection_fence));
        if let Err(reason) = permit.check_alive() {
            return Err(ScopedSocketError::Cancelled(reason));
        }
        let ws_url = format!("{}{}", self.target.websocket_origin(), path_and_query);
        let offered_protocols = request.protocols.clone();
        let ws_request = permit
            .with_material(|material| {
                material.with_native_headers(
                    |page_host, cookie_pair| -> Result<_, ScopedSocketError> {
                        let mut request = ws_url
                            .as_str()
                            .into_client_request()
                            .map_err(|_| ScopedSocketError::HandshakeFailed)?;
                        let headers = request.headers_mut();
                        for forbidden in [
                            header::AUTHORIZATION.as_str(),
                            header::PROXY_AUTHORIZATION.as_str(),
                            header::ORIGIN.as_str(),
                            "x-orqella-bootstrap",
                            "x-orqella-admin-token",
                        ] {
                            headers.remove(forbidden);
                        }
                        let page_host = HeaderValue::from_str(page_host)
                            .map_err(|_| ScopedSocketError::HandshakeFailed)?;
                        let cookie = HeaderValue::from_str(cookie_pair)
                            .map_err(|_| ScopedSocketError::HandshakeFailed)?;
                        let revision = HeaderValue::from_str(material.session_revision())
                            .map_err(|_| ScopedSocketError::HandshakeFailed)?;
                        headers.insert("x-orqella", HeaderValue::from_static("1"));
                        headers.insert("x-orqella-page-host", page_host);
                        headers.insert(header::COOKIE, cookie);
                        headers.insert("x-orqella-session-revision", revision);
                        if !offered_protocols.is_empty() {
                            let protocols = HeaderValue::from_str(&offered_protocols.join(", "))
                                .map_err(|_| ScopedSocketError::HandshakeFailed)?;
                            headers.insert(header::SEC_WEBSOCKET_PROTOCOL, protocols);
                        }
                        Ok(request)
                    },
                )
            })
            .map_err(ScopedSocketError::Cancelled)??;
        sync_connection(Some(&connection_fence));
        permit
            .before_native_send()
            .map_err(ScopedSocketError::Cancelled)?;
        let connect = connect_async_with_config(ws_request, Some(socket_config()), false);
        tokio::pin!(connect);
        let handshake = async {
            loop {
                mark_connection_seen(&mut connection_rx);
                sync_connection(Some(&connection_fence));
                if let Err(reason) = permit.check_alive() {
                    return Err(ScopedSocketError::Cancelled(reason));
                }
                tokio::select! {
                    biased;
                    reason = permit.wait_cancelled() => {
                        return Err(ScopedSocketError::Cancelled(reason));
                    }
                    _ = wait_connection_change(&mut connection_rx) => {
                        sync_connection(Some(&connection_fence));
                        continue;
                    }
                    result = &mut connect => {
                        let (stream, response) = result
                            .map_err(map_handshake_error)?;
                        // Latest owner epoch is checked after the handshake wait;
                        // a fenced handshake is discarded immediately.
                        sync_connection(Some(&connection_fence));
                        if let Err(reason) = permit.check_alive() {
                            drop(stream);
                            return Err(ScopedSocketError::Cancelled(reason));
                        }
                        if response.status() != tokio_tungstenite::tungstenite::http::StatusCode::SWITCHING_PROTOCOLS {
                            drop(stream);
                            return Err(ScopedSocketError::HandshakeFailed);
                        }
                        let mut selected = response.headers().get_all("sec-websocket-protocol").iter();
                        let selected_protocol = match selected.next() {
                            Some(value) => {
                                if selected.next().is_some() {
                                    drop(stream);
                                    return Err(ScopedSocketError::HandshakeFailed);
                                }
                                let Ok(protocol) = value.to_str() else {
                                    drop(stream);
                                    return Err(ScopedSocketError::HandshakeFailed);
                                };
                                if !offered_protocols.iter().any(|offered| offered == protocol) {
                                    drop(stream);
                                    return Err(ScopedSocketError::HandshakeFailed);
                                }
                                Some(protocol.to_owned())
                            }
                            None => None,
                        };
                        return Ok((stream, selected_protocol));
                    }
                }
            }
        };
        let (stream, selected_protocol) = tokio::time::timeout(HANDSHAKE_TIMEOUT, handshake)
            .await
            .map_err(|_| ScopedSocketError::Timeout)??;
        let window_intent = permit.window_intent();
        Ok(ScopedSocket {
            stream: Some(stream),
            permit: Some(permit),
            window_intent,
            connection_fence,
            _slot: Some(acquired),
            selected_protocol,
            closed: false,
        })
    }
}

pub(crate) struct ScopedSocket {
    stream: Option<LocalWebSocket>,
    permit: Option<DispatchPermit>,
    window_intent: crate::approval_coordinator::WindowIntentId,
    connection_fence: Arc<dyn ConnectionFence>,
    _slot: Option<OwnedSemaphorePermit>,
    selected_protocol: Option<String>,
    closed: bool,
}

impl fmt::Debug for ScopedSocket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScopedSocket")
            .field("permit", &self.permit)
            .field("selected_protocol", &self.selected_protocol)
            .field("closed", &self.closed)
            .finish()
    }
}

impl ScopedSocket {
    pub(crate) fn selected_protocol(&self) -> Option<&str> {
        self.selected_protocol.as_deref()
    }

    pub(crate) fn window_intent(&self) -> crate::approval_coordinator::WindowIntentId {
        self.window_intent
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.closed || self.stream.is_none()
    }

    fn sync_connection_fence(&self) {
        sync_connection(Some(&self.connection_fence));
    }

    fn drop_upstream(&mut self) {
        self.stream.take();
        self.permit.take();
        self._slot.take();
        self.closed = true;
    }

    /// Immediately close the upstream transport without further I/O. Useful
    /// for bridge cancellation; dropping the handle has the same effect.
    pub(crate) fn abort(&mut self) {
        self.drop_upstream();
    }

    pub(crate) async fn send_text(&mut self, text: &str) -> Result<(), ScopedSocketError> {
        if text.len() > MAX_SOCKET_MESSAGE_BYTES {
            return Err(ScopedSocketError::MessageTooLarge);
        }
        self.send_ws_message(Message::Text(text.to_owned().into()), MESSAGE_SEND_TIMEOUT)
            .await
    }

    pub(crate) async fn send_binary(&mut self, bytes: &[u8]) -> Result<(), ScopedSocketError> {
        if bytes.len() > MAX_SOCKET_MESSAGE_BYTES {
            return Err(ScopedSocketError::MessageTooLarge);
        }
        self.send_ws_message(Message::Binary(bytes.to_vec().into()), MESSAGE_SEND_TIMEOUT)
            .await
    }

    pub(crate) async fn send_ping(&mut self, payload: &[u8]) -> Result<(), ScopedSocketError> {
        if payload.len() > 125 {
            return Err(ScopedSocketError::InvalidRequest(
                "control frame payload exceeds 125 bytes",
            ));
        }
        self.send_ws_message(Message::Ping(payload.to_vec().into()), MESSAGE_SEND_TIMEOUT)
            .await
    }

    pub(crate) async fn send_pong(&mut self, payload: &[u8]) -> Result<(), ScopedSocketError> {
        if payload.len() > 125 {
            return Err(ScopedSocketError::InvalidRequest(
                "control frame payload exceeds 125 bytes",
            ));
        }
        self.send_ws_message(Message::Pong(payload.to_vec().into()), MESSAGE_SEND_TIMEOUT)
            .await
    }

    async fn send_ws_message(
        &mut self,
        message: Message,
        timeout: Duration,
    ) -> Result<(), ScopedSocketError> {
        if self.closed {
            return Err(ScopedSocketError::Closed);
        }
        self.sync_connection_fence();
        if let Err(reason) = self
            .permit
            .as_mut()
            .expect("open socket permit")
            .check_alive()
        {
            self.drop_upstream();
            return Err(ScopedSocketError::Cancelled(reason));
        }
        let Self {
            stream,
            permit,
            connection_fence,
            closed,
            ..
        } = self;
        let Some(ws) = stream.as_mut() else {
            *closed = true;
            return Err(ScopedSocketError::Closed);
        };
        let Some(permit) = permit.as_mut() else {
            *closed = true;
            return Err(ScopedSocketError::Closed);
        };
        let mut connection_rx = subscribe_connection(Some(connection_fence));
        let deadline = TokioInstant::now() + timeout;
        let result = {
            let send = ws.send(message);
            tokio::pin!(send);
            loop {
                mark_connection_seen(&mut connection_rx);
                sync_connection(Some(connection_fence));
                if let Err(reason) = permit.check_alive() {
                    break Err(ScopedSocketError::Cancelled(reason));
                }
                tokio::select! {
                    biased;
                    reason = permit.wait_cancelled() => {
                        break Err(ScopedSocketError::Cancelled(reason));
                    }
                    _ = wait_connection_change(&mut connection_rx) => {
                        sync_connection(Some(connection_fence));
                        continue;
                    }
                    _ = tokio::time::sleep_until(deadline) => {
                        break Err(ScopedSocketError::Timeout);
                    }
                    sent = &mut send => {
                        break sent.map_err(map_runtime_error);
                    }
                }
            }
        };
        match result {
            Ok(()) => {
                // Revalidate after the awaited send before reporting success.
                self.sync_connection_fence();
                if let Err(reason) = self
                    .permit
                    .as_mut()
                    .expect("open socket permit")
                    .check_alive()
                {
                    self.drop_upstream();
                    return Err(ScopedSocketError::Cancelled(reason));
                }
                Ok(())
            }
            Err(error) => {
                self.drop_upstream();
                Err(error)
            }
        }
    }

    async fn flush_control(&mut self) -> Result<(), ScopedSocketError> {
        if self.closed {
            return Err(ScopedSocketError::Closed);
        }
        self.sync_connection_fence();
        if let Err(reason) = self
            .permit
            .as_mut()
            .expect("open socket permit")
            .check_alive()
        {
            self.drop_upstream();
            return Err(ScopedSocketError::Cancelled(reason));
        }
        let Self {
            stream,
            permit,
            connection_fence,
            closed,
            ..
        } = self;
        let Some(ws) = stream.as_mut() else {
            *closed = true;
            return Err(ScopedSocketError::Closed);
        };
        let Some(permit) = permit.as_mut() else {
            *closed = true;
            return Err(ScopedSocketError::Closed);
        };
        let mut connection_rx = subscribe_connection(Some(connection_fence));
        let deadline = TokioInstant::now() + CONTROL_FLUSH_TIMEOUT;
        let result = {
            let flush = ws.flush();
            tokio::pin!(flush);
            loop {
                mark_connection_seen(&mut connection_rx);
                sync_connection(Some(connection_fence));
                if let Err(reason) = permit.check_alive() {
                    break Err(ScopedSocketError::Cancelled(reason));
                }
                tokio::select! {
                    biased;
                    reason = permit.wait_cancelled() => {
                        break Err(ScopedSocketError::Cancelled(reason));
                    }
                    _ = wait_connection_change(&mut connection_rx) => {
                        sync_connection(Some(connection_fence));
                        continue;
                    }
                    _ = tokio::time::sleep_until(deadline) => {
                        break Err(ScopedSocketError::Timeout);
                    }
                    flushed = &mut flush => {
                        break flushed.map_err(map_runtime_error);
                    }
                }
            }
        };
        match result {
            Ok(()) => {
                self.sync_connection_fence();
                if let Err(reason) = self
                    .permit
                    .as_mut()
                    .expect("open socket permit")
                    .check_alive()
                {
                    self.drop_upstream();
                    return Err(ScopedSocketError::Cancelled(reason));
                }
                Ok(())
            }
            Err(error) => {
                self.drop_upstream();
                Err(error)
            }
        }
    }

    async fn read_raw(&mut self) -> Result<Option<Message>, ScopedSocketError> {
        if self.closed {
            return Ok(None);
        }
        self.sync_connection_fence();
        if let Err(reason) = self
            .permit
            .as_mut()
            .expect("open socket permit")
            .check_alive()
        {
            self.drop_upstream();
            return Err(ScopedSocketError::Cancelled(reason));
        }
        let Self {
            stream,
            permit,
            connection_fence,
            closed,
            ..
        } = self;
        let Some(ws) = stream.as_mut() else {
            *closed = true;
            return Ok(None);
        };
        let Some(permit) = permit.as_mut() else {
            *closed = true;
            return Ok(None);
        };
        let mut connection_rx = subscribe_connection(Some(connection_fence));
        let result = {
            let next = ws.next();
            tokio::pin!(next);
            loop {
                mark_connection_seen(&mut connection_rx);
                sync_connection(Some(connection_fence));
                if let Err(reason) = permit.check_alive() {
                    break Err(ScopedSocketError::Cancelled(reason));
                }
                tokio::select! {
                    biased;
                    reason = permit.wait_cancelled() => {
                        break Err(ScopedSocketError::Cancelled(reason));
                    }
                    _ = wait_connection_change(&mut connection_rx) => {
                        sync_connection(Some(connection_fence));
                        continue;
                    }
                    message = &mut next => {
                        break match message {
                            Some(Ok(message)) => Ok(Some(message)),
                            Some(Err(error)) => Err(map_runtime_error(error)),
                            None => Ok(None),
                        };
                    }
                }
            }
        };
        let message = match result {
            Ok(message) => message,
            Err(error) => {
                if matches!(
                    error,
                    ScopedSocketError::MessageTooLarge | ScopedSocketError::Protocol
                ) && self
                    .permit
                    .as_mut()
                    .is_some_and(|permit| permit.check_alive().is_ok())
                {
                    let (code, reason) = if matches!(error, ScopedSocketError::MessageTooLarge) {
                        (CloseCode::Size, "message too large")
                    } else {
                        (CloseCode::Protocol, "protocol error")
                    };
                    self.send_close_best_effort(code, reason).await;
                }
                self.drop_upstream();
                return Err(error);
            }
        };
        // Revalidate after the awaited message before delivering it.
        self.sync_connection_fence();
        if let Err(reason) = self
            .permit
            .as_mut()
            .expect("open socket permit")
            .check_alive()
        {
            self.drop_upstream();
            return Err(ScopedSocketError::Cancelled(reason));
        }
        if message.is_none() {
            self.drop_upstream();
        }
        Ok(message)
    }

    async fn send_close_best_effort(&mut self, code: CloseCode, reason: &str) {
        if self.closed {
            return;
        }
        self.sync_connection_fence();
        let Self {
            stream,
            permit,
            connection_fence,
            closed,
            ..
        } = self;
        let Some(ws) = stream.as_mut() else {
            *closed = true;
            return;
        };
        let Some(permit) = permit.as_mut() else {
            *closed = true;
            return;
        };
        if permit.check_alive().is_err() {
            return;
        }
        let frame = CloseFrame {
            code,
            reason: reason.to_owned().into(),
        };
        let mut connection_rx = subscribe_connection(Some(connection_fence));
        let deadline = TokioInstant::now() + CONTROL_FLUSH_TIMEOUT;
        {
            let send = ws.send(Message::Close(Some(frame)));
            tokio::pin!(send);
            loop {
                mark_connection_seen(&mut connection_rx);
                sync_connection(Some(connection_fence));
                if permit.check_alive().is_err() {
                    return;
                }
                tokio::select! {
                    biased;
                    _ = permit.wait_cancelled() => return,
                    _ = wait_connection_change(&mut connection_rx) => {
                        sync_connection(Some(connection_fence));
                        continue;
                    }
                    _ = tokio::time::sleep_until(deadline) => return,
                    _ = &mut send => return,
                }
            }
        }
    }

    pub(crate) async fn next_message(
        &mut self,
    ) -> Result<Option<SocketMessage>, ScopedSocketError> {
        loop {
            let Some(message) = self.read_raw().await? else {
                return Ok(None);
            };
            match message {
                Message::Text(text) => {
                    if text.len() > MAX_SOCKET_MESSAGE_BYTES {
                        self.drop_upstream();
                        return Err(ScopedSocketError::MessageTooLarge);
                    }
                    return Ok(Some(SocketMessage::Text(text.to_string())));
                }
                Message::Binary(bytes) => {
                    if bytes.len() > MAX_SOCKET_MESSAGE_BYTES {
                        self.drop_upstream();
                        return Err(ScopedSocketError::MessageTooLarge);
                    }
                    return Ok(Some(SocketMessage::Binary(bytes.to_vec())));
                }
                Message::Ping(_) => {
                    // Tungstenite queues the protocol Pong; flush it promptly.
                    self.flush_control().await?;
                }
                Message::Pong(_) => {}
                Message::Close(frame) => {
                    let (code, reason) = match frame {
                        Some(frame) => (Some(u16::from(frame.code)), frame.reason.to_string()),
                        None => (None, String::new()),
                    };
                    let flush = self.flush_control().await;
                    self.drop_upstream();
                    if let Err(ScopedSocketError::Cancelled(reason)) = flush {
                        return Err(ScopedSocketError::Cancelled(reason));
                    }
                    return Ok(Some(SocketMessage::Close { code, reason }));
                }
                Message::Frame(_) => {}
            }
        }
    }

    /// Normal protocol close: send Close, wait boundedly for the peer close
    /// acknowledgement, then drop the upstream transport. Cancellation while
    /// waiting returns promptly and never leaves a detached task.
    pub(crate) async fn close(&mut self, code: u16, reason: &str) -> Result<(), ScopedSocketError> {
        let close_code = CloseCode::from(code);
        if !close_code.is_allowed() || reason.len() > 123 {
            return Err(ScopedSocketError::InvalidRequest(
                "invalid close frame code or reason",
            ));
        }
        if self.closed {
            return Ok(());
        }
        self.sync_connection_fence();
        if let Err(reason) = self
            .permit
            .as_mut()
            .expect("open socket permit")
            .check_alive()
        {
            self.drop_upstream();
            return Err(ScopedSocketError::Cancelled(reason));
        }
        let frame = CloseFrame {
            code: close_code,
            reason: reason.to_owned().into(),
        };
        let send = self
            .send_ws_message(Message::Close(Some(frame)), CLOSE_TIMEOUT)
            .await;
        if let Err(error) = send {
            self.drop_upstream();
            return Err(error);
        }
        // Wait boundedly for the peer's Close acknowledgement. The socket is
        // dropped regardless of timeout; no task outlives this call.
        let Self {
            stream,
            permit,
            connection_fence,
            closed,
            ..
        } = self;
        let Some(permit) = permit.as_mut() else {
            *closed = true;
            return Ok(());
        };
        let wait = async {
            let Some(ws) = stream.as_mut() else {
                return Ok(());
            };
            let mut connection_rx = subscribe_connection(Some(connection_fence));
            let deadline = TokioInstant::now() + CLOSE_TIMEOUT;
            loop {
                mark_connection_seen(&mut connection_rx);
                sync_connection(Some(connection_fence));
                if let Err(reason) = permit.check_alive() {
                    return Err(ScopedSocketError::Cancelled(reason));
                }
                tokio::select! {
                    biased;
                    reason = permit.wait_cancelled() => {
                        return Err(ScopedSocketError::Cancelled(reason));
                    }
                    _ = wait_connection_change(&mut connection_rx) => {
                        sync_connection(Some(connection_fence));
                        continue;
                    }
                    _ = tokio::time::sleep_until(deadline) => {
                        return Ok(());
                    }
                    message = ws.next() => {
                        match message {
                            Some(Ok(Message::Close(_))) | None => return Ok(()),
                            Some(Ok(_)) => continue,
                            Some(Err(WsError::ConnectionClosed | WsError::AlreadyClosed)) => return Ok(()),
                            Some(Err(_)) => return Ok(()),
                        }
                    }
                }
            }
        };
        let result = wait.await;
        *closed = true;
        self.drop_upstream();
        result
    }
}

impl Drop for ScopedSocket {
    fn drop(&mut self) {
        self.stream.take();
        self.permit.take();
        self._slot.take();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::approval_coordinator::tests::HostLeaseAuthorityFixture;
    use crate::approval_coordinator::{ConnectionKind, LocalConnectionSnapshot, WindowIntentId};
    use crate::scoped_host::dispatch::{CandidateProofEndpoint, DispatchRequest};
    use crate::scoped_host::lease::{HostCasConfirmation, HostCasOutcome, LeaseUse};
    use crate::scoped_host::owner::ScopedHostOwner;
    use crate::scoped_host::transport::ScopedHttpTransport;
    use crate::scoped_host::{ScopedHostError, ScopedHostRegistry, WindowBinding, WindowState};
    use axum::Router;
    use axum::extract::ws::{
        CloseFrame as AxumCloseFrame, Message as AxumMessage, WebSocket, WebSocketUpgrade,
    };
    use axum::extract::{OriginalUri, State};
    use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
    use axum::response::{IntoResponse, Response};
    use axum::routing::any;
    use std::sync::Mutex as StdMutex;
    use std::time::Duration;
    use tokio::net::TcpListener;
    use tokio::sync::oneshot;
    use tokio::task::JoinHandle;
    use uuid::Uuid;

    #[derive(Clone, Debug)]
    struct SocketCall {
        path: String,
        query: Option<String>,
        page_host: Option<String>,
        cookie: Option<String>,
        revision: Option<String>,
        marker: Option<String>,
        bootstrap: Option<String>,
        authorization: Option<String>,
        origin: Option<String>,
        protocols: Option<String>,
    }

    struct HandshakeGate {
        entered: oneshot::Sender<()>,
        release: oneshot::Receiver<()>,
    }

    #[derive(Default)]
    struct SocketTestState {
        calls: StdMutex<Vec<SocketCall>>,
        events: StdMutex<Vec<String>>,
        gate: StdMutex<Option<HandshakeGate>>,
    }

    struct SocketTestServer {
        base: String,
        state: Arc<SocketTestState>,
        handle: Option<JoinHandle<()>>,
    }

    impl SocketTestServer {
        async fn start() -> Self {
            let state = Arc::new(SocketTestState::default());
            let app = Router::new()
                .route("/m/{id}/ws/{*path}", any(socket_test_handler))
                .with_state(state.clone());
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let handle = tokio::spawn(async move {
                let _ = axum::serve(listener, app).await;
            });
            Self {
                base: format!("http://{address}"),
                state,
                handle: Some(handle),
            }
        }

        fn calls(&self) -> Vec<SocketCall> {
            self.state.calls.lock().unwrap().clone()
        }

        fn events(&self) -> Vec<String> {
            self.state.events.lock().unwrap().clone()
        }

        fn hold_handshake(&self) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
            let (entered_tx, entered_rx) = oneshot::channel();
            let (release_tx, release_rx) = oneshot::channel();
            *self.state.gate.lock().unwrap() = Some(HandshakeGate {
                entered: entered_tx,
                release: release_rx,
            });
            (entered_rx, release_tx)
        }

        async fn wait_event(&self, needle: &str) {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
            while tokio::time::Instant::now() < deadline {
                if self.events().iter().any(|event| event.contains(needle)) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            panic!(
                "timed out waiting for socket event {needle:?}; got {:?}",
                self.events()
            );
        }

        async fn stop(mut self) {
            if let Some(handle) = self.handle.take() {
                handle.abort();
                let _ = handle.await;
            }
        }
    }

    fn test_header(headers: &HeaderMap, name: &str) -> Option<String> {
        headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned)
    }

    async fn socket_test_handler(
        State(state): State<Arc<SocketTestState>>,
        OriginalUri(uri): OriginalUri,
        headers: HeaderMap,
        ws: WebSocketUpgrade,
    ) -> Response {
        let path = uri.path().to_owned();
        state.calls.lock().unwrap().push(SocketCall {
            path: path.clone(),
            query: uri.query().map(str::to_owned),
            page_host: test_header(&headers, "x-orqella-page-host"),
            cookie: test_header(&headers, "cookie"),
            revision: test_header(&headers, "x-orqella-session-revision"),
            marker: test_header(&headers, "x-orqella"),
            bootstrap: test_header(&headers, "x-orqella-bootstrap"),
            authorization: test_header(&headers, "authorization"),
            origin: test_header(&headers, "origin"),
            protocols: test_header(&headers, "sec-websocket-protocol"),
        });
        if path.ends_with("/reject") {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        if path.ends_with("/redirect") {
            let mut response = StatusCode::TEMPORARY_REDIRECT.into_response();
            response.headers_mut().insert(
                header::LOCATION,
                HeaderValue::from_static("http://127.0.0.1:9/other"),
            );
            return response;
        }
        let gate = state.gate.lock().unwrap().take();
        if let Some(gate) = gate {
            let _ = gate.entered.send(());
            let _ = gate.release.await;
        }
        let ports = headers
            .get("sec-websocket-protocol")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default();
        let ws = if ports
            .split(',')
            .any(|protocol| protocol.trim() == "fixture.v1")
        {
            ws.protocols(["fixture.v1"])
        } else {
            ws
        };
        let state_for_connection = state.clone();
        let path_for_connection = path.clone();
        ws.on_upgrade(move |socket| async move {
            handle_socket_connection(state_for_connection, path_for_connection, socket).await;
        })
    }

    async fn handle_socket_connection(
        state: Arc<SocketTestState>,
        path: String,
        mut socket: WebSocket,
    ) {
        state
            .events
            .lock()
            .unwrap()
            .push(format!("upgraded:{path}"));
        if path.ends_with("/oversized") {
            let payload = vec![0u8; MAX_SOCKET_FRAME_BYTES + 1];
            let _ = socket.send(AxumMessage::Binary(payload.into())).await;
            match socket.recv().await {
                Some(Ok(AxumMessage::Close(frame))) => state.events.lock().unwrap().push(format!(
                    "server-close:{}",
                    frame.map(|frame| frame.code).unwrap_or(0)
                )),
                _ => state
                    .events
                    .lock()
                    .unwrap()
                    .push("server-closed".to_owned()),
            }
            return;
        }
        if path.ends_with("/server-ping") {
            if socket
                .send(AxumMessage::Ping(b"sv".to_vec().into()))
                .await
                .is_err()
            {
                return;
            }
            loop {
                match socket.recv().await {
                    Some(Ok(AxumMessage::Pong(payload))) => {
                        state.events.lock().unwrap().push(format!(
                            "pong:{}",
                            String::from_utf8_lossy(payload.as_ref())
                        ));
                        let _ = socket
                            .send(AxumMessage::Text("after-server-ping".into()))
                            .await;
                    }
                    Some(Ok(AxumMessage::Close(frame))) => {
                        let _ = socket.send(AxumMessage::Close(frame)).await;
                        break;
                    }
                    Some(Ok(_)) => {}
                    _ => break,
                }
            }
            return;
        }
        loop {
            match socket.recv().await {
                Some(Ok(AxumMessage::Text(text))) => {
                    if text.as_str() == "close-from-server" {
                        let _ = socket
                            .send(AxumMessage::Close(Some(AxumCloseFrame {
                                code: 1000,
                                reason: "server".into(),
                            })))
                            .await;
                    } else if text.as_str() == "ask-client-ping" {
                        let _ = socket
                            .send(AxumMessage::Text("client-ping-requested".into()))
                            .await;
                    } else {
                        let _ = socket.send(AxumMessage::Text(text)).await;
                    }
                }
                Some(Ok(AxumMessage::Binary(bytes))) => {
                    let _ = socket.send(AxumMessage::Binary(bytes)).await;
                }
                Some(Ok(AxumMessage::Ping(_))) => {
                    // Axum/tungstenite queues the automatic Pong on read; the
                    // next send/read flushes it. Echo handler stays alive.
                    state.events.lock().unwrap().push("client-ping".to_owned());
                }
                Some(Ok(AxumMessage::Pong(payload))) => {
                    state.events.lock().unwrap().push(format!(
                        "pong:{}",
                        String::from_utf8_lossy(payload.as_ref())
                    ));
                }
                Some(Ok(AxumMessage::Close(frame))) => {
                    state.events.lock().unwrap().push(format!(
                        "client-close:{}",
                        frame.as_ref().map(|frame| frame.code).unwrap_or(0)
                    ));
                    let _ = socket.send(AxumMessage::Close(frame)).await;
                    break;
                }
                _ => break,
            }
        }
        state
            .events
            .lock()
            .unwrap()
            .push("upstream-closed".to_owned());
    }

    type FixtureCoordinator = ApprovalCoordinatorForSocket;
    type ApprovalCoordinatorForSocket = crate::approval_coordinator::ApprovalCoordinator<
        crate::approval_coordinator::tests::FakePersistence,
        crate::approval_coordinator::tests::FakeVault,
        crate::approval_coordinator::LocalDaemonTransport<
            crate::approval_coordinator::tests::StaticProbe,
        >,
    >;
    type FixtureOwner = ScopedHostOwner<
        crate::approval_coordinator::tests::FakePersistence,
        crate::approval_coordinator::tests::FakeVault,
        crate::approval_coordinator::tests::StaticProbe,
    >;

    struct ExpectedMaterial {
        page_host: String,
        cookie: String,
        revision: String,
    }

    fn confirmation(attempt: &crate::scoped_host::CandidateAttempt) -> HostCasConfirmation {
        HostCasConfirmation {
            window_intent: attempt.window_intent,
            attempt_generation: attempt.attempt_generation,
            session_revision: attempt.session_revision.clone(),
            purge_scope: attempt.purge_scope.clone(),
            outcome: HostCasOutcome::Authorized,
        }
    }

    fn owner_for_socket(
        fixture: &Arc<HostLeaseAuthorityFixture>,
        server: &SocketTestServer,
    ) -> FixtureOwner {
        let coordinator: Arc<FixtureCoordinator> = fixture.coordinator();
        let target = VerifiedLocalHubTarget::from_coordinator_base(&server.base).unwrap();
        let transport = ScopedHttpTransport::new(target).unwrap();
        FixtureOwner::new_with_transport(
            coordinator,
            Arc::new(ScopedHostRegistry::new()),
            transport,
        )
    }

    async fn activate_window(
        fixture: &Arc<HostLeaseAuthorityFixture>,
        owner: &FixtureOwner,
        action: Uuid,
        intent: WindowIntentId,
    ) -> ExpectedMaterial {
        let lease = fixture.lease_for(action, intent).await;
        let expected = ExpectedMaterial {
            page_host: lease.page_host().to_owned(),
            cookie: lease.native_page_cookie().to_owned(),
            revision: lease.session_revision().to_owned(),
        };
        let binding = WindowBinding::from_lease(&lease);
        owner.open_window(intent, binding).unwrap();
        let attempt = owner.prepare_candidate(intent, lease).await.unwrap();
        owner.mark_host_ready(intent).unwrap();
        owner
            .activate_initial(intent, confirmation(&attempt))
            .await
            .unwrap();
        expected
    }

    async fn module_permit(owner: &FixtureOwner, intent: WindowIntentId) -> DispatchPermit {
        let auth = owner
            .authorize_request(intent, LeaseUse::Module)
            .await
            .unwrap();
        owner
            .begin_dispatch(&auth, DispatchRequest::active_module(None))
            .await
            .unwrap()
    }

    fn socket_request(path: &str, protocols: &[&str]) -> ScopedSocketRequest {
        ScopedSocketRequest::new(
            path,
            protocols.iter().map(|value| (*value).to_owned()).collect(),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn handshake_frames_ping_pong_close_and_sealed_material_headers() {
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let server = SocketTestServer::start().await;
        let owner = owner_for_socket(&fixture, &server);
        let expected = activate_window(&fixture, &owner, action, intent).await;
        let permit = module_permit(&owner, intent).await;
        let mut socket = owner
            .open_socket(
                permit,
                socket_request(
                    "/m/notes/ws/echo?__orqella_ws=test-token&side=1",
                    &["other", "fixture.v1"],
                ),
            )
            .await
            .unwrap();
        assert_eq!(socket.selected_protocol(), Some("fixture.v1"));
        let calls = server.calls();
        assert_eq!(calls.len(), 1);
        let call = &calls[0];
        assert_eq!(call.path, "/m/notes/ws/echo");
        let query = call.query.as_deref().unwrap_or_default();
        assert!(query.contains("side=1"));
        assert!(query.contains("__orqella_ws=test-token"));
        assert_eq!(call.page_host.as_deref(), Some(expected.page_host.as_str()));
        assert_eq!(call.cookie.as_deref(), Some(expected.cookie.as_str()));
        assert_eq!(call.revision.as_deref(), Some(expected.revision.as_str()));
        assert_eq!(call.marker.as_deref(), Some("1"));
        assert_eq!(call.protocols.as_deref(), Some("other, fixture.v1"));
        assert!(call.bootstrap.is_none());
        assert!(call.authorization.is_none());
        assert!(call.origin.is_none());
        assert!(
            !call
                .cookie
                .as_deref()
                .unwrap_or_default()
                .contains("orqella_session")
        );

        socket.send_text("hello").await.unwrap();
        assert_eq!(
            socket.next_message().await.unwrap(),
            Some(SocketMessage::Text("hello".into()))
        );
        socket.send_binary(&[1, 2, 3]).await.unwrap();
        assert_eq!(
            socket.next_message().await.unwrap(),
            Some(SocketMessage::Binary(vec![1, 2, 3]))
        );
        socket.send_ping(b"pp").await.unwrap();
        server.wait_event("client-ping").await;
        socket.send_text("after-ping").await.unwrap();
        assert_eq!(
            socket.next_message().await.unwrap(),
            Some(SocketMessage::Text("after-ping".into()))
        );
        socket.close(1000, "bye").await.unwrap();
        assert!(socket.is_closed());
        assert!(matches!(
            socket.send_text("late").await,
            Err(ScopedSocketError::Closed)
        ));
        server.wait_event("client-close:1000").await;
        drop(socket);
        assert_eq!(owner.dispatch_permit_count(intent), 0);
        server.stop().await;
        fixture.stop().await;

        // Server Ping -> automatic protocol Pong flush -> next data message.
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let server = SocketTestServer::start().await;
        let owner = owner_for_socket(&fixture, &server);
        let _ = activate_window(&fixture, &owner, action, intent).await;
        let permit = module_permit(&owner, intent).await;
        let mut socket = owner
            .open_socket(
                permit,
                socket_request("/m/notes/ws/server-ping?__orqella_ws=test-token", &[]),
            )
            .await
            .unwrap();
        assert_eq!(
            socket.next_message().await.unwrap(),
            Some(SocketMessage::Text("after-server-ping".into()))
        );
        server.wait_event("pong:sv").await;
        drop(socket);
        assert_eq!(owner.dispatch_permit_count(intent), 0);
        server.stop().await;
        fixture.stop().await;
    }

    #[test]
    fn socket_request_validation_rejects_nonmodule_routes_and_reserved_queries() {
        for bad in [
            "/n/peer/m/notes/ws/echo?__orqella_ws=token",
            "/api/v1/foo?__orqella_ws=token",
            "/m/notes/ws/../escape?__orqella_ws=token",
            "/m/notes/ws/echo?__orqella_ws=token&__orqella_ws=again",
            "/m/notes/ws/echo?token",
            "/m/notes/ws/echo?__orqella_ws=token&__orqella_other=1",
            "/m/notes/ws/echo?__orqella_ws=",
            "/m/notes/ws/echo?__orqella_ws=bad token",
            "/m/-bad/ws/echo?__orqella_ws=token",
        ] {
            assert!(
                ScopedSocketRequest::new(bad, vec![]).is_err(),
                "should reject {bad}"
            );
        }
        assert!(
            ScopedSocketRequest::new(
                "/m/notes/ws/echo?__orqella_ws=token",
                vec!["bad,proto".into()]
            )
            .is_err()
        );
        assert!(
            ScopedSocketRequest::new(
                "/m/notes/ws/echo?__orqella_ws=token",
                (0..33).map(|index| format!("p{index}")).collect()
            )
            .is_err()
        );
        let request = ScopedSocketRequest::new(
            "/m/notes/ws/echo?__orqella_ws=secret-token&hidden=value",
            vec!["fixture.v1".into()],
        )
        .unwrap();
        let debug = format!("{request:?}");
        assert!(!debug.contains("secret-token"));
        assert!(!debug.contains("hidden"));
        assert!(!debug.contains("value"));
    }

    #[tokio::test]
    async fn preconnect_fence_reject_redirect_and_mismatch_make_no_retry() {
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let server = SocketTestServer::start().await;
        let owner = owner_for_socket(&fixture, &server);
        let _ = activate_window(&fixture, &owner, action, intent).await;

        // Fence before connect: zero network request, permit cleaned up.
        let permit = module_permit(&owner, intent).await;
        owner.suspend_window(intent).unwrap();
        let result = owner
            .open_socket(
                permit,
                socket_request("/m/notes/ws/echo?__orqella_ws=token", &[]),
            )
            .await;
        assert!(matches!(
            result,
            Err(ScopedSocketError::Cancelled(DispatchCancelled::Fenced))
        ));
        assert!(server.calls().is_empty());
        assert_eq!(owner.dispatch_permit_count(intent), 0);

        // Route module must match the lease destination; no network on mismatch.
        let (fixture, _action, intent, server, owner) = {
            let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
            let action = fixture.remember("notes").await;
            let intent = WindowIntentId::new();
            let server = SocketTestServer::start().await;
            let owner = owner_for_socket(&fixture, &server);
            let _ = activate_window(&fixture, &owner, action, intent).await;
            (fixture, action, intent, server, owner)
        };
        let permit = module_permit(&owner, intent).await;
        let result = owner
            .open_socket(
                permit,
                socket_request("/m/other/ws/echo?__orqella_ws=token", &[]),
            )
            .await;
        assert!(matches!(result, Err(ScopedSocketError::InvalidRequest(_))));
        assert!(server.calls().is_empty());

        let permit = module_permit(&owner, intent).await;
        let result = owner
            .open_socket(
                permit,
                socket_request("/m/notes/ws/reject?__orqella_ws=token", &[]),
            )
            .await;
        assert!(matches!(
            result,
            Err(ScopedSocketError::HandshakeRejected(503))
        ));
        tokio::task::yield_now().await;
        assert_eq!(server.calls().len(), 1);
        assert_eq!(owner.dispatch_permit_count(intent), 0);

        let permit = module_permit(&owner, intent).await;
        let result = owner
            .open_socket(
                permit,
                socket_request("/m/notes/ws/redirect?__orqella_ws=token", &[]),
            )
            .await;
        assert!(matches!(result, Err(ScopedSocketError::RedirectBlocked)));
        tokio::task::yield_now().await;
        assert_eq!(server.calls().len(), 2);
        assert_eq!(owner.dispatch_permit_count(intent), 0);
        server.stop().await;
        fixture.stop().await;
    }

    #[tokio::test]
    async fn mid_handshake_suspend_and_late_profile_handshake_discard_cleanly() {
        // Suspend while the handshake response is held.
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let server = SocketTestServer::start().await;
        let owner = owner_for_socket(&fixture, &server);
        let _ = activate_window(&fixture, &owner, action, intent).await;
        let permit = module_permit(&owner, intent).await;
        let (entered_rx, release_tx) = server.hold_handshake();
        let open = owner.open_socket(
            permit,
            socket_request("/m/notes/ws/echo?__orqella_ws=token", &[]),
        );
        let suspend = async {
            entered_rx.await.unwrap();
            owner.suspend_window(intent).unwrap();
            release_tx.send(()).unwrap();
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(2), async {
            tokio::join!(open, suspend)
        })
        .await
        .expect("held handshake must cancel promptly");
        assert!(matches!(
            result,
            Err(ScopedSocketError::Cancelled(DispatchCancelled::Fenced))
        ));
        assert_eq!(server.calls().len(), 1);
        assert_eq!(owner.dispatch_permit_count(intent), 0);
        server.stop().await;
        fixture.stop().await;

        // Late handshake completion after a provider profile/epoch transition
        // (without an explicit owner event) is discarded before returning.
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let server = SocketTestServer::start().await;
        let owner = owner_for_socket(&fixture, &server);
        let _ = activate_window(&fixture, &owner, action, intent).await;
        let permit = module_permit(&owner, intent).await;
        let (entered_rx, release_tx) = server.hold_handshake();
        let open = owner.open_socket(
            permit,
            socket_request("/m/notes/ws/echo?__orqella_ws=token", &[]),
        );
        let release = async {
            entered_rx.await.unwrap();
            fixture.set_profile_generation(2);
            release_tx.send(()).unwrap();
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(2), async {
            tokio::join!(open, release)
        })
        .await
        .expect("late profile handshake must be discarded");
        assert!(matches!(
            result,
            Err(ScopedSocketError::Cancelled(DispatchCancelled::Fenced))
        ));
        assert_eq!(server.calls().len(), 1);
        assert_eq!(owner.dispatch_permit_count(intent), 0);
        assert_eq!(
            owner.window_snapshot(intent).unwrap().state,
            WindowState::Changed
        );
        server.stop().await;
        fixture.stop().await;
    }

    #[tokio::test]
    async fn active_send_read_suspend_forget_and_independent_windows() {
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let intent_a = WindowIntentId::new();
        let intent_b = WindowIntentId::new();
        let server = SocketTestServer::start().await;
        let owner = owner_for_socket(&fixture, &server);
        let _ = activate_window(&fixture, &owner, action, intent_a).await;
        let _ = activate_window(&fixture, &owner, action, intent_b).await;
        let permit_a = module_permit(&owner, intent_a).await;
        let permit_b = module_permit(&owner, intent_b).await;
        let mut socket_a = owner
            .open_socket(
                permit_a,
                socket_request("/m/notes/ws/echo?__orqella_ws=token&window=a", &[]),
            )
            .await
            .unwrap();
        let mut socket_b = owner
            .open_socket(
                permit_b,
                socket_request("/m/notes/ws/echo?__orqella_ws=token&window=b", &[]),
            )
            .await
            .unwrap();
        socket_a.send_text("a").await.unwrap();
        assert_eq!(
            socket_a.next_message().await.unwrap(),
            Some(SocketMessage::Text("a".into()))
        );
        socket_b.send_text("b").await.unwrap();
        assert_eq!(
            socket_b.next_message().await.unwrap(),
            Some(SocketMessage::Text("b".into()))
        );

        // Suspend window A while its read is idle; B stays active and usable.
        let next_a = socket_a.next_message();
        let suspend = async {
            tokio::time::sleep(Duration::from_millis(30)).await;
            owner.suspend_window(intent_a).unwrap();
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(1), async {
            tokio::join!(next_a, suspend)
        })
        .await
        .expect("idle socket read must cancel promptly on suspend");
        assert!(matches!(
            result,
            Err(ScopedSocketError::Cancelled(DispatchCancelled::Fenced))
        ));
        assert!(socket_a.is_closed());
        assert_eq!(owner.dispatch_permit_count(intent_a), 0);

        socket_b.send_text("still-b").await.unwrap();
        assert_eq!(
            socket_b.next_message().await.unwrap(),
            Some(SocketMessage::Text("still-b".into()))
        );
        assert!(owner.window_snapshot(intent_b).unwrap().state == WindowState::Active);

        // Explicit Forget terminal-fences the other window and its socket.
        let outcome = owner.begin_forget_with_revoke(action).unwrap();
        assert!(outcome.progress.pending());
        let result = socket_b.send_text("after-forget").await;
        assert!(matches!(
            result,
            Err(ScopedSocketError::Cancelled(DispatchCancelled::Fenced))
        ));
        assert!(socket_b.is_closed());
        assert_eq!(owner.dispatch_permit_count(intent_b), 0);
        socket_a.abort();
        socket_b.abort();
        server.stop().await;
        fixture.stop().await;
    }

    #[tokio::test]
    async fn expiry_cancels_idle_socket_without_polling() {
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let server = SocketTestServer::start().await;
        let owner = owner_for_socket(&fixture, &server);
        let _ = activate_window(&fixture, &owner, action, intent).await;
        let permit = module_permit(&owner, intent).await;
        let mut socket = owner
            .open_socket(
                permit,
                socket_request("/m/notes/ws/echo?__orqella_ws=token", &[]),
            )
            .await
            .unwrap();
        socket.send_text("before-expiry").await.unwrap();
        assert_eq!(
            socket.next_message().await.unwrap(),
            Some(SocketMessage::Text("before-expiry".into()))
        );

        tokio::time::pause();
        let mut next = Box::pin(socket.next_message());
        tokio::select! {
            biased;
            result = &mut next => panic!("unexpected immediate read result: {result:?}"),
            _ = tokio::task::yield_now() => {}
        }
        tokio::time::advance(Duration::from_secs(301)).await;
        let result = (&mut next).await;
        tokio::time::resume();
        drop(next);
        assert!(matches!(
            result,
            Err(ScopedSocketError::Cancelled(DispatchCancelled::Expired))
        ));
        assert!(socket.is_closed());
        drop(socket);
        assert_eq!(owner.dispatch_permit_count(intent), 0);
        server.stop().await;
        fixture.stop().await;
    }

    #[tokio::test]
    async fn candidate_and_active_host_permits_cannot_open_module_sockets() {
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let candidate_intent = WindowIntentId::new();
        let server = SocketTestServer::start().await;
        let owner = owner_for_socket(&fixture, &server);
        let lease = fixture.lease_for(action, candidate_intent).await;
        let candidate_revision = lease.session_revision().to_owned();
        let binding = WindowBinding::from_lease(&lease);
        owner.open_window(candidate_intent, binding).unwrap();
        let _attempt = owner
            .prepare_candidate(candidate_intent, lease)
            .await
            .unwrap();
        let candidate_auth = owner
            .authorize_request(candidate_intent, LeaseUse::Host)
            .await
            .unwrap();
        let candidate_permit = owner
            .begin_dispatch(
                &candidate_auth,
                DispatchRequest::candidate_proof(
                    CandidateProofEndpoint::Info,
                    Some(candidate_revision.as_str()),
                ),
            )
            .await
            .unwrap();
        let result = owner
            .open_socket(
                candidate_permit,
                socket_request("/m/notes/ws/echo?__orqella_ws=token", &[]),
            )
            .await;
        assert!(matches!(result, Err(ScopedSocketError::RoleDenied)));
        assert!(server.calls().is_empty());
        assert_eq!(owner.dispatch_permit_count(candidate_intent), 0);

        // Active Host (non-module) permits are also rejected; only active
        // module permits can open module sockets.
        let host_intent = WindowIntentId::new();
        let _ = activate_window(&fixture, &owner, action, host_intent).await;
        let host_auth = owner
            .authorize_request(host_intent, LeaseUse::Host)
            .await
            .unwrap();
        let host_permit = owner
            .begin_dispatch(&host_auth, DispatchRequest::active_host(None))
            .await
            .unwrap();
        let result = owner
            .open_socket(
                host_permit,
                socket_request("/m/notes/ws/echo?__orqella_ws=token", &[]),
            )
            .await;
        assert!(matches!(result, Err(ScopedSocketError::RoleDenied)));
        assert!(server.calls().is_empty());
        assert_eq!(owner.dispatch_permit_count(host_intent), 0);

        // Wrong module route still rejected for a valid module permit.
        let module_permit = module_permit(&owner, host_intent).await;
        let result = owner
            .open_socket(
                module_permit,
                socket_request("/m/other/ws/echo?__orqella_ws=token", &[]),
            )
            .await;
        assert!(matches!(result, Err(ScopedSocketError::InvalidRequest(_))));
        assert!(server.calls().is_empty());
        server.stop().await;
        fixture.stop().await;
    }

    #[tokio::test]
    async fn oversized_frame_closes_protocol_without_leaking_socket() {
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let server = SocketTestServer::start().await;
        let owner = owner_for_socket(&fixture, &server);
        let _ = activate_window(&fixture, &owner, action, intent).await;
        let permit = module_permit(&owner, intent).await;
        let mut socket = owner
            .open_socket(
                permit,
                socket_request("/m/notes/ws/oversized?__orqella_ws=token", &[]),
            )
            .await
            .unwrap();
        let result = tokio::time::timeout(Duration::from_secs(2), socket.next_message())
            .await
            .expect("oversized frame must fail promptly");
        assert!(matches!(result, Err(ScopedSocketError::MessageTooLarge)));
        assert!(socket.is_closed());
        server.wait_event("server-").await;
        drop(socket);
        assert_eq!(owner.dispatch_permit_count(intent), 0);
        server.stop().await;
        fixture.stop().await;
    }

    #[tokio::test]
    async fn forgotten_or_closed_configuration_still_has_no_socket_bypass() {
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let server = SocketTestServer::start().await;
        let owner = owner_for_socket(&fixture, &server);
        let _ = activate_window(&fixture, &owner, action, intent).await;
        owner.close_window(intent).unwrap();
        let result = owner
            .authorize_request(intent, LeaseUse::Module)
            .await
            .map(|_| ());
        assert!(matches!(result, Err(ScopedHostError::RequestDenied)));
        assert!(server.calls().is_empty());
        server.stop().await;
        fixture.stop().await;
    }
    #[tokio::test]
    async fn profile_and_connection_events_cancel_active_idle_socket() {
        for use_connection_event in [false, true] {
            let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
            let action = fixture.remember("notes").await;
            let intent = WindowIntentId::new();
            let server = SocketTestServer::start().await;
            let owner = owner_for_socket(&fixture, &server);
            let _ = activate_window(&fixture, &owner, action, intent).await;
            let permit = module_permit(&owner, intent).await;
            let mut socket = owner
                .open_socket(
                    permit,
                    socket_request("/m/notes/ws/echo?__orqella_ws=token", &[]),
                )
                .await
                .unwrap();
            socket.send_text("active").await.unwrap();
            assert_eq!(
                socket.next_message().await.unwrap(),
                Some(SocketMessage::Text("active".into()))
            );
            let next = socket.next_message();
            let fence = async {
                tokio::time::sleep(Duration::from_millis(30)).await;
                if use_connection_event {
                    fixture.set_snapshot(LocalConnectionSnapshot {
                        profile_generation: 1,
                        connection_epoch: 2,
                        kind: ConnectionKind::Disconnected,
                        machine: Some("studio".into()),
                    });
                    let _ = owner.sync_connection_fence();
                } else {
                    fixture.set_profile_generation(2);
                    let _ = owner.profile_changed(2);
                }
            };
            let (result, ()) =
                tokio::time::timeout(Duration::from_secs(1), async { tokio::join!(next, fence) })
                    .await
                    .expect("owner profile/connection event must cancel idle socket promptly");
            assert!(matches!(
                result,
                Err(ScopedSocketError::Cancelled(DispatchCancelled::Fenced))
            ));
            assert!(socket.is_closed());
            assert_eq!(owner.dispatch_permit_count(intent), 0);
            drop(socket);
            server.stop().await;
            fixture.stop().await;
        }
    }
    #[tokio::test]
    async fn unfragmented_message_above_old_256k_cap_echoes_within_broker_budget() {
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let server = SocketTestServer::start().await;
        let owner = owner_for_socket(&fixture, &server);
        let _ = activate_window(&fixture, &owner, action, intent).await;
        let permit = module_permit(&owner, intent).await;
        let mut socket = owner
            .open_socket(
                permit,
                socket_request("/m/notes/ws/echo?__orqella_ws=token", &[]),
            )
            .await
            .unwrap();
        let payload = vec![0x5a; 1024 * 1024];
        socket.send_binary(&payload).await.unwrap();
        assert_eq!(
            socket.next_message().await.unwrap(),
            Some(SocketMessage::Binary(payload))
        );
        socket.close(1000, "done").await.unwrap();
        drop(socket);
        assert_eq!(owner.dispatch_permit_count(intent), 0);
        server.stop().await;
        fixture.stop().await;
    }

    #[tokio::test]
    async fn retained_closed_handles_release_concurrency_slots_for_next_socket() {
        let fixture = Arc::new(HostLeaseAuthorityFixture::new().await);
        let action = fixture.remember("notes").await;
        let intent = WindowIntentId::new();
        let server = SocketTestServer::start().await;
        let owner = owner_for_socket(&fixture, &server);
        let _ = activate_window(&fixture, &owner, action, intent).await;
        let auth = owner
            .authorize_request(intent, LeaseUse::Module)
            .await
            .unwrap();
        let mut closed_handles = Vec::new();
        for index in 0..64usize {
            let permit = owner
                .begin_dispatch(&auth, DispatchRequest::active_module(None))
                .await
                .unwrap();
            let mut socket = owner
                .open_socket(
                    permit,
                    socket_request("/m/notes/ws/echo?__orqella_ws=token", &[]),
                )
                .await
                .unwrap();
            if index % 2 == 0 {
                socket.close(1000, "done").await.unwrap();
            } else {
                socket.abort();
            }
            assert!(socket.is_closed());
            closed_handles.push(socket);
        }
        let permit = owner
            .begin_dispatch(&auth, DispatchRequest::active_module(None))
            .await
            .unwrap();
        let socket = tokio::time::timeout(
            Duration::from_secs(2),
            owner.open_socket(
                permit,
                socket_request("/m/notes/ws/echo?__orqella_ws=token", &[]),
            ),
        )
        .await
        .expect("closed handles must release socket slots")
        .unwrap();
        assert!(!socket.is_closed());
        drop(socket);
        assert_eq!(owner.dispatch_permit_count(intent), 0);
        drop(closed_handles);
        server.stop().await;
        fixture.stop().await;
    }
    #[tokio::test]
    #[ignore = "requires a disposable Core daemon with a granted backend sidecar fixture (ORQELLA_TEST_DAEMON_URL/BOOTSTRAP_TOKEN/MODULE/MACHINE)"]
    async fn disposable_real_daemon_scoped_backend_socket_fixture() {
        use crate::approval_coordinator::tests::ExternalRealDaemonFixture;
        use crate::scoped_host::transport::{HostEndpoint, ScopedHttpRequest};

        let fixture = Arc::new(ExternalRealDaemonFixture::from_env().await);
        let module = std::env::var("ORQELLA_TEST_MODULE").unwrap();
        let coordinator = fixture.coordinator();
        let owner = FixtureOwner::new_with_new_registry(coordinator).unwrap();

        async fn fetch_ws_token(
            owner: &FixtureOwner,
            intent: WindowIntentId,
            revision: &str,
            module: &str,
        ) -> String {
            let host_auth = owner
                .authorize_request(intent, LeaseUse::Host)
                .await
                .unwrap();
            let permit = owner
                .begin_dispatch(&host_auth, DispatchRequest::active_host(Some(revision)))
                .await
                .unwrap();
            let exchange = owner
                .send_http(
                    permit,
                    ScopedHttpRequest::Host {
                        endpoint: HostEndpoint::Modules,
                        body: None,
                    },
                )
                .await
                .unwrap();
            let (head, body) = owner.collect_bounded(exchange, 512 * 1024).await.unwrap();
            assert_eq!(head.status(), 200);
            let rows: serde_json::Value = serde_json::from_slice(&body).unwrap();
            let row = rows
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["id"] == module)
                .expect("real backend module row");
            let ws_token = row["ws_token"].as_str().expect("ws_token").to_owned();
            assert!(!ws_token.is_empty());
            ws_token
        }

        async fn activate_real_window(
            fixture: &ExternalRealDaemonFixture,
            owner: &FixtureOwner,
            action: Uuid,
            intent: WindowIntentId,
        ) -> String {
            let lease = fixture.lease_for(action, intent).await;
            let revision = lease.session_revision().to_owned();
            let binding = WindowBinding::from_lease(&lease);
            owner.open_window(intent, binding).unwrap();
            let attempt = owner.prepare_candidate(intent, lease).await.unwrap();
            owner.mark_host_ready(intent).unwrap();
            owner
                .activate_initial(
                    intent,
                    HostCasConfirmation {
                        window_intent: intent,
                        attempt_generation: attempt.attempt_generation,
                        session_revision: attempt.session_revision.clone(),
                        purge_scope: attempt.purge_scope.clone(),
                        outcome: HostCasOutcome::Authorized,
                    },
                )
                .await
                .unwrap();
            assert_eq!(
                owner.window_snapshot(intent).unwrap().state,
                WindowState::Active
            );
            revision
        }

        // Action A: real scoped inventory ws_token + sealed native handshake,
        // echo frames, then idle expiry cancellation without polling/replay.
        let expire_action = fixture.remember(&module).await;
        let expire_intent = WindowIntentId::new();
        let revision = activate_real_window(&fixture, &owner, expire_action, expire_intent).await;
        let ws_token = fetch_ws_token(&owner, expire_intent, &revision, &module).await;
        let module_auth = owner
            .authorize_request(expire_intent, LeaseUse::Module)
            .await
            .unwrap();
        let permit = owner
            .begin_dispatch(&module_auth, DispatchRequest::active_module(None))
            .await
            .unwrap();
        let request = ScopedSocketRequest::new(
            &format!("/m/{module}/ws/echo?__orqella_ws={ws_token}&probe=1"),
            vec!["fixture.v1".into()],
        )
        .unwrap();
        let mut expire_socket = owner.open_socket(permit, request).await.unwrap();
        assert_eq!(expire_socket.selected_protocol(), Some("fixture.v1"));
        expire_socket.send_text("real-core-echo").await.unwrap();
        assert_eq!(
            expire_socket.next_message().await.unwrap(),
            Some(SocketMessage::Text("real-core-echo".into()))
        );
        expire_socket.send_binary(&[7, 8, 9]).await.unwrap();
        assert_eq!(
            expire_socket.next_message().await.unwrap(),
            Some(SocketMessage::Binary(vec![7, 8, 9]))
        );

        // Action B: active echo then explicit Forget terminal cancellation and
        // no replay/retry on the closed socket.
        let forget_action = fixture.remember(&module).await;
        let forget_intent = WindowIntentId::new();
        let forget_revision =
            activate_real_window(&fixture, &owner, forget_action, forget_intent).await;
        let forget_token = fetch_ws_token(&owner, forget_intent, &forget_revision, &module).await;
        let module_auth = owner
            .authorize_request(forget_intent, LeaseUse::Module)
            .await
            .unwrap();
        let permit = owner
            .begin_dispatch(&module_auth, DispatchRequest::active_module(None))
            .await
            .unwrap();
        let request = ScopedSocketRequest::new(
            &format!("/m/{module}/ws/echo?__orqella_ws={forget_token}"),
            vec!["fixture.v1".into()],
        )
        .unwrap();
        let mut forget_socket = owner.open_socket(permit, request).await.unwrap();
        forget_socket.send_text("before-forget").await.unwrap();
        assert_eq!(
            forget_socket.next_message().await.unwrap(),
            Some(SocketMessage::Text("before-forget".into()))
        );
        let outcome = owner.begin_forget_with_revoke(forget_action).unwrap();
        assert!(outcome.progress.pending());
        assert!(matches!(
            forget_socket.send_text("late-after-forget").await,
            Err(ScopedSocketError::Cancelled(DispatchCancelled::Fenced))
                | Err(ScopedSocketError::Closed)
        ));
        assert!(forget_socket.is_closed());
        assert_eq!(forget_socket.next_message().await.unwrap(), None);
        drop(forget_socket);
        assert_eq!(owner.dispatch_permit_count(forget_intent), 0);
        assert_eq!(
            owner.window_snapshot(forget_intent).unwrap().state,
            WindowState::Concealed
        );

        // Expiry while idle on Action A: paused Tokio clock advances past the
        // sealed lease deadline; the socket cancels/drops upstream with no
        // polling or replay and without disturbing the already-forgotten B.
        tokio::time::pause();
        let mut next = Box::pin(expire_socket.next_message());
        tokio::select! {
            biased;
            result = &mut next => panic!("unexpected immediate real read: {result:?}"),
            _ = tokio::task::yield_now() => {}
        }
        tokio::time::advance(Duration::from_secs(301)).await;
        let expired = (&mut next).await;
        tokio::time::resume();
        drop(next);
        assert!(matches!(
            expired,
            Err(ScopedSocketError::Cancelled(DispatchCancelled::Expired))
        ));
        assert!(expire_socket.is_closed());
        assert!(matches!(
            expire_socket.send_text("after-expiry").await,
            Err(ScopedSocketError::Closed)
        ));
        drop(expire_socket);
        assert_eq!(owner.dispatch_permit_count(expire_intent), 0);
    }
}
