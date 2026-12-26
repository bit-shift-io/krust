//! Behaviour tests that drive a real server over a real WebSocket.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::session::{AppState, Session};

#[derive(Debug, PartialEq)]
pub(crate) enum Frame {
    Text(String),
    Binary(Vec<u8>),
    Close,
}

/// The smallest WebSocket client that can talk to the server.
pub(crate) struct Client {
    stream: TcpStream,
    buf: Vec<u8>,
}

impl Client {
    fn open(addr: SocketAddr, path: &str, origin: Option<&str>, host: &str) -> (u16, Self) {
        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_millis(50)))
            .unwrap();
        let origin = origin.map_or(String::new(), |o| format!("Origin: {o}\r\n"));
        write!(
            stream,
            "GET {path} HTTP/1.1\r\nHost: {host}\r\nUpgrade: websocket\r\n\
             Connection: Upgrade\r\nSec-WebSocket-Version: 13\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n{origin}\r\n"
        )
        .unwrap();
        let mut client = Client {
            stream,
            buf: Vec::new(),
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        let end = loop {
            if let Some(i) = client.buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break i + 4;
            }
            assert!(Instant::now() < deadline, "no handshake response");
            client.fill();
        };
        let head = String::from_utf8_lossy(&client.buf[..end]).into_owned();
        client.buf.drain(..end);
        (head.split(' ').nth(1).unwrap().parse().unwrap(), client)
    }

    fn fill(&mut self) -> bool {
        let mut chunk = [0u8; 65536];
        match self.stream.read(&mut chunk) {
            Ok(0) => false,
            Ok(n) => {
                self.buf.extend_from_slice(&chunk[..n]);
                true
            }
            Err(e) => matches!(
                e.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
            ),
        }
    }

    fn parse(&mut self) -> Option<Frame> {
        if self.buf.len() < 2 {
            return None;
        }
        let (mut len, mut at) = ((self.buf[1] & 0x7f) as usize, 2);
        if len >= 126 {
            let n = if len == 126 { 2 } else { 8 };
            if self.buf.len() < at + n {
                return None;
            }
            len = self.buf[at..at + n]
                .iter()
                .fold(0, |a, &b| a << 8 | b as usize);
            at += n;
        }
        if self.buf.len() < at + len {
            return None;
        }
        let opcode = self.buf[0] & 0x0f;
        let body = self.buf[at..at + len].to_vec();
        self.buf.drain(..at + len);
        Some(match opcode {
            1 => Frame::Text(String::from_utf8(body).unwrap()),
            8 => Frame::Close,
            _ => Frame::Binary(body),
        })
    }

    /// The next frame, or `None` if nothing arrives in `wait` or the peer hung up.
    pub(crate) fn next(&mut self, wait: Duration) -> Option<Frame> {
        let deadline = Instant::now() + wait;
        loop {
            if let Some(f) = self.parse() {
                return Some(f);
            }
            if Instant::now() >= deadline || !self.fill() {
                return None;
            }
        }
    }

    fn send_frame(&mut self, opcode: u8, body: &[u8]) {
        let mut f = vec![0x80 | opcode];
        match body.len() {
            n if n < 126 => f.push(0x80 | n as u8),
            n if n <= u16::MAX as usize => {
                f.push(0x80 | 126);
                f.extend_from_slice(&(n as u16).to_be_bytes());
            }
            n => {
                f.push(0x80 | 127);
                f.extend_from_slice(&(n as u64).to_be_bytes());
            }
        }
        f.extend_from_slice(&[0; 4]); // zero mask: the body goes as is
        f.extend_from_slice(body);
        self.stream.write_all(&f).unwrap();
    }

    pub(crate) fn input(&mut self, data: &[u8]) {
        self.send_frame(2, data);
    }

    pub(crate) fn resize(&mut self, cols: u32, rows: u32) {
        let msg = format!(
            r#"{{"type":"Resize","cols":{cols},"rows":{rows},"pixel_width":0,"pixel_height":0}}"#
        );
        self.send_frame(1, msg.as_bytes());
    }

    pub(crate) fn close_shell(&mut self) {
        self.send_frame(1, br#"{"type":"Close"}"#);
    }

    /// Frames up to and including the first one `stop` accepts.
    pub(crate) fn until(&mut self, mut stop: impl FnMut(&Frame) -> bool) -> Vec<Frame> {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut seen = Vec::new();
        while Instant::now() < deadline {
            match self.next(Duration::from_millis(100)) {
                Some(f) => {
                    let done = stop(&f);
                    seen.push(f);
                    if done {
                        return seen;
                    }
                }
                None => std::thread::sleep(Duration::from_millis(10)),
            }
        }
        panic!(
            "expected frame never arrived; saw {:?}",
            String::from_utf8_lossy(&bytes(&seen))
        );
    }

    /// Binary output until it contains `needle`.
    pub(crate) fn until_output(&mut self, needle: &str) -> Vec<u8> {
        let mut all = Vec::new();
        self.until(|f| {
            if let Frame::Binary(b) = f {
                all.extend_from_slice(b);
            }
            contains(&all, needle.as_bytes())
        });
        all
    }
}

pub(crate) fn bytes(frames: &[Frame]) -> Vec<u8> {
    frames
        .iter()
        .flat_map(|f| match f {
            Frame::Binary(b) => b.clone(),
            _ => Vec::new(),
        })
        .collect()
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

fn is_text(f: &Frame, kind: &str) -> bool {
    matches!(f, Frame::Text(t) if *t == format!(r#"{{"type":"{kind}"}}"#))
}

pub(crate) fn state_with(shell: &str) -> AppState {
    AppState {
        sessions: Default::default(),
        config: Arc::new(crate::config::KrustConfig::default()),
        host: Arc::new(tokio::sync::watch::Sender::new("127.0.0.1".to_string())),
        shell: shell.into(),
    }
}

async fn serve(state: AppState) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, crate::app(state)).await.unwrap() });
    addr
}

fn connect(addr: SocketAddr, id: &str) -> Client {
    let (status, c) = Client::open(addr, &format!("/ws?s={id}"), None, "localhost");
    assert_eq!(status, 101);
    c
}

/// Connect, size the terminal, and wait for a shell that answers.
fn ready(addr: SocketAddr, id: &str) -> Client {
    let mut c = connect(addr, id);
    c.resize(80, 24);
    c.input(b"echo re''ady\n");
    c.until_output("ready");
    c
}

async fn session(state: &AppState, id: &str) -> Arc<Session> {
    state
        .sessions
        .read()
        .await
        .get(id)
        .expect("session")
        .clone()
}

async fn eventually(what: &str, mut ok: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(8);
    while !ok() {
        assert!(Instant::now() < deadline, "never happened: {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn scratch(name: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!("krust-test-{}-{name}", std::process::id()));
    let _ = std::fs::remove_file(&p);
    p
}

/// What a fresh client's screen looks like after `data`.
fn screen_of(data: &[u8]) -> String {
    let mut p = vt100::Parser::new(24, 80, 0);
    p.process(data);
    p.screen().contents()
}

macro_rules! server_test {
    ($name:ident, $body:block) => {
        #[tokio::test(flavor = "multi_thread", worker_threads = 3)]
        async fn $name() $body
    };
}

server_test!(every_replay_ends_with_live, {
    let addr = serve(state_with("/bin/sh")).await;
    let mut c = connect(addr, "a");
    c.resize(80, 24);
    let frames = c.until(|f| is_text(f, "Live"));
    assert!(is_text(&frames[0], "Reset"));
});

// A shell asks the terminal questions as it starts and waits for the answers
// (fish gives up after ten seconds). The page only answers live output.
server_test!(a_new_sessions_startup_queries_are_live, {
    use std::os::unix::fs::PermissionsExt;
    let shell = scratch("query-shell");
    std::fs::write(&shell, "#!/bin/sh\nprintf '\\033[c'\nexec sleep 20\n").unwrap();
    std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o755)).unwrap();
    let addr = serve(state_with(shell.to_str().unwrap())).await;

    // What arrives before and after `Live` when the size is sent late, so the
    // shell has asked before the replay is taken.
    let attach = || {
        let mut c = connect(addr, "a");
        std::thread::sleep(Duration::from_millis(300));
        c.resize(80, 24);
        let mut live = false;
        let (mut before, mut after) = (Vec::new(), Vec::new());
        c.until(|f| {
            match f {
                Frame::Binary(b) if live => after.extend_from_slice(b),
                Frame::Binary(b) => before.extend_from_slice(b),
                f => live |= is_text(f, "Live"),
            }
            live && (contains(&before, b"\x1b[c") || contains(&after, b"\x1b[c"))
        });
        (contains(&before, b"\x1b[c"), contains(&after, b"\x1b[c"))
    };

    assert_eq!(attach(), (false, true), "first attach must answer");
    assert_eq!(attach(), (true, false), "a reload must not answer again");
    let _ = std::fs::remove_file(shell);
});

// Turning LAN access off must not leave a device on the network with a shell.
server_test!(turning_lan_access_off_disconnects_the_network, {
    use axum::extract::connect_info::MockConnectInfo;
    let state = state_with("/bin/sh");
    state.host.send_replace("0.0.0.0".to_string());
    let peer: SocketAddr = "192.168.1.9:50000".parse().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = crate::app(state.clone()).layer(MockConnectInfo(peer));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let mut c = ready(addr, "a");
    state.host.send_replace("127.0.0.1".to_string());
    c.until(|f| *f == Frame::Close);
});

server_test!(shell_exit_sends_exit_closes_and_drops_the_session, {
    let state = state_with("/bin/sh");
    let addr = serve(state.clone()).await;
    let mut c = ready(addr, "a");
    c.input(b"echo by''e; exit\n");
    let frames = c.until(|f| is_text(f, "Exit"));
    assert!(
        contains(&bytes(&frames), b"bye"),
        "output before Exit is lost"
    );
    assert_eq!(c.next(Duration::from_secs(5)), Some(Frame::Close));
    assert!(!state.sessions.read().await.contains_key("a"));
});

// The menu's "Close tab".
server_test!(a_close_message_ends_the_shell_and_the_session, {
    let state = state_with("/bin/sh");
    let addr = serve(state.clone()).await;
    let mut c = ready(addr, "a");
    c.input(b"trap '' INT; sleep 20\n");
    c.close_shell();
    c.until(|f| is_text(f, "Exit"));
    assert!(!state.sessions.read().await.contains_key("a"));
});

server_test!(exit_is_sent_while_a_background_job_holds_the_pty, {
    let addr = serve(state_with("/bin/sh")).await;
    let mut c = ready(addr, "a");
    c.input(b"sleep 20 & exit\n");
    c.until(|f| is_text(f, "Exit"));
});

server_test!(exited_shell_leaves_no_zombie, {
    let addr = serve(state_with("/bin/sh")).await;
    let mut c = ready(addr, "a");
    c.input(b"echo pid=$$= e''nd\n");
    let out = String::from_utf8_lossy(&c.until_output("= end")).into_owned();
    let pid: u32 = out
        .split("pid=")
        .filter_map(|s| s.split('=').next()?.parse().ok())
        .next()
        .expect("pid");
    c.input(b"exit\n");
    eventually("shell reaped", || {
        !std::path::Path::new(&format!("/proc/{pid}")).exists()
    })
    .await;
});

server_test!(a_closed_client_releases_its_output_side, {
    let state = state_with("/bin/sh");
    let addr = serve(state.clone()).await;
    let c = ready(addr, "a");
    let s = session(&state, "a").await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    drop(c);
    eventually("receiver and connection released", || {
        s.tx.receiver_count() == 0 && s.connections.load(std::sync::atomic::Ordering::SeqCst) == 0
    })
    .await;
});

server_test!(simultaneous_first_connects_share_one_shell, {
    let state = state_with("/bin/sh");
    let addr = serve(state.clone()).await;
    let gate = state.sessions.write().await;
    let mut a = connect(addr, "a");
    let mut b = connect(addr, "a");
    tokio::time::sleep(Duration::from_millis(200)).await;
    drop(gate);
    a.resize(80, 24);
    b.resize(80, 24);
    a.until(|f| is_text(f, "Live"));
    b.until(|f| is_text(f, "Live"));
    a.input(b"echo sha''red\n");
    b.until_output("shared");
});

fn idle(s: &Session, secs: u64) {
    s.mirror.lock().unwrap().last_output = Instant::now() - Duration::from_secs(secs);
}

server_test!(
    eviction_takes_the_least_recently_active_unconnected_session,
    {
        let state = state_with("/bin/sh");
        let addr = serve(state.clone()).await;
        let mut held = Vec::new();
        for i in 0..crate::session::MAX_CONCURRENT_SESSIONS {
            let mut c = connect(addr, &format!("s{i}"));
            c.resize(80, 24);
            c.until(|f| is_text(f, "Live"));
            // s3 and s7 are left with no connection.
            if i != 3 && i != 7 {
                held.push(c);
            }
        }
        let (s3, s7) = (session(&state, "s3").await, session(&state, "s7").await);
        eventually("disconnects", || {
            [&s3, &s7]
                .iter()
                .all(|s| s.connections.load(std::sync::atomic::Ordering::SeqCst) == 0)
        })
        .await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        idle(&s3, 10);
        idle(&s7, 1000);
        let s0 = session(&state, "s0").await;
        idle(&s0, 5000); // oldest, but connected

        let mut new = connect(addr, "new");
        new.resize(80, 24);
        new.until(|f| is_text(f, "Live"));
        let map = state.sessions.read().await;
        assert!(!map.contains_key("s7"), "least recently active goes first");
        assert!(map.contains_key("s3") && map.contains_key("s0") && map.contains_key("new"));
        assert_eq!(map.len(), crate::session::MAX_CONCURRENT_SESSIONS);
    }
);

server_test!(a_new_session_is_refused_when_all_are_connected, {
    let state = state_with("/bin/sh");
    let addr = serve(state.clone()).await;
    let mut held = Vec::new();
    for i in 0..crate::session::MAX_CONCURRENT_SESSIONS {
        let mut c = connect(addr, &format!("s{i}"));
        c.resize(80, 24);
        c.until(|f| is_text(f, "Live"));
        held.push(c);
    }
    let mut new = connect(addr, "new");
    let frames = new.until(|f| is_text(f, "Exit"));
    assert!(contains(&bytes(&frames), b"krust:"), "says why");
    let map = state.sessions.read().await;
    assert_eq!(map.len(), crate::session::MAX_CONCURRENT_SESSIONS);
    assert!(!map.contains_key("new"));
});

server_test!(eviction_never_submits_a_half_typed_line, {
    let state = state_with("/bin/sh");
    let addr = serve(state.clone()).await;
    let mark = scratch("halftyped");
    let mut victim = ready(addr, "victim");
    victim.input(format!("touch {}", mark.display()).as_bytes());
    victim.until_output("halftyped");
    drop(victim);
    let mut held = Vec::new();
    for i in 1..=crate::session::MAX_CONCURRENT_SESSIONS {
        let mut c = connect(addr, &format!("s{i}"));
        c.resize(80, 24);
        c.until(|f| is_text(f, "Live"));
        held.push(c);
    }
    assert!(!state.sessions.read().await.contains_key("victim"));
    tokio::time::sleep(Duration::from_secs(1)).await;
    let ran = mark.exists();
    let _ = std::fs::remove_file(&mark);
    assert!(!ran, "eviction ran the unsubmitted command");
});

server_test!(terminal_size_is_clamped, {
    let state = state_with("/bin/sh");
    let addr = serve(state.clone()).await;
    let mut c = ready(addr, "a");
    let s = session(&state, "a").await;
    for (ask, want) in [(0, 2), (60000, 1000)] {
        c.resize(ask, ask);
        eventually("clamped size", || {
            s.mirror.lock().unwrap().parser.screen().size() == (want, want)
        })
        .await;
    }
});

server_test!(a_stalled_pty_write_does_not_block_resize, {
    let state = state_with("/bin/sh");
    let addr = serve(state.clone()).await;
    let mut c = ready(addr, "a");
    let s = session(&state, "a").await;
    c.input(b"stty raw -echo; echo st''alled; sleep 6\n");
    c.until_output("stalled\n");
    c.input(&vec![b'x'; 512 * 1024]);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(s.input_pending(), "premise: the write must be stalled");
    c.resize(101, 31);
    let started = Instant::now();
    eventually("resize applied", || {
        s.mirror.lock().unwrap().parser.screen().size() == (31, 101)
    })
    .await;
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "resize waited for the write"
    );
});

server_test!(the_first_resize_is_applied_before_the_replay, {
    let state = state_with("/bin/sh");
    let addr = serve(state.clone()).await;
    let _a = ready(addr, "a");
    let s = session(&state, "a").await;
    let mut b = connect(addr, "a");
    std::thread::sleep(Duration::from_millis(100));
    b.resize(120, 30);
    b.until(|f| is_text(f, "Live"));
    assert_eq!(s.mirror.lock().unwrap().parser.screen().size(), (30, 120));
});

server_test!(a_client_that_sends_no_resize_still_gets_the_replay, {
    let addr = serve(state_with("/bin/sh")).await;
    let mut c = connect(addr, "a");
    c.until(|f| is_text(f, "Live"));
});

server_test!(replay_never_cuts_an_escape_sequence_or_character, {
    let addr = serve(state_with("/bin/sh")).await;
    let mut a = ready(addr, "a");
    a.input(b"printf 'A\\033[3'; sleep 2; printf '1mB \\342\\202'; sleep 2; printf '\\254C\\n'\n");
    for (wait, shown) in [(700, "AB"), (2000, "AB \u{20ac}C")] {
        tokio::time::sleep(Duration::from_millis(wait)).await;
        let mut b = connect(addr, "a");
        b.resize(80, 24);
        let mut data = bytes(&b.until(|f| is_text(f, "Live")));
        while !screen_of(&data).lines().any(|l| l.starts_with(shown)) {
            match b.next(Duration::from_secs(5)) {
                Some(Frame::Binary(more)) => data.extend(more),
                other => panic!("{other:?}; screen: {}", screen_of(&data)),
            }
        }
        let screen = screen_of(&data);
        assert!(!screen.lines().any(|l| l.starts_with("1mB")), "{screen}");
        assert!(!screen.contains('\u{fffd}'), "{screen}");
    }
});

server_test!(replay_keeps_focus_reporting_and_cursor_style, {
    let addr = serve(state_with("/bin/sh")).await;
    let mut a = ready(addr, "a");
    // Set both, then push them out of the retained log.
    a.input(
        b"printf '\\033[?1004h\\033[5 q'; head -c 700000 /dev/zero | tr '\\0' y; echo fl''ooded\n",
    );
    a.until_output("flooded\r\n");
    let mut b = connect(addr, "a");
    b.resize(80, 24);
    let data = bytes(&b.until(|f| is_text(f, "Live")));
    assert!(contains(&data, b"\x1b[?1004h"), "focus reporting lost");
    assert!(contains(&data, b"\x1b[5 q"), "cursor style lost");
});

server_test!(a_shell_that_cannot_start_is_reported, {
    let state = state_with("/nonexistent/shell");
    let addr = serve(state.clone()).await;
    let mut c = connect(addr, "a");
    let frames = c.until(|f| is_text(f, "Exit"));
    assert!(contains(&bytes(&frames), b"/nonexistent/shell"));
    assert!(state.sessions.read().await.is_empty());
});
