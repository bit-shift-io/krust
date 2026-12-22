// krust — Rust/WASM terminal server.
//
// Axum server that spawns a `portable-pty` PTY per session and streams raw
// bytes to WASM clients over the WebSocket protocol in `handlers::`.
//
// Module layout:
// - `session.rs` — PTY session management (spawn, history, broadcast, mirror parser)
// - `replay.rs` — synthesizes a screen-repainting ANSI stream from the mirror
// - `handlers.rs` — HTTP/WS handler layer (router endpoints live in `main()`)

mod config;
mod handlers;
mod history;
mod info;
mod lan;
mod replay;
mod session;
#[cfg(test)]
mod ws_tests;

use std::net::SocketAddr;

use axum::{routing::get, Router};
use tower_http::cors::CorsLayer;

#[tokio::main]
async fn main() {
    use std::{collections::HashMap, sync::Arc};
    use tokio::sync::RwLock;

    let config = config::KrustConfig::load();

    let state = session::AppState {
        sessions: Arc::new(RwLock::new(HashMap::new())),
        host: Arc::new(tokio::sync::watch::Sender::new(config.host.clone())),
        config: Arc::new(config),
        shell: session::default_shell(),
    };

    serve(state).await;
}

/// Serve on the current host, moving the listener when the LAN switch changes
/// it. Connections already accepted, and so the terminals, carry on.
async fn serve(state: session::AppState) {
    let mut hosts = state.host.subscribe();
    let mut working: Option<String> = None;
    loop {
        let host = hosts.borrow_and_update().clone();
        let addr = format!("{host}:{}", state.config.port);
        let listener = match tokio::net::TcpListener::bind(&addr).await {
            Ok(listener) => listener,
            Err(e) => {
                eprintln!("krust: cannot listen on {addr}: {e}");
                // Go back to the address that worked, if there was one.
                match working.take() {
                    Some(previous) => state.host.send_replace(previous),
                    None => std::process::exit(1),
                };
                continue;
            }
        };
        println!("Web terminal listening on http://{addr}/");
        working = Some(host);
        let service = app(state.clone()).into_make_service_with_connect_info::<SocketAddr>();
        tokio::select! {
            served = axum::serve(listener, service) => return served.unwrap(),
            _ = hosts.changed() => {}
        }
    }
}

fn app(state: session::AppState) -> Router {
    Router::new()
        .route("/", get(handlers::index))
        .route("/ws", get(handlers::ws_handler))
        .route("/pkg/terminal_client_bg.wasm", get(handlers::pkg_wasm))
        .route("/krust_runtime.js", get(handlers::runtime_js))
        .route("/js/:name", get(handlers::script))
        .layer(CorsLayer::permissive())
        // Added after the CORS layer, so other websites cannot read it.
        .route("/sessions", get(handlers::list_sessions))
        .route("/lan", get(lan::get).post(lan::set))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            lan::guard,
        ))
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::Ordering;
    use tower::util::ServiceExt;

    use crate::handlers::{ClientMessage, ResyncStreak, MAX_CONSECUTIVE_RESYNCS};
    use crate::session::AppState;

    #[test]
    fn parses_input_message() {
        let msg: ClientMessage =
            serde_json::from_value(json!({"type": "Input", "data": "\x03"})).unwrap();
        match msg {
            ClientMessage::Input { data } => assert_eq!(data, "\x03"),
            _ => panic!("expected Input message"),
        }
    }

    #[test]
    fn parses_resize_message() {
        let msg: ClientMessage = serde_json::from_value(json!({
            "type": "Resize",
            "cols": 100,
            "rows": 30,
            "pixel_width": 800,
            "pixel_height": 600
        }))
        .unwrap();
        match msg {
            ClientMessage::Resize {
                cols,
                rows,
                pixel_width,
                pixel_height,
            } => {
                assert_eq!(cols, 100);
                assert_eq!(rows, 30);
                assert_eq!(pixel_width, 800);
                assert_eq!(pixel_height, 600);
            }
            _ => panic!("expected Resize message"),
        }
    }

    #[test]
    fn rejects_unknown_message_type() {
        let result: Result<ClientMessage, _> =
            serde_json::from_value(json!({"type": "Nope", "data": "x"}));
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn the_page_has_cors_headers_and_limits_who_may_frame_it() {
        let response = app(test_state("127.0.0.1"))
            .oneshot(
                axum::http::Request::builder()
                    .uri("/")
                    .header("origin", "http://localhost:5000")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), axum::http::StatusCode::OK);
        assert!(
            response
                .headers()
                .get("access-control-allow-origin")
                .is_some(),
            "krust must emit CORS headers (cross-origin fetch from Grit web UI)"
        );
        assert_eq!(
            response.headers()["content-security-policy"],
            "frame-ancestors 'self' http://localhost:3000 http://127.0.0.1:3000 \
             http://localhost:5000"
        );
    }

    async fn get(path: &str) -> (axum::http::response::Parts, String) {
        let request = axum::http::Request::builder()
            .uri(path)
            .body(axum::body::Body::empty())
            .unwrap();
        let response = app(test_state("127.0.0.1")).oneshot(request).await.unwrap();
        let (parts, body) = response.into_parts();
        let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
        (parts, String::from_utf8(bytes.to_vec()).unwrap_or_default())
    }

    /// The quoted string following each `marker` in `text`.
    fn quoted_after<'a>(text: &'a str, marker: &'a str) -> impl Iterator<Item = &'a str> {
        text.split(marker)
            .skip(1)
            .filter_map(|rest| rest.split(['"', '\'']).next())
    }

    #[tokio::test]
    async fn every_script_the_page_loads_is_served() {
        let (_, page) = get("/").await;
        let mut wanted: Vec<String> = quoted_after(&page, "src=\"").map(str::to_string).collect();
        assert!(wanted.iter().any(|p| p == "/js/main.js"), "{wanted:?}");

        let mut seen = std::collections::BTreeSet::new();
        while let Some(path) = wanted.pop() {
            if !seen.insert(path.clone()) {
                continue;
            }
            let (parts, body) = get(&path).await;
            assert_eq!(parts.status, axum::http::StatusCode::OK, "{path}");
            assert!(
                parts.headers["content-type"]
                    .to_str()
                    .unwrap()
                    .starts_with("text/javascript"),
                "{path}"
            );
            assert_eq!(parts.headers["cache-control"], "no-store", "{path}");
            // Imports are relative to `/js/`.
            for marker in ["from './", "import './"] {
                wanted.extend(quoted_after(&body, marker).map(|name| format!("/js/{name}")));
            }
        }

        // A file added to the folder must be routed too.
        let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/../client/res/js");
        for entry in std::fs::read_dir(folder).unwrap() {
            let name = entry.unwrap().file_name().into_string().unwrap();
            assert!(
                seen.contains(&format!("/js/{name}")),
                "{name} is not loaded"
            );
        }

        let (parts, _) = get("/js/nope.js").await;
        assert_eq!(parts.status, axum::http::StatusCode::NOT_FOUND);
    }

    #[test]
    fn resync_streak_tolerates_a_brief_stall() {
        let mut streak = ResyncStreak::default();
        for _ in 0..MAX_CONSECUTIVE_RESYNCS {
            // `resync` gates the force decision *before* recording the
            // attempt, so the first MAX stalls are served tails.
            assert!(
                !streak.should_force(),
                "a short stall must still be served a tail"
            );
            streak.attempt();
        }
    }

    #[test]
    fn resync_streak_cuts_loose_a_client_that_never_catches_up() {
        let mut streak = ResyncStreak::default();
        for _ in 0..MAX_CONSECUTIVE_RESYNCS {
            streak.attempt();
        }
        assert!(
            streak.should_force(),
            "a client that never catches up must be restarted, not fed more tails"
        );
    }

    #[test]
    fn resync_streak_starts_over_after_a_clean_send() {
        let mut streak = ResyncStreak::default();
        for _ in 0..MAX_CONSECUTIVE_RESYNCS {
            streak.attempt();
        }
        streak.kept_up();
        // A client that caught up gets the full escalaton budget again.
        streak.attempt();
        assert!(!streak.should_force());
    }

    fn test_state(host: &str) -> AppState {
        AppState {
            sessions: Default::default(),
            config: std::sync::Arc::new(config::KrustConfig {
                host: host.to_string(),
                ..config::KrustConfig::default()
            }),
            host: std::sync::Arc::new(tokio::sync::watch::Sender::new(host.to_string())),
            shell: "/bin/sh".into(),
        }
    }

    async fn get_sessions(
        state: &AppState,
        headers: &[(&str, &str)],
    ) -> (axum::http::response::Parts, Vec<serde_json::Value>) {
        let mut request = axum::http::Request::builder().uri("/sessions");
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let response = app(state.clone())
            .oneshot(request.body(axum::body::Body::empty()).unwrap())
            .await
            .unwrap();
        let (parts, body) = response.into_parts();
        let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
        (parts, serde_json::from_slice(&bytes).unwrap_or_default())
    }

    /// Spawn a session and wait for its shell to stop printing, so a test can
    /// set `last_output` without the shell overwriting it.
    async fn quiet_session(state: &AppState, id: &str) -> session::Attached {
        let s = session::attach(state, id, None).await.unwrap();
        let started = std::time::Instant::now();
        while started.elapsed() < std::time::Duration::from_secs(10) {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            let m = s.mirror.lock().unwrap();
            if m.upto > 0 && m.last_output.elapsed() > std::time::Duration::from_millis(500) {
                break;
            }
        }
        s
    }

    /// End the test shells.
    async fn end_shells(sessions: &[&session::Session]) {
        for s in sessions {
            s.send_input(b"exit\n".to_vec());
        }
    }

    fn set_idle(s: &session::Session, secs: u64) {
        s.mirror.lock().unwrap().last_output =
            std::time::Instant::now() - std::time::Duration::from_secs(secs);
    }

    fn ids(list: &[serde_json::Value]) -> Vec<&str> {
        list.iter().map(|s| s["id"].as_str().unwrap()).collect()
    }

    const LOCAL: (&str, &str) = ("host", "localhost:3999");

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn sessions_are_listed_most_recent_first() {
        let state = test_state("127.0.0.1");
        let old = quiet_session(&state, "aaaa").await;
        let new = quiet_session(&state, "bbbb").await;
        set_idle(&old, 60);
        set_idle(&new, 5);

        let (_, list) = get_sessions(&state, &[LOCAL]).await;
        end_shells(&[&old, &new]).await;

        assert_eq!(ids(&list), ["bbbb", "aaaa"]);
        assert!(list[0]["idle_secs"].as_u64().unwrap() >= 5);
        assert!(list[0]["title"].is_string());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn exited_sessions_are_not_listed() {
        let state = test_state("127.0.0.1");
        let gone = quiet_session(&state, "gone").await;
        gone.is_alive.store(false, Ordering::SeqCst);

        let (parts, list) = get_sessions(&state, &[LOCAL]).await;
        end_shells(&[&gone]).await;

        assert_eq!(parts.status, axum::http::StatusCode::OK);
        assert!(list.is_empty());
    }

    #[tokio::test]
    async fn sessions_has_no_cors_headers() {
        let state = test_state("127.0.0.1");
        let (parts, _) = get_sessions(&state, &[LOCAL, ("origin", "http://evil.example")]).await;
        assert_eq!(parts.status, axum::http::StatusCode::OK);
        assert!(!parts.headers.contains_key("access-control-allow-origin"));
    }

    #[tokio::test]
    async fn sessions_rejects_a_foreign_host_on_loopback() {
        let state = test_state("127.0.0.1");
        for host in ["evil.example", "localhost.evil.example:3999"] {
            let (parts, _) = get_sessions(&state, &[("host", host)]).await;
            assert_eq!(parts.status, axum::http::StatusCode::FORBIDDEN, "{host}");
        }
        let (parts, _) = get_sessions(&state, &[]).await;
        assert_eq!(parts.status, axum::http::StatusCode::FORBIDDEN, "no Host");
        for host in ["localhost", "127.0.0.1:3999", "[::1]:3999", "[::1]"] {
            let (parts, _) = get_sessions(&state, &[("host", host)]).await;
            assert_eq!(parts.status, axum::http::StatusCode::OK, "{host}");
        }
    }

    #[tokio::test]
    async fn sessions_accepts_any_host_on_lan() {
        let state = test_state("0.0.0.0");
        let (parts, _) = get_sessions(&state, &[("host", "192.168.1.9:3000")]).await;
        assert_eq!(parts.status, axum::http::StatusCode::OK);
    }
}
