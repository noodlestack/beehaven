//! Native Rust Apache Guacamole WebSocket-to-`guacd` tunnel & `.guac` session recorder.
//!
//! Eliminates Java/Tomcat completely:
//! React (`guacamole-common-js`) <--WebSocket (127.0.0.1 + 256-bit CSPRNG token)--> Rust Tunnel
//! <--Guacamole TCP Protocol--> `guacd` (`apache/guacamole-server` :4822) <--VNC/RDP/SSH--> Sandbox

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::Message;
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::guac::protocol::{
    build_connect_args, encode_instruction, parse_instruction, read_instruction_from_stream,
};
use crate::models::{GuacConnectRequest, GuacDaemonStatus, GuacRecordingInfo, GuacSessionInfo};
use crate::sync_util::lock_unpoisoned;
use crate::time_util::now_rfc3339;

const PENDING_TOKEN_TTL_SECS: u64 = 60;

#[derive(Clone)]
struct PendingSession {
    session_id: String,
    req: GuacConnectRequest,
    recording_path: Option<PathBuf>,
    created_instant: Instant,
}

/// Manages a localhost-only WebSocket tunnel server bridging `guacamole-common-js` to `guacd`.
pub struct GuacTunnelManager {
    addr: SocketAddr,
    pending: Arc<Mutex<HashMap<String, PendingSession>>>,
    active_count: Arc<Mutex<usize>>,
}

impl GuacTunnelManager {
    /// Start the localhost WebSocket tunnel listener on `127.0.0.1:0` (ephemeral port).
    pub async fn start() -> AppResult<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let pending: Arc<Mutex<HashMap<String, PendingSession>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let active_count: Arc<Mutex<usize>> = Arc::new(Mutex::new(0));

        let pending_clone = Arc::clone(&pending);
        let active_clone = Arc::clone(&active_count);

        tokio::spawn(async move {
            loop {
                match listener.accept().await {
                    Ok((stream, _peer)) => {
                        let p = Arc::clone(&pending_clone);
                        let a = Arc::clone(&active_clone);
                        tokio::spawn(async move {
                            if let Err(e) = handle_ws_connection(stream, p, a).await {
                                tracing::warn!("Guacamole tunnel session ended: {}", e);
                            }
                        });
                    }
                    Err(e) => {
                        tracing::error!("Guacamole tunnel accept error: {}", e);
                        break;
                    }
                }
            }
        });

        Ok(Self {
            addr,
            pending,
            active_count,
        })
    }

    pub fn ws_base_url(&self) -> String {
        format!("ws://127.0.0.1:{}", self.addr.port())
    }

    pub fn active_sessions(&self) -> usize {
        *lock_unpoisoned(&self.active_count)
    }

    /// Mint a single-use 256-bit OS CSPRNG WebSocket tunnel URL for a validated connection request.
    pub fn create_session(
        &self,
        req: GuacConnectRequest,
        recordings_dir: &Path,
    ) -> AppResult<GuacSessionInfo> {
        validate_connect_request(&req)?;

        let session_id = Uuid::new_v4().to_string();
        let token = generate_csprng_hex_token()?;

        let recording_path = if req.record_session {
            std::fs::create_dir_all(recordings_dir)?;
            let safe_label = req
                .label
                .as_deref()
                .map(crate::learning::sanitize_slug)
                .unwrap_or_else(|| req.protocol.as_wire().to_string());
            Some(recordings_dir.join(format!("{}-{}.guac", safe_label, &session_id[..8])))
        } else {
            None
        };

        let target = format!("{}:{}", req.hostname, req.port);
        let protocol = req.protocol;
        let rec_str = recording_path
            .as_ref()
            .map(|p| p.to_string_lossy().to_string());

        {
            let mut map = lock_unpoisoned(&self.pending);
            // Prune expired unused tokens
            map.retain(|_, v| v.created_instant.elapsed().as_secs() < PENDING_TOKEN_TTL_SECS);
            map.insert(
                token.clone(),
                PendingSession {
                    session_id: session_id.clone(),
                    req,
                    recording_path,
                    created_instant: Instant::now(),
                },
            );
        }

        Ok(GuacSessionInfo {
            session_id,
            ws_url: format!("ws://127.0.0.1:{}/?token={}", self.addr.port(), token),
            protocol,
            target,
            recording_path: rec_str,
            created_at: now_rfc3339(),
        })
    }
}

fn validate_connect_request(req: &GuacConnectRequest) -> AppResult<()> {
    let host = req.hostname.trim();
    if host.is_empty()
        || host.len() > 253
        || host.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(AppError::user(
            "GUAC_INVALID_HOST",
            "Target hostname must be a valid non-empty host or IP without whitespace.",
        ));
    }
    if req.port == 0 {
        return Err(AppError::user(
            "GUAC_INVALID_PORT",
            "Target port must be between 1 and 65535.",
        ));
    }
    if let Some(gh) = &req.guacd_host {
        if gh.trim().is_empty() || gh.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(AppError::user(
                "GUAC_INVALID_DAEMON_HOST",
                "guacd hostname must not contain whitespace or control characters.",
            ));
        }
    }
    Ok(())
}

fn generate_csprng_hex_token() -> AppResult<String> {
    let mut buf = [0u8; 32];
    getrandom::fill(&mut buf).map_err(|e| {
        AppError::user(
            "GUAC_CSPRNG_ERROR",
            format!("OS CSPRNG error generating Guacamole token: {e}"),
        )
    })?;
    Ok(buf.iter().map(|b| format!("{b:02x}")).collect())
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn consume_pending_token(
    pending: &Arc<Mutex<HashMap<String, PendingSession>>>,
    candidate: &str,
) -> Option<PendingSession> {
    let mut map = lock_unpoisoned(pending);
    let mut matched_key: Option<String> = None;
    for key in map.keys() {
        if constant_time_eq(key.as_bytes(), candidate.as_bytes()) {
            matched_key = Some(key.clone());
        }
    }
    let key = matched_key?;
    let entry = map.remove(&key)?;
    if entry.created_instant.elapsed().as_secs() >= PENDING_TOKEN_TTL_SECS {
        return None;
    }
    Some(entry)
}

async fn handle_ws_connection(
    stream: TcpStream,
    pending: Arc<Mutex<HashMap<String, PendingSession>>>,
    active_count: Arc<Mutex<usize>>,
) -> AppResult<()> {
    let mut extracted_token = String::new();
    let ws_stream = tokio_tungstenite::accept_hdr_async(
        stream,
        |req: &Request, mut response: Response| -> Result<Response, ErrorResponse> {
            if let Some(query) = req.uri().query() {
                for pair in query.split('&') {
                    if let Some(val) = pair.strip_prefix("token=") {
                        extracted_token = val.to_string();
                    }
                }
            }
            // Negotiate standard "guacamole" subprotocol when requested by guacamole-common-js
            if let Some(proto) = req.headers().get("Sec-WebSocket-Protocol") {
                if let Ok(s) = proto.to_str() {
                    if s.split(',').any(|p| p.trim() == "guacamole") {
                        response
                            .headers_mut()
                            .insert("Sec-WebSocket-Protocol", "guacamole".parse().unwrap());
                    }
                }
            }
            Ok(response)
        },
    )
    .await
    .map_err(|e| {
        AppError::user(
            "GUAC_WS_HANDSHAKE",
            format!("WebSocket handshake failed: {e}"),
        )
    })?;

    let session = consume_pending_token(&pending, &extracted_token).ok_or_else(|| {
        AppError::user(
            "GUAC_UNAUTHORIZED_TOKEN",
            "Missing, expired, or already-used Guacamole tunnel token.",
        )
    })?;

    struct ActiveGuard(Arc<Mutex<usize>>);
    impl Drop for ActiveGuard {
        fn drop(&mut self) {
            let mut c = lock_unpoisoned(&self.0);
            *c = c.saturating_sub(1);
        }
    }
    {
        let mut c = lock_unpoisoned(&active_count);
        *c += 1;
    }
    let _guard = ActiveGuard(active_count);

    let guacd_host = session
        .req
        .guacd_host
        .as_deref()
        .unwrap_or("127.0.0.1")
        .trim();
    let guacd_port = session.req.guacd_port.unwrap_or(4822);
    let mut guacd = tokio::time::timeout(
        Duration::from_secs(5),
        TcpStream::connect((guacd_host, guacd_port)),
    )
    .await
    .map_err(|_| {
        AppError::user(
            "GUACD_TIMEOUT",
            format!("Timed out connecting to guacd at {guacd_host}:{guacd_port}."),
        )
    })?
    .map_err(|e| {
        AppError::user(
            "GUACD_UNREACHABLE",
            format!("Could not connect to guacd at {guacd_host}:{guacd_port}: {e}"),
        )
    })?;

    // ---- Apache Guacamole Protocol Handshake ----
    // 1. select <protocol>
    let select_cmd = encode_instruction("select", &[session.req.protocol.as_wire()]);
    guacd.write_all(select_cmd.as_bytes()).await?;

    // 2. read `args` from guacd
    let args_raw = read_instruction_from_stream(&mut guacd).await?;
    let (op, arg_names) = parse_instruction(&args_raw)?;
    if op != "args" {
        return Err(AppError::user(
            "GUAC_HANDSHAKE_FAILED",
            format!("Expected `args` from guacd, received `{op}`."),
        ));
    }

    // 3. send size, audio, video, image, connect
    let w = session.req.width.unwrap_or(1280).to_string();
    let h = session.req.height.unwrap_or(800).to_string();
    guacd
        .write_all(encode_instruction("size", &[&w, &h, "96"]).as_bytes())
        .await?;
    guacd
        .write_all(encode_instruction("audio", &[]).as_bytes())
        .await?;
    guacd
        .write_all(encode_instruction("video", &[]).as_bytes())
        .await?;
    guacd
        .write_all(
            encode_instruction("image", &["image/png", "image/jpeg", "image/webp"]).as_bytes(),
        )
        .await?;

    let connect_vals = build_connect_args(&arg_names, &session.req);
    let connect_refs: Vec<&str> = connect_vals.iter().map(|s| s.as_str()).collect();
    guacd
        .write_all(encode_instruction("connect", &connect_refs).as_bytes())
        .await?;

    // 4. read `ready` from guacd
    let ready_raw = read_instruction_from_stream(&mut guacd).await?;
    let (ready_op, _) = parse_instruction(&ready_raw)?;
    if ready_op != "ready" {
        return Err(AppError::user(
            "GUAC_HANDSHAKE_FAILED",
            format!("Expected `ready` from guacd, received `{ready_op}`: {ready_raw}"),
        ));
    }

    let mut recorder: Option<File> = match &session.recording_path {
        Some(path) => Some(
            OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(path)?,
        ),
        None => None,
    };

    let (mut ws_sink, mut ws_source) = ws_stream.split();
    let (mut guacd_reader, mut guacd_writer) = guacd.into_split();

    // Forward `ready` to client
    let _ = ws_sink.send(Message::Text(ready_raw.into())).await;

    // Task A: guacd TCP -> WebSocket (+ tee to `.guac` recording file)
    let to_client = tokio::spawn(async move {
        let mut buf = [0u8; 16384];
        let mut carry = String::new();
        loop {
            match guacd_reader.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let chunk = String::from_utf8_lossy(&buf[..n]);
                    carry.push_str(&chunk);
                    if let Some(last_semi) = carry.rfind(';') {
                        let complete = carry[..=last_semi].to_string();
                        carry = carry[last_semi + 1..].to_string();
                        if let Some(f) = recorder.as_mut() {
                            let _ = f.write_all(complete.as_bytes());
                        }
                        if ws_sink.send(Message::Text(complete.into())).await.is_err() {
                            break;
                        }
                    }
                }
            }
        }
    });

    // Task B: WebSocket -> guacd TCP
    let to_guacd = tokio::spawn(async move {
        while let Some(Ok(msg)) = ws_source.next().await {
            match msg {
                Message::Text(txt) => {
                    if guacd_writer.write_all(txt.as_bytes()).await.is_err() {
                        break;
                    }
                }
                Message::Binary(bin) => {
                    if guacd_writer.write_all(&bin).await.is_err() {
                        break;
                    }
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
        let _ = guacd_writer
            .write_all(encode_instruction("disconnect", &[]).as_bytes())
            .await;
    });

    tokio::select! {
        _ = to_client => {},
        _ = to_guacd => {},
    };

    tracing::info!("Guacamole session {} closed cleanly", session.session_id);
    Ok(())
}

/// Probe whether an Apache Guacamole `guacd` daemon is reachable and speaks the Guacamole protocol.
pub async fn probe_guacd(
    host: &str,
    port: u16,
    active_sessions: usize,
    tunnel_ws_base: String,
) -> GuacDaemonStatus {
    let connect_res = tokio::time::timeout(
        Duration::from_millis(1500),
        TcpStream::connect((host, port)),
    )
    .await;

    match connect_res {
        Ok(Ok(mut stream)) => {
            let probe_ok = async {
                stream
                    .write_all(encode_instruction("select", &["ssh"]).as_bytes())
                    .await?;
                let resp = read_instruction_from_stream(&mut stream).await?;
                let (op, args) = parse_instruction(&resp)?;
                if op == "args" {
                    let banner = args
                        .first()
                        .cloned()
                        .unwrap_or_else(|| "guacd-ready".to_string());
                    Ok::<String, AppError>(banner)
                } else {
                    Err(AppError::user("GUACD_UNEXPECTED", format!("Got `{op}`")))
                }
            }
            .await;

            match probe_ok {
                Ok(banner) => GuacDaemonStatus {
                    guacd_host: host.to_string(),
                    guacd_port: port,
                    reachable: true,
                    protocol_banner: Some(banner.clone()),
                    active_sessions,
                    tunnel_ws_base,
                    message: format!(
                        "Apache guacd reachable at {host}:{port} ({banner}). Ready for VNC, RDP, SSH & Kubernetes sandboxes."
                    ),
                },
                Err(e) => GuacDaemonStatus {
                    guacd_host: host.to_string(),
                    guacd_port: port,
                    reachable: false,
                    protocol_banner: None,
                    active_sessions,
                    tunnel_ws_base,
                    message: format!("Port {host}:{port} answered but did not speak Guacamole protocol: {e}"),
                },
            }
        }
        _ => GuacDaemonStatus {
            guacd_host: host.to_string(),
            guacd_port: port,
            reachable: false,
            protocol_banner: None,
            active_sessions,
            tunnel_ws_base,
            message: format!(
                "guacd not detected at {host}:{port}. Start it in 1 command: `docker compose -f docker/guacamole-sandbox.compose.yml up -d` (or try the built-in Demo Recording Player!)."
            ),
        },
    }
}

/// List saved `.guac` session recordings in the app recordings directory.
pub fn list_recordings(recordings_dir: &Path) -> AppResult<Vec<GuacRecordingInfo>> {
    if !recordings_dir.exists() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for entry in std::fs::read_dir(recordings_dir)?.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) == Some("guac") {
            let meta = entry.metadata()?;
            let fname = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("recording")
                .to_string();
            out.push(GuacRecordingInfo {
                id: fname.clone(),
                label: fname,
                file_path: path.to_string_lossy().to_string(),
                bytes: meta.len(),
                created_at: now_rfc3339(),
            });
        }
    }
    out.sort_by(|a, b| b.file_path.cmp(&a.file_path));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::GuacProtocol;

    #[tokio::test]
    async fn full_websocket_to_mock_guacd_handshake_and_recording() {
        // 1. Spin up a mock Apache `guacd` TCP server
        let mock_guacd = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let guacd_port = mock_guacd.local_addr().unwrap().port();

        tokio::spawn(async move {
            if let Ok((mut sock, _)) = mock_guacd.accept().await {
                let sel = read_instruction_from_stream(&mut sock).await.unwrap();
                assert_eq!(sel, "6.select,3.vnc;");
                sock.write_all(
                    encode_instruction("args", &["VERSION_1_5_0", "hostname", "port"]).as_bytes(),
                )
                .await
                .unwrap();

                // Drain size, audio, video, image, connect
                loop {
                    let instr = read_instruction_from_stream(&mut sock).await.unwrap();
                    let (op, _) = parse_instruction(&instr).unwrap();
                    if op == "connect" {
                        break;
                    }
                }
                sock.write_all(encode_instruction("ready", &["$mock-conn-1"]).as_bytes())
                    .await
                    .unwrap();
                sock.write_all(encode_instruction("size", &["0", "640", "480"]).as_bytes())
                    .await
                    .unwrap();
                sock.write_all(encode_instruction("sync", &["1000"]).as_bytes())
                    .await
                    .unwrap();
                tokio::time::sleep(Duration::from_millis(120)).await;
            }
        });

        // 2. Start Beehaven's native Rust Guacamole WebSocket tunnel
        let mgr = GuacTunnelManager::start().await.unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let session = mgr
            .create_session(
                GuacConnectRequest {
                    protocol: GuacProtocol::Vnc,
                    hostname: "127.0.0.1".into(),
                    port: 5900,
                    username: None,
                    password: None,
                    width: Some(640),
                    height: Some(480),
                    guacd_host: Some("127.0.0.1".into()),
                    guacd_port: Some(guacd_port),
                    record_session: true,
                    label: Some("smoke-vnc".into()),
                },
                tmp.path(),
            )
            .unwrap();

        // 3. Connect as a WebSocket client (just like guacamole-common-js)
        let (mut ws, _) = tokio_tungstenite::connect_async(&session.ws_url)
            .await
            .unwrap();
        let first = ws.next().await.unwrap().unwrap().into_text().unwrap();
        assert!(first.contains("5.ready,12.$mock-conn-1;"));

        let second = ws.next().await.unwrap().unwrap().into_text().unwrap();
        assert!(second.contains("4.size,1.0,3.640,3.480;"));

        let _ = ws.close(None).await;
        tokio::time::sleep(Duration::from_millis(60)).await;

        // 4. Verify `.guac` recording file was written to disk
        let rec_path = PathBuf::from(session.recording_path.unwrap());
        let recorded = std::fs::read_to_string(&rec_path).unwrap();
        assert!(recorded.contains("4.size,1.0,3.640,3.480;"));
    }
}
