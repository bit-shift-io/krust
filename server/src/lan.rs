// The LAN access switch behind the session menu. Only a page krust served to
// a browser on this machine may see or change it: it decides who on the
// network gets a shell.

use std::net::SocketAddr;

use axum::extract::{ConnectInfo, Request, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Json;

use crate::config::{is_lan_host, save_host};
use crate::info::is_loopback_host;
use crate::session::AppState;

const LAN_HOST: &str = "0.0.0.0";
const LOCAL_HOST: &str = "127.0.0.1";

pub(crate) type Peer = Option<ConnectInfo<SocketAddr>>;

/// Whether the connection is known to come from another machine.
pub(crate) fn is_remote(peer: &Peer) -> bool {
    peer.is_some_and(|ConnectInfo(a)| !a.ip().to_canonical().is_loopback())
}

/// Turn away other machines while LAN access is off. Closing the listener does
/// not end the connections it had already accepted.
pub(crate) async fn guard(
    State(state): State<AppState>,
    peer: Peer,
    request: Request,
    next: Next,
) -> Response {
    if is_remote(&peer) && !state.is_lan() {
        return StatusCode::FORBIDDEN.into_response();
    }
    next.run(request).await
}

/// A request from this machine naming it by a loopback name, which a page
/// rebound to it by DNS cannot.
fn is_local(peer: &Peer, headers: &HeaderMap) -> bool {
    peer.is_some()
        && !is_remote(peer)
        && headers
            .get(header::HOST)
            .and_then(|v| v.to_str().ok())
            .is_some_and(is_loopback_host)
}

fn current(state: &AppState) -> Response {
    let body = serde_json::json!({ "lan": state.is_lan() });
    ([(header::CACHE_CONTROL, "no-store")], Json(body)).into_response()
}

pub(crate) async fn get(State(state): State<AppState>, peer: Peer, headers: HeaderMap) -> Response {
    if !is_local(&peer, &headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    current(&state)
}

pub(crate) async fn set(
    State(state): State<AppState>,
    peer: Peer,
    headers: HeaderMap,
    body: String,
) -> Response {
    // Browsers send `Origin` with every POST, so another website is told apart
    // here, as is the embedding UI, which has its own setting.
    let ours = headers
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .zip(headers.get(header::HOST).and_then(|v| v.to_str().ok()))
        .is_some_and(|(origin, host)| origin == format!("http://{host}"));
    if !is_local(&peer, &headers) || !ours {
        return StatusCode::FORBIDDEN.into_response();
    }
    let host = match body.as_str() {
        "true" => LAN_HOST,
        "false" => LOCAL_HOST,
        _ => return StatusCode::BAD_REQUEST.into_response(),
    };
    if is_lan_host(host) != state.is_lan() {
        if let Some(path) = &state.config.path {
            if let Err(e) = save_host(path, host) {
                eprintln!("krust: cannot save {}: {e}", path.display());
                return (StatusCode::INTERNAL_SERVER_ERROR, "cannot save the config")
                    .into_response();
            }
        }
        state.host.send_replace(host.to_string());
    }
    current(&state)
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;

    use axum::body::Body;
    use axum::extract::ConnectInfo;
    use axum::http::{Request, StatusCode};
    use tower::util::ServiceExt;

    use crate::session::AppState;

    const HERE: &str = "127.0.0.1:50000";
    const THERE: &str = "192.168.1.9:50000";

    /// A state on `host` whose config is a file holding `content`.
    fn state(name: &str, host: &str, content: &str) -> (AppState, std::path::PathBuf) {
        let path = std::env::temp_dir().join(format!("krust-lan-{}-{name}", std::process::id()));
        std::fs::write(&path, content).unwrap();
        let mut state = crate::ws_tests::state_with("/bin/sh");
        let config = std::sync::Arc::make_mut(&mut state.config);
        config.path = Some(path.clone());
        state.host.send_replace(host.to_string());
        (state, path)
    }

    async fn send(
        state: &AppState,
        method: &str,
        uri: &str,
        peer: &str,
        headers: &[(&str, &str)],
        body: &str,
    ) -> (StatusCode, String) {
        let mut request = Request::builder().method(method).uri(uri);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let mut request = request.body(Body::from(body.to_string())).unwrap();
        let peer: SocketAddr = peer.parse().unwrap();
        request.extensions_mut().insert(ConnectInfo(peer));
        let response = crate::app(state.clone()).oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }

    const OWN: [(&str, &str); 2] = [
        ("host", "localhost:3000"),
        ("origin", "http://localhost:3000"),
    ];

    #[tokio::test]
    async fn this_machine_switches_lan_access_and_it_is_saved() {
        let (state, path) = state("save", "127.0.0.1", r#"{"port":3000,"extra":[1]}"#);
        let (status, body) = send(&state, "GET", "/lan", HERE, &OWN, "").await;
        assert_eq!(
            (status, body.as_str()),
            (StatusCode::OK, r#"{"lan":false}"#)
        );

        for (want, host) in [("true", "0.0.0.0"), ("false", "127.0.0.1")] {
            let (status, body) = send(&state, "POST", "/lan", HERE, &OWN, want).await;
            assert_eq!(
                (status, body),
                (StatusCode::OK, format!(r#"{{"lan":{want}}}"#))
            );
            assert_eq!(*state.host.borrow(), host);
            let saved: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            assert_eq!(
                saved,
                serde_json::json!({"host": host, "port": 3000, "extra": [1]})
            );
        }
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn nothing_but_a_local_page_of_ours_can_switch_it() {
        let (state, path) = state("refuse", "0.0.0.0", "{}");
        let lan_page = [
            ("host", "192.168.1.2:3000"),
            ("origin", "http://192.168.1.2:3000"),
        ];
        let other_site = [
            ("host", "localhost:3000"),
            ("origin", "http://evil.example"),
        ];
        let grit = [
            ("host", "localhost:3000"),
            ("origin", "http://localhost:5000"),
        ];
        let rebound = [
            ("host", "evil.example:3000"),
            ("origin", "http://evil.example:3000"),
        ];
        let no_origin = [("host", "localhost:3000")];
        for (peer, headers) in [
            (THERE, &OWN[..]),
            (THERE, &lan_page[..]),
            (HERE, &other_site[..]),
            (HERE, &grit[..]),
            (HERE, &rebound[..]),
            (HERE, &no_origin[..]),
        ] {
            let (status, _) = send(&state, "POST", "/lan", peer, headers, "false").await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{peer} {headers:?}");
        }
        let (status, _) = send(&state, "GET", "/lan", THERE, &lan_page, "").await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(*state.host.borrow(), "0.0.0.0");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{}");
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn an_unreadable_config_is_left_alone() {
        let (state, path) = state("broken", "127.0.0.1", "{ broken");
        let (status, _) = send(&state, "POST", "/lan", HERE, &OWN, "true").await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(*state.host.borrow(), "127.0.0.1");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{ broken");
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn the_network_is_turned_away_once_lan_access_is_off() {
        let (state, path) = state("away", "0.0.0.0", "{}");
        let status = |peer| {
            let state = state.clone();
            async move { send(&state, "GET", "/", peer, &[], "").await.0 }
        };
        assert_eq!(status(THERE).await, StatusCode::OK);
        state.host.send_replace("127.0.0.1".to_string());
        assert_eq!(status(THERE).await, StatusCode::FORBIDDEN);
        assert_eq!(status(HERE).await, StatusCode::OK);
        let _ = std::fs::remove_file(path);
    }
}
