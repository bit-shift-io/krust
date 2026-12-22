// Application configuration for krust server.
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, serde::Deserialize)]
pub(crate) struct KrustConfig {
    /// Host address to bind to. Default: "127.0.0.1" (localhost only).
    /// Set to "0.0.0.0" to allow LAN access.
    #[serde(default = "default_host")]
    pub(crate) host: String,

    /// Port to listen on. Default: 3000.
    #[serde(default = "default_port")]
    pub(crate) port: u16,

    /// Origins besides krust's own that may open a shell and frame the page;
    /// see `is_origin_allowed`. Defaults include localhost and Grit UI.
    #[serde(default = "default_allowed_origins")]
    pub(crate) allowed_origins: Vec<String>,

    /// The file this was loaded from, where the LAN switch is saved.
    #[serde(skip)]
    pub(crate) path: Option<PathBuf>,
}

pub(crate) fn is_lan_host(host: &str) -> bool {
    !matches!(host, "127.0.0.1" | "localhost" | "::1")
}

/// Set `host` in the config file, keeping everything else in it. A file that
/// cannot be read as an object is left alone.
pub(crate) fn save_host(path: &Path, host: &str) -> std::io::Result<()> {
    // Writing through a symlink, not replacing it.
    let path = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let mut config: serde_json::Map<String, serde_json::Value> = match fs::read_to_string(&path) {
        Ok(content) => serde_json::from_str(&content)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Default::default(),
        Err(e) => return Err(e),
    };
    config.insert("host".to_string(), host.into());
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let temp = path.with_extension("json.tmp");
    fs::write(&temp, serde_json::to_string_pretty(&config)? + "\n")?;
    fs::rename(&temp, &path)
}

fn default_host() -> String {
    "127.0.0.1".to_string()
}

fn default_port() -> u16 {
    3000
}

fn default_allowed_origins() -> Vec<String> {
    vec![
        "http://localhost:3000".to_string(),
        "http://127.0.0.1:3000".to_string(),
        "http://localhost:5000".to_string(),
    ]
}

impl Default for KrustConfig {
    fn default() -> Self {
        Self {
            host: default_host(),
            port: default_port(),
            allowed_origins: default_allowed_origins(),
            path: None,
        }
    }
}

impl KrustConfig {
    /// Load configuration from the standard config file location.
    ///
    /// The file is the only source of `host` and `port`. It used to be
    /// overridden by `HOST`/`PORT`, but those are ordinary shell variables
    /// (`HOST` is set by default in zsh), so Grit's settings page would rewrite
    /// the file and krust would silently ignore it.
    pub(crate) fn load() -> Self {
        let Some(path) = Self::config_path() else {
            return Self::default();
        };
        let (mut config, warning) = Self::load_from(&path);
        if let Some(warning) = warning {
            eprintln!("krust: {warning}");
        }
        config.path = Some(path);
        config
    }

    /// Get the config file path.
    fn config_path() -> Option<PathBuf> {
        // $XDG_CONFIG_HOME/bitshift/krust/config.json
        if let Ok(xdg) = env::var("XDG_CONFIG_HOME") {
            let mut path = PathBuf::from(xdg);
            path.push("bitshift/krust/config.json");
            return Some(path);
        }
        // $HOME/.config/bitshift/krust/config.json
        if let Ok(home) = env::var("HOME") {
            let mut path = PathBuf::from(home);
            path.push(".config/bitshift/krust/config.json");
            return Some(path);
        }
        None
    }

    /// The config in `path`, or the defaults if there is no such file. A file
    /// that cannot be used also gives the defaults, with a warning saying why.
    fn load_from(path: &Path) -> (Self, Option<String>) {
        let problem = match fs::read_to_string(path) {
            Ok(content) => match serde_json::from_str(&content) {
                Ok(config) => return (config, None),
                Err(e) => e.to_string(),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (Self::default(), None),
            Err(e) => e.to_string(),
        };
        let warning = format!(
            "ignoring invalid config {}, using the defaults: {problem}",
            path.display()
        );
        (Self::default(), Some(warning))
    }

    /// Whether a WebSocket from a page at `origin`, asking for `host`, may
    /// open a shell.
    ///
    /// Always: the configured list, and this machine on the configured port.
    /// With LAN access on (`lan`) also the page krust itself served, i.e. an origin naming
    /// the same host and port as the request.
    pub(crate) fn is_origin_allowed(&self, origin: &str, host: Option<&str>, lan: bool) -> bool {
        if self.allowed_origins.iter().any(|o| o == origin) {
            return true;
        }
        let Some((scheme @ ("http" | "https"), authority)) = origin.split_once("://") else {
            return false;
        };
        let default_port = if scheme == "http" { 80 } else { 443 };
        let loopback = ["localhost", "127.0.0.1", "[::1]"].iter().any(|name| {
            authority == format!("{name}:{}", self.port)
                || (self.port == default_port && authority == *name)
        });
        loopback || (lan && host.is_some_and(|h| h.eq_ignore_ascii_case(authority)))
    }

    /// The `Content-Security-Policy` for the terminal page: only krust itself
    /// and the allowed origins (the Grit UI) may frame it.
    pub(crate) fn frame_ancestors(&self) -> String {
        let mut policy = "frame-ancestors 'self'".to_string();
        for origin in &self.allowed_origins {
            // Anything else could end the directive or the header.
            if origin
                .chars()
                .all(|c| c.is_ascii_graphic() && c != ';' && c != ',')
            {
                policy.push(' ');
                policy.push_str(origin);
            }
        }
        policy
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_defaults_are_correct() {
        let config = KrustConfig::default();
        assert_eq!(config.host, "127.0.0.1");
        assert_eq!(config.port, 3000);
        assert_eq!(
            config.allowed_origins,
            vec![
                "http://localhost:3000",
                "http://127.0.0.1:3000",
                "http://localhost:5000"
            ]
        );
    }

    fn temp_config(name: &str, content: &str) -> PathBuf {
        let path = env::temp_dir().join(format!("krust-config-{}-{name}", std::process::id()));
        fs::write(&path, content).unwrap();
        path
    }

    #[test]
    fn environment_does_not_override_the_config_file() {
        // `HOST` is set by default in zsh, so an environment override would make
        // Grit's settings page rewrite the file and have krust ignore it.
        let path = temp_config("env", r#"{"host":"127.0.0.2","port":4000}"#);
        env::set_var("HOST", "10.99.99.99");
        env::set_var("PORT", "59999");
        let (config, warning) = KrustConfig::load_from(&path);
        env::remove_var("HOST");
        env::remove_var("PORT");
        let _ = fs::remove_file(path);
        assert_eq!((config.host.as_str(), config.port), ("127.0.0.2", 4000));
        assert_eq!(warning, None);
    }

    #[test]
    fn an_invalid_config_file_is_reported() {
        let path = temp_config("bad", r#"{"port":"nope"}"#);
        let (config, warning) = KrustConfig::load_from(&path);
        let warning = warning.expect("a warning");
        assert_eq!(config.port, 3000);
        assert!(warning.contains(path.to_str().unwrap()), "{warning}");
        assert!(warning.contains("invalid type"), "{warning}");
        let _ = fs::remove_file(path);
    }

    #[test]
    fn a_missing_config_file_is_silent() {
        let (_, warning) = KrustConfig::load_from(Path::new("/nonexistent/krust.json"));
        assert_eq!(warning, None);
    }

    fn config(host: &str, port: u16) -> KrustConfig {
        KrustConfig {
            host: host.to_string(),
            port,
            ..KrustConfig::default()
        }
    }

    #[test]
    fn config_allows_explicit_host_and_port() {
        let config = KrustConfig {
            host: "127.0.0.1".to_string(),
            port: 8080,
            allowed_origins: vec!["https://example.com".to_string()],
            path: None,
        };
        assert!(config.is_origin_allowed("https://example.com", None, false));
        assert!(!config.is_origin_allowed("http://evil.com", Some("evil.com"), false));
    }

    #[test]
    fn loopback_origins_on_the_configured_port_are_always_allowed() {
        for host in ["127.0.0.1", "0.0.0.0"] {
            let c = config(host, 3996);
            for origin in [
                "http://localhost:3996",
                "http://127.0.0.1:3996",
                "http://[::1]:3996",
                "https://localhost:3996",
            ] {
                assert!(
                    c.is_origin_allowed(origin, None, is_lan_host(host)),
                    "{origin}"
                );
            }
            assert!(!c.is_origin_allowed("http://localhost:8080", None, is_lan_host(host)));
            assert!(!c.is_origin_allowed(
                "http://localhost.evil.com:3996",
                None,
                is_lan_host(host)
            ));
        }
        assert!(config("127.0.0.1", 80).is_origin_allowed("http://localhost", None, false));
    }

    #[test]
    fn a_lan_bind_needs_a_matching_host_or_a_listed_origin() {
        let c = config("0.0.0.0", 3996);
        let host = Some("192.168.1.9:3996");
        assert!(c.is_origin_allowed("http://192.168.1.9:3996", host, true));
        assert!(c.is_origin_allowed("http://Box.local", Some("box.local"), true));
        assert!(c.is_origin_allowed("http://localhost:5000", host, true));
        assert!(!c.is_origin_allowed("http://evil.example", host, true));
        assert!(!c.is_origin_allowed("http://192.168.1.9:8080", host, true));
        assert!(!c.is_origin_allowed("null", host, true));
        assert!(!c.is_origin_allowed("http://192.168.1.9:3996", None, true));
    }

    #[test]
    fn loopback_bind_does_not_trust_the_host_header() {
        // A DNS-rebound page sends matching Origin and Host.
        let c = KrustConfig::default();
        assert!(!c.is_origin_allowed("http://evil.example:3000", Some("evil.example:3000"), false));
    }

    #[test]
    fn only_self_and_allowed_origins_may_frame_the_page() {
        let c = KrustConfig {
            allowed_origins: vec![
                "http://localhost:5000".to_string(),
                "http://x; script-src *".to_string(),
            ],
            ..KrustConfig::default()
        };
        assert_eq!(
            c.frame_ancestors(),
            "frame-ancestors 'self' http://localhost:5000"
        );
    }
}
