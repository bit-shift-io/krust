// HTTP and WebSocket handler layer for the krust terminal server.
//
// `ws_handler`/`handle_socket` drive the WebSocket protocol (replay history,
// forward PTY output, accept JSON control + raw binary input). The remaining
// handlers serve the terminal HTML and the built WASM package.

use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        Path, Query, State,
    },
    http::header,
    http::HeaderMap,
    http::HeaderValue,
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use futures_util::{
    stream::{SplitSink, SplitStream},
    SinkExt, StreamExt,
};
use serde::Deserialize;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::sync::broadcast;

use crate::config::is_lan_host;
use crate::history::{Resync, StreamOffset};
use crate::info::{is_loopback_host, SessionSummary};
use crate::lan::{is_remote, Peer};
use crate::replay::{alt_align_prelude, screen_image};
use crate::session::{attach, lock, AppState, Session};

const INDEX_HTML: &str = include_str!("../../client/res/server.html");
const RUNTIME_JS: &str = include_str!("../../client/res/krust_runtime.js");
/// The page's scripts, served from `/js/`.
macro_rules! scripts {
    ($($name:literal),*) => {
        [$(($name, include_str!(concat!("../../client/res/js/", $name)))),*]
    };
}
const SCRIPTS: [(&str, &str); 8] = scripts![
    "main.js",
    "wasm.js",
    "status.js",
    "screen.js",
    "connection.js",
    "keyboard.js",
    "pointer.js",
    "menu.js"
];
const TERMINAL_WASM: &[u8] =
    include_bytes!("../../target/wasm/wasm32-unknown-unknown/release/terminal_client.wasm");

/// Max bytes per WS binary frame.
pub(crate) const BINARY_FRAME_MAX: usize = 16 * 1024;

/// Control frame telling the client to throw away its parser state.
const RESET_MESSAGE: &str = r#"{"type":"Reset"}"#;
/// Control frame ending a replay: output from here on is live.
const LIVE_MESSAGE: &str = r#"{"type":"Live"}"#;
/// Control frame saying the shell is gone.
const EXIT_MESSAGE: &str = r#"{"type":"Exit"}"#;

/// How long to wait for a new client to say how big it is before replaying.
const FIRST_RESIZE_WAIT: Duration = Duration::from_millis(500);

/// How many catch-up attempts a single client gets before we give up on it.
///
/// A client that needs one resync was briefly busy; one that needs a
/// continuous run of them is not draining its socket fast enough to ever
/// overtake the PTY, so every delta is overtaken by new output before it
/// lands. Re-sending tails in that state would spin forever -- and the
/// unbounded copying of the log to do it is what turns a slow tab into a
/// wedged server. Past this many we tell the client to start over from the
/// retained window instead, which is bounded and always leaves it with a
/// stream that is consistent with what it is parsing.
pub(crate) const MAX_CONSECUTIVE_RESYNCS: u32 = 3;

/// The write half of a split WebSocket, i.e. what PTY output is sent on.
type WsSender = SplitSink<WebSocket, Message>;

/// Send output as binary frames no larger than [`BINARY_FRAME_MAX`]: history
/// replays approach 512 KB, past what a WS frame should be.
async fn send_bytes(ws: &mut WsSender, bytes: &[u8]) -> Result<(), ()> {
    for chunk in bytes.chunks(BINARY_FRAME_MAX) {
        ws.send(Message::Binary(chunk.to_vec()))
            .await
            .map_err(|_| ())?;
    }
    Ok(())
}

async fn send_control(ws: &mut WsSender, message: &str) -> Result<(), ()> {
    ws.send(Message::Text(message.to_string()))
        .await
        .map_err(|_| ())
}

/// Restart a client: `Reset`, the retained log if `with_log`, an image of the
/// current screen, then `Live`. Returns the offset the client is now at.
///
/// The image comes from the mirror parser, so it is exact even though the log
/// window is a mid-stream cut.
async fn send_replay(
    ws: &mut WsSender,
    session: &Session,
    with_log: bool,
) -> Result<StreamOffset, ()> {
    // Mirror before log: the reader appends to the log first, so the log
    // always reaches the mirror's offset. No lock is held across an await.
    let (screen, modes, upto) = {
        let m = lock(&session.mirror);
        (
            m.parser.screen().clone(),
            m.parser.callbacks().modes,
            m.upto,
        )
    };
    let mut replay = Vec::new();
    if with_log {
        // The reset client is on the normal screen. Point it at whichever
        // screen the mirror owns *before* the log, or a window that rotated
        // past the `CSI ? 1049 h` writes a TUI's cells into the normal grid.
        if let Some(prelude) = alt_align_prelude(false, screen.alternate_screen()) {
            replay.extend_from_slice(prelude);
        }
        replay.extend(lock(&session.history).before(upto));
    }
    // The image's baseline is exactly what the client will have parsed.
    let image = screen_image(&screen, modes, &replay);
    // No client has seen a new session's output, so it is not history: its
    // startup queries are still waiting for answers, and `Live` goes first.
    let unseen = with_log && !session.replayed.swap(true, Ordering::SeqCst);
    send_control(ws, RESET_MESSAGE).await?;
    if unseen {
        send_control(ws, LIVE_MESSAGE).await?;
    }
    send_bytes(ws, &replay).await?;
    send_bytes(ws, &image).await?;
    if !unseen {
        send_control(ws, LIVE_MESSAGE).await?;
    }
    Ok(upto)
}

/// Send a client whatever it is missing and advance `sent_upto`. Returns
/// whether anything went out (a client that was already current gets nothing).
///
/// `force_full` restarts the client outright; so does a position that has
/// aged out of the log.
async fn send_resync(
    ws: &mut WsSender,
    session: &Session,
    sent_upto: &mut StreamOffset,
    force_full: bool,
) -> Result<bool, ()> {
    let plan = if force_full {
        Resync::FullReset
    } else {
        lock(&session.history).resync(*sent_upto)
    };
    match plan {
        Resync::UpToDate => return Ok(false),
        // A tail continues the client's own bytes, so its parser resumes.
        Resync::Tail(tail) => {
            send_bytes(ws, &tail).await?;
            *sent_upto += tail.len() as StreamOffset;
        }
        Resync::FullReset => *sent_upto = send_replay(ws, session, false).await?,
    }
    Ok(true)
}

/// Counts catch-up attempts for one client so a hopeless one can be cut loose.
///
/// A client that needs a single resync was briefly busy. One that needs a
/// continuous run of them is not draining its socket fast enough to ever
/// overtake the PTY: every tail is overtaken by new output before it lands,
/// so resyncing again would spin forever and keep copying the log to do it.
/// After `MAX_CONSECUTIVE_RESYNCS` we hand the client a full restart instead,
/// which is bounded and always leaves it parsing a stream that is consistent
/// with what it has been told to expect.
#[derive(Default)]
pub(crate) struct ResyncStreak {
    consecutive: u32,
}

impl ResyncStreak {
    /// Record a catch-up that actually sent bytes.
    pub(crate) fn attempt(&mut self) {
        self.consecutive += 1;
        if self.consecutive > MAX_CONSECUTIVE_RESYNCS {
            self.consecutive = 0;
        }
    }

    /// Whether the next catch-up should skip the trivial tail and restart the
    /// client outright. A no-op `UpToDate` pass never even increments the
    /// streak (see [`resync`]), so a client that merely crosses budget
    /// bookkeeping can no longer be escalated into a needless restart.
    pub(crate) fn should_force(&self) -> bool {
        self.consecutive >= MAX_CONSECUTIVE_RESYNCS
    }

    /// Record a frame that went out live, i.e. a client that is keeping up.
    pub(crate) fn kept_up(&mut self) {
        self.consecutive = 0;
    }
}

/// Forwards one client's share of a session's output.
struct Forwarder<'a> {
    ws: &'a mut WsSender,
    session: &'a Session,
    sent_upto: StreamOffset,
    streak: ResyncStreak,
}

impl Forwarder<'_> {
    /// Bring the client back to a contiguous stream, escalating to a full
    /// restart once it has spent too many attempts on catch-ups.
    async fn resync(&mut self) -> Result<(), ()> {
        let force = self.streak.should_force();
        if send_resync(self.ws, self.session, &mut self.sent_upto, force).await? {
            self.streak.attempt();
        }
        Ok(())
    }

    async fn frame(&mut self, offset: StreamOffset, bytes: &[u8]) -> Result<(), ()> {
        // Already covered by a catch-up or the replay.
        if offset < self.sent_upto {
            return Ok(());
        }
        // A gap, which the client's parser cannot tolerate.
        if offset != self.sent_upto {
            return self.resync().await;
        }
        self.streak.kept_up();
        send_bytes(self.ws, bytes).await?;
        self.sent_upto += bytes.len() as StreamOffset;
        Ok(())
    }

    /// Forward until the client goes away or the shell exits.
    async fn run(
        mut self,
        mut pty_rx: broadcast::Receiver<(StreamOffset, std::sync::Arc<Vec<u8>>)>,
    ) -> Result<(), ()> {
        use broadcast::error::{RecvError, TryRecvError};
        let mut exited = self.session.exited.clone();
        loop {
            let frame = tokio::select! {
                biased;
                frame = pty_rx.recv() => frame,
                () = async { let _ = exited.wait_for(|e| *e).await; } => break,
            };
            match frame {
                Ok((offset, bytes)) => self.frame(offset, &bytes).await?,
                // The bounded channel dropped frames; they are in the log.
                Err(RecvError::Lagged(_)) => self.resync().await?,
                Err(RecvError::Closed) => break,
            }
        }
        loop {
            match pty_rx.try_recv() {
                Ok((offset, bytes)) => self.frame(offset, &bytes).await?,
                Err(TryRecvError::Lagged(_)) => self.resync().await?,
                Err(_) => break,
            }
        }
        send_control(self.ws, EXIT_MESSAGE).await?;
        self.ws.send(Message::Close(None)).await.map_err(|_| ())
    }
}

/// Apply one message from the client. Returns whether it was a resize.
fn client_message(session: &Session, message: Message) -> bool {
    match message {
        Message::Text(text) => match serde_json::from_str::<ClientMessage>(&text) {
            Ok(ClientMessage::Input { data }) => session.send_input(data.into_bytes()),
            Ok(ClientMessage::Resize {
                cols,
                rows,
                pixel_width,
                pixel_height,
            }) => {
                session.resize(cols, rows, pixel_width, pixel_height);
                return true;
            }
            Ok(ClientMessage::Close) => session.end(),
            Err(_) => {}
        },
        // Raw PTY input: no JSON framing, bytes go straight to the shell.
        Message::Binary(bytes) => session.send_input(bytes),
        _ => {}
    }
    false
}

/// Read and discard until the client closes, so our last frames are not lost
/// to a connection reset.
async fn drain(receiver: &mut SplitStream<WebSocket>) {
    let _ = tokio::time::timeout(Duration::from_secs(1), async {
        while let Some(Ok(_)) = receiver.next().await {}
    })
    .await;
}

/// Tell a client why it has no shell, in the terminal, the way an exit looks
/// so that it does not reconnect in a loop.
async fn refuse(socket: WebSocket, reason: &str) {
    eprintln!("krust: {reason}");
    let (mut ws, mut receiver) = socket.split();
    let text = format!("krust: {reason}\r\n");
    let sent = async {
        send_control(&mut ws, RESET_MESSAGE).await?;
        send_bytes(&mut ws, text.as_bytes()).await?;
        send_control(&mut ws, LIVE_MESSAGE).await?;
        send_control(&mut ws, EXIT_MESSAGE).await?;
        ws.send(Message::Close(None)).await.map_err(|_| ())
    };
    if sent.await.is_ok() {
        drain(&mut receiver).await;
    }
}

#[derive(Deserialize)]
pub(crate) struct WsQuery {
    s: Option<String>,
    dir: Option<String>,
}

#[derive(Deserialize)]
#[serde(tag = "type")]
pub(crate) enum ClientMessage {
    Input {
        data: String,
    },
    Resize {
        cols: u16,
        rows: u16,
        pixel_width: u16,
        pixel_height: u16,
    },
    /// End the shell, and with it the session.
    Close,
}

pub(crate) async fn index(State(state): State<AppState>) -> impl IntoResponse {
    let ancestors = HeaderValue::from_str(&state.config.frame_ancestors())
        .unwrap_or_else(|_| HeaderValue::from_static("frame-ancestors 'self'"));
    (
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/html; charset=utf-8"),
            ),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
            (header::CONTENT_SECURITY_POLICY, ancestors),
        ],
        INDEX_HTML,
    )
}

/// Serve the built WASM package, embedded directly in the binary so a
/// single compiled `krust` executable is fully self-contained.
pub(crate) async fn pkg_wasm() -> ([(header::HeaderName, &'static str); 2], &'static [u8]) {
    (
        [
            (header::CONTENT_TYPE, "application/wasm"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        TERMINAL_WASM,
    )
}

type Script = ([(header::HeaderName, &'static str); 2], &'static str);

fn javascript(source: &'static str) -> Script {
    (
        [
            (header::CONTENT_TYPE, "text/javascript; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        source,
    )
}

/// Serve the `krust` FFI runtime, embedded directly in the binary.
pub(crate) async fn runtime_js() -> Script {
    javascript(RUNTIME_JS)
}

/// Serve one of the page's scripts.
pub(crate) async fn script(Path(name): Path<String>) -> Result<Script, StatusCode> {
    let (_, source) = SCRIPTS
        .iter()
        .find(|(n, _)| *n == name)
        .ok_or(StatusCode::NOT_FOUND)?;
    Ok(javascript(source))
}

/// List the running terminals, most recently active first, for the page's
/// session menu. Unlike the other routes this one has no CORS headers, and on
/// a loopback bind it only answers to a loopback `Host`.
pub(crate) async fn list_sessions(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let local = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .is_some_and(is_loopback_host);
    if !state.is_lan() && !local {
        return StatusCode::FORBIDDEN.into_response();
    }

    let mut rows: Vec<_> = state
        .sessions
        .read()
        .await
        .iter()
        .filter(|(_, s)| s.is_alive.load(Ordering::SeqCst))
        .map(|(id, s)| {
            let m = lock(&s.mirror);
            (m.last_output, id.clone(), m.parser.callbacks().name())
        })
        .collect();
    rows.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

    let list: Vec<SessionSummary> = rows
        .into_iter()
        .map(|(last_output, id, title)| SessionSummary {
            id,
            title,
            idle_secs: last_output.elapsed().as_secs(),
        })
        .collect();
    ([(header::CACHE_CONTROL, "no-store")], Json(list)).into_response()
}

pub(crate) async fn ws_handler(
    ws: WebSocketUpgrade,
    Query(query): Query<WsQuery>,
    headers: HeaderMap,
    peer: Peer,
    State(state): State<AppState>,
) -> impl IntoResponse {
    // Validate WebSocket Origin header to prevent CSWSH.
    let header = |name| {
        headers
            .get(name)
            .and_then(|v: &HeaderValue| v.to_str().ok())
    };
    if let Some(origin) = headers.get(header::ORIGIN) {
        let allowed = origin.to_str().is_ok_and(|o| {
            state
                .config
                .is_origin_allowed(o, header(header::HOST), state.is_lan())
        });
        if !allowed {
            return StatusCode::FORBIDDEN.into_response();
        }
    }

    let session_id = query
        .s
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "default".to_string());
    let start_dir = query.dir;

    let remote = is_remote(&peer);
    ws.on_upgrade(move |socket| handle_socket(socket, state, session_id, start_dir, remote))
        .into_response()
}

async fn handle_socket(
    socket: WebSocket,
    state: AppState,
    session_id: String,
    start_dir: Option<String>,
    remote: bool,
) {
    let mut hosts = state.host.subscribe();
    let session = match attach(&state, &session_id, start_dir.as_deref()).await {
        Ok(session) => session,
        Err(reason) => return refuse(socket, &reason).await,
    };
    let (mut ws_sender, mut ws_receiver) = socket.split();

    // 1. Size the terminal for this client, so the replay is laid out right.
    let deadline = tokio::time::Instant::now() + FIRST_RESIZE_WAIT;
    loop {
        match tokio::time::timeout_at(deadline, ws_receiver.next()).await {
            Ok(Some(Ok(message))) => {
                if client_message(&session, message) {
                    break;
                }
            }
            Ok(_) => return,
            Err(_) => break,
        }
    }

    // 2. Replay. Subscribe *before* snapshotting, or output produced in
    // between would be in neither and the client would silently lose it.
    let pty_rx = session.tx.subscribe();
    let Ok(sent_upto) = send_replay(&mut ws_sender, &session, true).await else {
        return;
    };

    // 3. Both directions at once; whichever ends first drops the other.
    let forwarder = Forwarder {
        ws: &mut ws_sender,
        session: &session,
        sent_upto,
        streak: ResyncStreak::default(),
    };
    let shell_exited = tokio::select! {
        sent = forwarder.run(pty_rx) => sent.is_ok(),
        () = async {
            while let Some(Ok(message)) = ws_receiver.next().await {
                client_message(&session, message);
            }
        } => false,
        // LAN access switched off under a device on the network.
        _ = hosts.wait_for(|h| !is_lan_host(h)), if remote => false,
    };
    if !shell_exited && remote && !state.is_lan() {
        let _ = ws_sender.send(Message::Close(None)).await;
    }
    if shell_exited {
        drain(&mut ws_receiver).await;
    }
    // The session stays for the next page load; dropping `session` only
    // releases this connection.
}
