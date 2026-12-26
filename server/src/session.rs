// Server PTY session management.
//
// Sessions own a `portable-pty` PTY (shell subprocess), a broadcast channel for
// live output, and an in-memory scrollback history. Each has three threads: one
// reads the PTY into the history and fans it out to connected WebSockets, one
// writes queued input to it, and one waits for the shell to exit.

use portable_pty::{Child, CommandBuilder, MasterPty, NativePtySystem, PtySize, PtySystem};
use std::{
    collections::HashMap,
    io::{Read, Write},
    panic::{catch_unwind, AssertUnwindSafe},
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        mpsc, Arc, Mutex, MutexGuard, PoisonError,
    },
    time::{Duration, Instant},
};
use tokio::sync::{broadcast, watch, RwLock};
use vt100::Parser;

use crate::history::{History, Splitter, StreamOffset, MAX_HISTORY_BYTES};
use crate::info::{Modes, SessionInfo};

/// PTY read chunk size, matching the frame size the client is sent so a burst
/// is drained in a few reads.
const PTY_READ_BUF: usize = 16 * 1024;
/// Maximum concurrent sessions before eviction.
pub(crate) const MAX_CONCURRENT_SESSIONS: usize = 32;
/// Bounds on the rows and columns a client may ask for.
const SIZE_RANGE: (u16, u16) = (2, 1000);
/// Most input queued for a shell that is not reading it.
const MAX_QUEUED_INPUT: usize = 8 * 1024 * 1024;

/// Lock a mutex, carrying on if another thread panicked while holding it. The
/// data behind these locks stays usable, and one panic must not take the
/// server's other requests with it.
pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The mirror parser plus the absolute stream offset it has consumed.
///
/// Both live under one lock: the PTY reader thread advances them together
/// (after the history append, before the broadcast), so a screen clone and
/// its `upto` can never disagree. Replay callers use `upto` to decide exactly
/// which log bytes a screen image already covers.
pub(crate) struct Mirror {
    pub(crate) parser: Parser<SessionInfo>,
    pub(crate) upto: StreamOffset,
    /// When the PTY last printed anything (spawn time until it does).
    pub(crate) last_output: Instant,
}

impl Mirror {
    pub(crate) fn new(rows: u16, cols: u16) -> Self {
        Self {
            parser: Parser::new_with_callbacks(rows, cols, 0, SessionInfo::default()),
            upto: 0,
            last_output: Instant::now(),
        }
    }

    /// Replace a parser that panicked, keeping what the session is called.
    fn rebuild(&mut self, rows: u16, cols: u16) {
        eprintln!("krust: the mirror parser panicked; its screen was reset");
        let info = std::mem::take(self.parser.callbacks_mut());
        self.parser = Parser::new_with_callbacks(rows, cols, 0, info);
    }

    pub(crate) fn process(&mut self, data: &[u8]) {
        let parsed = catch_unwind(AssertUnwindSafe(|| {
            let mut rest = data;
            // `ESC c` resets the modes tracked beside the parser too.
            while let Some(i) = rest.windows(2).position(|w| w == b"\x1bc") {
                let (head, tail) = rest.split_at(i + 2);
                self.parser.process(head);
                self.parser.callbacks_mut().modes = Modes::default();
                rest = tail;
            }
            self.parser.process(rest);
        }));
        if parsed.is_err() {
            let (rows, cols) = self.parser.screen().size();
            self.rebuild(rows, cols);
        }
    }

    pub(crate) fn set_size(&mut self, rows: u16, cols: u16) {
        if self.parser.screen().size() == (rows, cols) {
            return;
        }
        if catch_unwind(AssertUnwindSafe(|| {
            self.parser.screen_mut().set_size(rows, cols)
        }))
        .is_err()
        {
            self.rebuild(rows, cols);
        }
    }
}

pub(crate) struct Session {
    /// Tells a session apart from a later one with the same id.
    serial: u64,
    input: mpsc::Sender<Vec<u8>>,
    queued_input: Arc<AtomicUsize>,
    master: Mutex<Box<dyn MasterPty + Send>>,
    child: Arc<Mutex<Box<dyn Child + Send + Sync>>>,
    /// Live output frames, each tagged with the absolute stream offset it
    /// starts at so a consumer can detect a gap without counting bytes.
    pub(crate) tx: broadcast::Sender<(StreamOffset, Arc<Vec<u8>>)>,
    /// Retained output log for resync. A plain `std::sync::Mutex` because the
    /// critical section is a few microseconds of copying and is taken from
    /// both async and blocking contexts.
    pub(crate) history: Arc<Mutex<History>>,
    /// Mirror VT parser fed with every PTY byte. `replay_image` derives a
    /// screen-repainting stream from it, so resets never depend on a
    /// mid-stream log window.
    pub(crate) mirror: Arc<Mutex<Mirror>>,
    /// Becomes true once the shell has exited and its output is published.
    pub(crate) exited: watch::Receiver<bool>,
    pub(crate) connections: AtomicUsize,
    /// Set by the first client to be sent the output so far.
    pub(crate) replayed: AtomicBool,
    /// False once the shell has exited or its output can no longer be read.
    pub(crate) is_alive: Arc<AtomicBool>,
}

type Sessions = Arc<RwLock<HashMap<String, Arc<Session>>>>;

#[derive(Clone)]
pub(crate) struct AppState {
    pub(crate) sessions: Sessions,
    pub(crate) config: Arc<crate::config::KrustConfig>,
    /// The address being listened on; the LAN switch changes it while running.
    pub(crate) host: Arc<tokio::sync::watch::Sender<String>>,
    /// Program each new session runs.
    pub(crate) shell: Arc<str>,
}

impl AppState {
    pub(crate) fn is_lan(&self) -> bool {
        crate::config::is_lan_host(&self.host.borrow())
    }
}

pub(crate) fn default_shell() -> Arc<str> {
    std::env::var("SHELL")
        .unwrap_or_else(|_| "/bin/sh".to_string())
        .into()
}

/// Kill the shell (SIGHUP, then SIGKILL after a grace period) and reap it.
fn kill_and_wait(child: &Mutex<Box<dyn Child + Send + Sync>>) {
    let mut child = lock(child);
    // Signalling a reaped PID could hit an unrelated process.
    if let Ok(None) = child.try_wait() {
        let _ = child.kill();
        let _ = child.wait();
    }
}

/// A handle for writing to the PTY that does nothing when dropped.
/// `MasterPty::take_writer`'s sends a newline and EOF, which would run
/// whatever half-typed line the shell was holding.
#[cfg(unix)]
fn pty_writer(master: &dyn MasterPty) -> Result<Box<dyn Write + Send>, String> {
    use std::os::fd::BorrowedFd;
    let fd = master.as_raw_fd().ok_or("the PTY has no file descriptor")?;
    // SAFETY: `master` owns `fd` and outlives this borrow.
    let fd = unsafe { BorrowedFd::borrow_raw(fd) }
        .try_clone_to_owned()
        .map_err(|e| e.to_string())?;
    Ok(Box::new(std::fs::File::from(fd)))
}

#[cfg(not(unix))]
fn pty_writer(master: &dyn MasterPty) -> Result<Box<dyn Write + Send>, String> {
    master.take_writer().map_err(|e| e.to_string())
}

fn thread(f: impl FnOnce() + Send + 'static) -> Result<(), String> {
    std::thread::Builder::new()
        .spawn(f)
        .map(drop)
        .map_err(|e| e.to_string())
}

/// Clears `is_alive` however the reader thread ends.
struct ReaderGuard {
    is_alive: Arc<AtomicBool>,
    child: Arc<Mutex<Box<dyn Child + Send + Sync>>>,
}

impl Drop for ReaderGuard {
    fn drop(&mut self) {
        self.is_alive.store(false, Ordering::SeqCst);
        // Nothing would ever show the shell's output again.
        if std::thread::panicking() {
            kill_and_wait(&self.child);
        }
    }
}

impl Session {
    /// Start a shell. Blocks, so call from a blocking context.
    fn spawn(
        sessions: Sessions,
        id: String,
        shell: &str,
        start_dir: Option<&str>,
    ) -> Result<Arc<Session>, String> {
        static SERIAL: AtomicU64 = AtomicU64::new(0);
        let serial = SERIAL.fetch_add(1, Ordering::Relaxed);

        // The client's first Resize re-sizes both the PTY and the mirror.
        let pair = NativePtySystem::default()
            .openpty(PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| format!("could not create a PTY: {e}"))?;
        let mut reader = pair.master.try_clone_reader().map_err(|e| e.to_string())?;
        let mut writer = pty_writer(&*pair.master)?;

        let mut cmd = CommandBuilder::new(shell);
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        // Keep what tests type out of the developer's shell history.
        #[cfg(test)]
        cmd.env("HISTFILE", "/dev/null");
        if let Some(dir) = start_dir {
            cmd.cwd(dir);
        }
        let child = pair
            .slave
            .spawn_command(cmd)
            .map_err(|e| format!("could not start {shell}: {e}"))?;
        let child = Arc::new(Mutex::new(child));
        // Only the shell may hold the slave side, or the reader never sees EOF.
        drop(pair.slave);

        let (input, input_rx) = mpsc::channel::<Vec<u8>>();
        let queued_input = Arc::new(AtomicUsize::new(0));
        let (tx, _) = broadcast::channel::<(StreamOffset, Arc<Vec<u8>>)>(512);
        let history = Arc::new(Mutex::new(History::new(MAX_HISTORY_BYTES)));
        let mirror = Arc::new(Mutex::new(Mirror::new(24, 80)));
        let (exited_tx, exited) = watch::channel(false);
        let is_alive = Arc::new(AtomicBool::new(true));

        let session = Arc::new(Session {
            serial,
            input,
            queued_input: queued_input.clone(),
            master: Mutex::new(pair.master),
            child: child.clone(),
            tx: tx.clone(),
            history: history.clone(),
            mirror: mirror.clone(),
            exited: exited.clone(),
            connections: AtomicUsize::new(0),
            replayed: AtomicBool::new(false),
            is_alive: is_alive.clone(),
        });

        // Input. Its own thread, because a shell that is not reading blocks
        // the write, and resizes must still get through.
        thread(move || {
            for bytes in input_rx {
                let written = writer.write_all(&bytes).and_then(|()| writer.flush());
                queued_input.fetch_sub(bytes.len(), Ordering::SeqCst);
                if written.is_err() {
                    break;
                }
            }
        })?;

        // Output. The log is updated before the mirror, so `mirror.upto` never
        // passes the log's end, and both before the broadcast.
        let guard = ReaderGuard {
            is_alive: is_alive.clone(),
            child: child.clone(),
        };
        thread(move || {
            let _guard = guard;
            let mut splitter = Splitter::default();
            let mut offset: StreamOffset = 0;
            let mut publish = |data: Vec<u8>| {
                lock(&history).push(&data);
                let start = offset;
                offset += data.len() as StreamOffset;
                {
                    let mut m = lock(&mirror);
                    m.process(&data);
                    m.upto = offset;
                    m.last_output = Instant::now();
                }
                // Lagging receivers resync from the log.
                let _ = tx.send((start, Arc::new(data)));
            };
            let mut buffer = [0u8; PTY_READ_BUF];
            loop {
                let n = match reader.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                };
                // A background job can keep the PTY open after the shell.
                if *exited.borrow() {
                    return;
                }
                if let Some(data) = splitter.push(&buffer[..n]) {
                    publish(data);
                }
            }
            if let Some(data) = splitter.flush() {
                publish(data);
            }
        })?;

        // Exit: reap the shell, drop the session, then tell the clients.
        thread(move || {
            loop {
                // Unlocked while sleeping, or `end` could never get in to
                // kill the shell.
                let running = matches!(lock(&child).try_wait(), Ok(None));
                if !running {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            // Give the reader a moment to publish the last output.
            for _ in 0..40 {
                if !is_alive.load(Ordering::SeqCst) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            is_alive.store(false, Ordering::SeqCst);
            {
                let mut sessions = sessions.blocking_write();
                if sessions.get(&id).is_some_and(|s| s.serial == serial) {
                    sessions.remove(&id);
                }
            }
            let _ = exited_tx.send(true);
        })?;

        Ok(session)
    }

    /// Queue bytes for the shell, in order, without waiting for it to read.
    pub(crate) fn send_input(&self, bytes: Vec<u8>) {
        let queued = self.queued_input.load(Ordering::SeqCst);
        if queued > 0 && queued + bytes.len() > MAX_QUEUED_INPUT {
            eprintln!("krust: the shell is not reading; dropping input");
            return;
        }
        self.queued_input.fetch_add(bytes.len(), Ordering::SeqCst);
        let _ = self.input.send(bytes);
    }

    /// Whether input is still waiting for the shell to read it.
    #[cfg(test)]
    pub(crate) fn input_pending(&self) -> bool {
        self.queued_input.load(Ordering::SeqCst) > 0
    }

    /// Resize the PTY and the mirror to a size clamped to [`SIZE_RANGE`].
    pub(crate) fn resize(&self, cols: u16, rows: u16, pixel_width: u16, pixel_height: u16) {
        let (cols, rows) = (
            cols.clamp(SIZE_RANGE.0, SIZE_RANGE.1),
            rows.clamp(SIZE_RANGE.0, SIZE_RANGE.1),
        );
        // Mirror first: the shell redraws as soon as the PTY changes.
        lock(&self.mirror).set_size(rows, cols);
        let _ = lock(&self.master).resize(PtySize {
            rows,
            cols,
            pixel_width,
            pixel_height,
        });
    }

    /// Kill and reap the shell on a thread of its own.
    pub(crate) fn end(&self) {
        let child = self.child.clone();
        let _ = thread(move || kill_and_wait(&child));
    }
}

/// A session with one connection counted against it until dropped.
pub(crate) struct Attached(Arc<Session>);

impl Attached {
    fn new(session: &Arc<Session>) -> Self {
        session.connections.fetch_add(1, Ordering::SeqCst);
        Self(session.clone())
    }
}

impl std::ops::Deref for Attached {
    type Target = Session;

    fn deref(&self) -> &Session {
        &self.0
    }
}

impl Drop for Attached {
    fn drop(&mut self) {
        self.0.connections.fetch_sub(1, Ordering::SeqCst);
    }
}

fn alive(session: &Session) -> bool {
    session.is_alive.load(Ordering::SeqCst)
}

/// Attach to the session called `session_id`, starting it if need be. At the
/// session cap, the least recently active session with no connection makes way.
pub(crate) async fn attach(
    state: &AppState,
    session_id: &str,
    start_dir: Option<&str>,
) -> Result<Attached, String> {
    if let Some(session) = state.sessions.read().await.get(session_id) {
        if alive(session) {
            return Ok(Attached::new(session));
        }
    }

    // Held across the spawn, so simultaneous first connects share one shell.
    let mut sessions = state.sessions.write().await;
    match sessions.get(session_id) {
        Some(session) if alive(session) => return Ok(Attached::new(session)),
        _ => {}
    }
    sessions.retain(|_, s| {
        if !alive(s) {
            s.end();
        }
        alive(s)
    });

    let victim = if sessions.len() >= MAX_CONCURRENT_SESSIONS {
        let idle = sessions
            .iter()
            .filter(|(_, s)| s.connections.load(Ordering::SeqCst) == 0)
            .min_by_key(|(_, s)| lock(&s.mirror).last_output);
        match idle {
            Some((id, _)) => Some(id.clone()),
            None => {
                return Err(format!(
                    "all {MAX_CONCURRENT_SESSIONS} terminals are in use; close one and try again"
                ))
            }
        }
    } else {
        None
    };

    let session = {
        let map = state.sessions.clone();
        let id = session_id.to_string();
        let shell = state.shell.clone();
        let dir = start_dir.map(str::to_string);
        tokio::task::spawn_blocking(move || Session::spawn(map, id, &shell, dir.as_deref()))
            .await
            .map_err(|e| e.to_string())??
    };
    if let Some(old) = victim.and_then(|id| sessions.remove(&id)) {
        old.end();
    }
    let attached = Attached::new(&session);
    sessions.insert(session_id.to_string(), session);
    Ok(attached)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PANIC: &[u8] = b"\x1b]krust-test-panic\x07";

    #[test]
    fn a_parser_panic_resets_the_mirror_and_keeps_its_name() {
        let mut m = Mirror::new(24, 80);
        m.process(b"\x1b]2;name\x07before");
        m.process(PANIC);
        m.process(b"after");
        assert_eq!(m.parser.screen().contents(), "after");
        assert_eq!(m.parser.screen().size(), (24, 80));
        assert_eq!(m.parser.callbacks().name(), "name");
    }

    #[test]
    fn a_poisoned_lock_is_recovered() {
        let m = Arc::new(Mutex::new(1));
        let held = m.clone();
        let _ = std::thread::spawn(move || {
            let _guard = held.lock().unwrap();
            panic!("poison");
        })
        .join();
        assert_eq!(*lock(&m), 1);
    }

    #[test]
    fn a_full_reset_forgets_focus_reporting_and_cursor_style() {
        let mut m = Mirror::new(24, 80);
        m.process(b"\x1b[?1004h\x1b[5 q");
        assert_eq!(
            m.parser.callbacks().modes,
            Modes {
                focus_reporting: true,
                cursor_style: 5
            }
        );
        m.process(b"\x1bcx");
        assert_eq!(m.parser.callbacks().modes, Modes::default());
        m.process(b"\x1b[?2004;1004h\x1b[3 q\x1b[?1004l");
        assert_eq!(
            m.parser.callbacks().modes,
            Modes {
                focus_reporting: false,
                cursor_style: 3
            }
        );
    }
}
