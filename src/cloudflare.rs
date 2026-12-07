use std::io;
use std::net::IpAddr;
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use uuid::Uuid;

use crate::mcp::MODERN_MCP_PROTOCOL_VERSION;
use crate::state::{SharedState, load_app_config};
use crate::tunnel::{TunnelStatus, TunnelTask};

const STARTUP_TIMEOUT: Duration = Duration::from_secs(40);
const PROBE_INTERVAL: Duration = Duration::from_secs(5);
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
const PROBE_METHOD: &str = "server/discover";
const PROBE_ID: &str = "catdesk-tunnel-probe";
pub(crate) const PROBE_HEADER: &str = "x-catdesk-tunnel-proof";

/// Accept a DNS hostname or its HTTPS origin, not a path, port or IP address.
pub(crate) fn normalize_hostname(input: &str) -> Result<String, String> {
    let input = input.trim();
    let hostname = match input.split_once("://") {
        Some((scheme, host)) if scheme.eq_ignore_ascii_case("https") => host,
        Some(_) => return Err("Enter a hostname or HTTPS origin".into()),
        None => input,
    };
    let hostname = hostname.strip_suffix('/').unwrap_or(hostname);
    if hostname.is_empty()
        || hostname.contains(['/', '\\', ':', '@', '?', '#', '%'])
        || hostname.chars().any(char::is_whitespace)
    {
        return Err("Enter a Cloudflare hostname without a path or port".into());
    }
    let url = reqwest::Url::parse(&format!("https://{hostname}"))
        .map_err(|_| "Invalid Cloudflare hostname")?;
    let host = url.host_str().ok_or("Invalid Cloudflare hostname")?;
    if !host.contains('.')
        || host.parse::<IpAddr>().is_ok()
        || host.len() > 253
        || !host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
    {
        return Err("Enter a Cloudflare DNS hostname".into());
    }
    Ok(host.to_string())
}

pub(crate) fn validate_token(input: &str) -> Result<&str, String> {
    let token = input.trim();
    if token.is_empty()
        || token
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return Err("Paste only the Cloudflare Tunnel token, not the install command".into());
    }
    Ok(token)
}

/// Extract a token from the dashboard's commands without running the pasted
/// text. Only the token is passed to CatDesk's own cloudflared process.
pub(crate) fn token_from_paste(input: &str) -> Result<&str, String> {
    // The longest recognized command has nine words. Keep a tenth to reject extra input.
    let parts: Vec<_> = input.split_whitespace().take(10).collect();
    let token = match parts.as_slice() {
        ["cloudflared" | "cloudflared.exe", "tunnel", "run", "--token", token]
        | ["cloudflared" | "cloudflared.exe", "service", "install", token]
        | ["sudo", "cloudflared", "service", "install", token]
        | ["brew", "install", "cloudflared", "&&", "sudo", "cloudflared", "service", "install", token] => {
            *token
        }
        _ => input,
    };
    validate_token(token).map_err(|_| "Paste a Tunnel token or a Cloudflare setup command".into())
}

/// A read-only discovery route with an independent proof, so the check can
/// identify *this* router without sending the real connector slug to a
/// hostname that may be mistyped or not yet pointing here.
pub(crate) struct PublicProbe {
    pub(crate) path: String,
    pub(crate) proof: String,
}

impl PublicProbe {
    pub(crate) fn new() -> Self {
        Self {
            path: format!("/catdesk-tunnel-probe-{}", Uuid::new_v4()),
            proof: Uuid::new_v4().to_string(),
        }
    }

    async fn check(&self, client: &reqwest::Client, origin: &str) -> Result<(), String> {
        let response = client
            .post(format!("{origin}{}", self.path))
            .header("mcp-method", PROBE_METHOD)
            .header("mcp-protocol-version", MODERN_MCP_PROTOCOL_VERSION)
            .json(&json!({
                "jsonrpc": "2.0",
                "id": PROBE_ID,
                "method": PROBE_METHOD,
                "params": {
                    "_meta": {
                        "io.modelcontextprotocol/protocolVersion": MODERN_MCP_PROTOCOL_VERSION,
                        "io.modelcontextprotocol/clientCapabilities": {}
                    }
                }
            }))
            .send()
            .await
            .map_err(|error| {
                if error.is_timeout() {
                    "The public Cloudflare hostname did not respond in time".to_string()
                } else {
                    "Could not reach the public Cloudflare hostname over HTTPS; check DNS and TLS"
                        .to_string()
                }
            })?;

        if !response.status().is_success() {
            return Err(format!(
                "Public hostname returned HTTP {}; check the hostname route to http://127.0.0.1:3200",
                response.status().as_u16()
            ));
        }
        if response
            .headers()
            .get(PROBE_HEADER)
            .and_then(|value| value.to_str().ok())
            != Some(self.proof.as_str())
        {
            return Err("The public hostname did not reach this CatDesk Router".into());
        }
        let body: Value = response
            .json()
            .await
            .map_err(|_| "The public hostname did not return a valid MCP response".to_string())?;
        if body["jsonrpc"] != "2.0"
            || body["id"] != PROBE_ID
            || body["result"]["supportedVersions"][0] != MODERN_MCP_PROTOCOL_VERSION
        {
            return Err(
                "The public hostname did not return the expected MCP discovery response".into(),
            );
        }
        Ok(())
    }
}

fn probe_client() -> Result<reqwest::Client, reqwest::Error> {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(PROBE_TIMEOUT)
        .build()
}

fn command(token: &str) -> Command {
    let mut command = Command::new("cloudflared");
    command
        .args([
            "tunnel",
            "--no-autoupdate",
            "--metrics",
            "127.0.0.1:0",
            "--loglevel",
            "warn",
            "run",
        ])
        .env("TUNNEL_TOKEN", token)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    command
}

fn spawn_cloudflared(token: &str) -> Result<Child, String> {
    command(token).spawn().map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            "cloudflared was not found in PATH; install it before starting Cloudflare Tunnel".into()
        } else {
            format!("Could not start cloudflared: {error}")
        }
    })
}

fn tunnel_exit_message(status: io::Result<ExitStatus>, token_rejected: bool) -> String {
    if token_rejected {
        "Cloudflare rejected the Tunnel token; update it in Settings".into()
    } else {
        match status {
            Ok(status) => {
                format!("cloudflared exited ({status}); check the Tunnel token and network")
            }
            Err(error) => format!("Could not wait for cloudflared: {error}"),
        }
    }
}

/// A short-lived, token-only connection for the Cloudflare wizard. The
/// production Router still owns the tunnel after normal launch.
pub(crate) struct SetupConnection {
    child: Child,
    diagnostics: Option<JoinHandle<bool>>,
    _origin_port: tokio::net::TcpSocket,
}

fn reserve_setup_origin(port: u16) -> io::Result<tokio::net::TcpSocket> {
    // Reserve the CatDesk origin without listening. The setup process only
    // connects to the edge; it serves no workspaces before normal launch.
    let socket = tokio::net::TcpSocket::new_v4()?;
    socket.bind((std::net::Ipv4Addr::LOCALHOST, port).into())?;
    Ok(socket)
}

impl SetupConnection {
    pub(crate) fn start(token: &str) -> Result<Self, String> {
        let port = crate::workspace_router::ROUTER_PORT;
        let origin_port = reserve_setup_origin(port)
            .map_err(|error| format!("Cloudflare setup needs localhost:{port}: {error}"))?;
        let child = spawn_cloudflared(validate_token(token)?)?;
        Ok(Self::supervise(child, origin_port))
    }

    fn supervise(mut child: Child, origin_port: tokio::net::TcpSocket) -> Self {
        let stderr = child.stderr.take().expect("cloudflared stderr is piped");
        let diagnostics = tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            let mut token_rejected = false;
            while let Ok(Some(line)) = lines.next_line().await {
                token_rejected |= reports_invalid_token(&line);
            }
            token_rejected
        });

        Self {
            child,
            diagnostics: Some(diagnostics),
            _origin_port: origin_port,
        }
    }

    pub(crate) async fn check_running(&mut self) -> Result<(), String> {
        match self.child.try_wait() {
            Ok(None) => Ok(()),
            Ok(Some(status)) => {
                let token_rejected = if let Some(mut diagnostics) = self.diagnostics.take() {
                    match tokio::time::timeout(Duration::from_millis(200), &mut diagnostics).await {
                        Ok(Ok(token_rejected)) => token_rejected,
                        _ => {
                            diagnostics.abort();
                            false
                        }
                    }
                } else {
                    false
                };
                Err(tunnel_exit_message(Ok(status), token_rejected))
            }
            Err(error) => Err(tunnel_exit_message(Err(error), false)),
        }
    }

    pub(crate) async fn stop(mut self) -> Result<(), String> {
        let stopped = match self.child.try_wait() {
            Ok(Some(_)) => Ok(()),
            Ok(None) => self.child.kill().await,
            Err(error) => Err(error),
        };
        drop(self);
        stopped.map_err(|error| format!("Could not stop the Cloudflare setup connection: {error}"))
    }
}

impl Drop for SetupConnection {
    fn drop(&mut self) {
        if let Some(diagnostics) = &self.diagnostics {
            diagnostics.abort();
        }
        // The child has kill_on_drop for cancellation and unwind as well.
    }
}

pub(crate) async fn start(state: SharedState, probe: PublicProbe) -> Result<(), String> {
    let config = load_app_config().map_err(|_| "Could not read CatDesk tunnel settings")?;
    let hostname = normalize_hostname(
        config
            .cloudflare_hostname
            .as_deref()
            .ok_or("Set the Cloudflare hostname in Settings")?,
    )?;
    let token = validate_token(
        config
            .cloudflare_tunnel_token
            .as_deref()
            .ok_or("Set the Cloudflare Tunnel token in Settings")?,
    )?;
    let client = probe_client().map_err(|_| "Could not set up the Cloudflare HTTPS check")?;
    let child = spawn_cloudflared(token)?;
    let (stop, stop_rx) = oneshot::channel();
    let mut app = state.lock().await;
    app.tunnel_status = Some(TunnelStatus::Starting);
    app.tunnel_error = None;
    let task = tokio::spawn(supervise(
        child,
        state.clone(),
        probe,
        format!("https://{hostname}"),
        client,
        stop_rx,
        STARTUP_TIMEOUT,
    ));
    app.tunnel_task = Some(TunnelTask::Cloudflare { task, stop });
    Ok(())
}

async fn supervise(
    mut child: Child,
    state: SharedState,
    probe: PublicProbe,
    origin: String,
    client: reqwest::Client,
    mut stop: oneshot::Receiver<()>,
    startup_timeout: Duration,
) {
    let stderr = child.stderr.take().expect("cloudflared stderr is piped");
    let mut stderr_lines = BufReader::new(stderr).lines();
    let mut stderr_open = true;
    let mut token_rejected = false;
    let mut verified_once = false;
    let mut latest_check_error = None;
    let deadline = tokio::time::sleep(startup_timeout);
    tokio::pin!(deadline);
    let mut interval = tokio::time::interval(PROBE_INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let error = loop {
        tokio::select! {
            biased;
            _ = &mut stop => {
                let _ = child.kill().await;
                break None;
            }
            _ = &mut deadline, if !verified_once => {
                let _ = child.kill().await;
                let reason = latest_check_error.unwrap_or_else(|| {
                    "No public MCP response was verified".to_string()
                });
                break Some(format!("The tunnel did not become ready: {reason}"));
            }
            _ = interval.tick() => match probe.check(&client, &origin).await {
                Ok(()) => {
                    verified_once = true;
                    let mut app = state.lock().await;
                    app.tunnel_status = Some(TunnelStatus::Running);
                    app.public_url = Some(origin.clone());
                    app.tunnel_error = None;
                }
                Err(error) => {
                    if verified_once {
                        let mut app = state.lock().await;
                        app.tunnel_status = Some(TunnelStatus::Starting);
                        app.public_url = None;
                        app.tunnel_error = Some(error.clone());
                    }
                    latest_check_error = Some(error);
                }
            },
            next = stderr_lines.next_line(), if stderr_open => {
                match next {
                    Ok(Some(line)) => token_rejected |= reports_invalid_token(&line),
                    _ => stderr_open = false,
                }
            }
            status = child.wait() => {
                break Some(tunnel_exit_message(status, token_rejected));
            }
        }
    };
    let mut app = state.lock().await;
    app.tunnel_status = Some(TunnelStatus::Stopped);
    app.public_url = None;
    app.tunnel_error = error;
    app.remote_connected = false;
    app.last_remote_activity_ms = None;
}

fn reports_invalid_token(line: &str) -> bool {
    let line = line.to_ascii_lowercase();
    // Child output isn't shown in the TUI or saved to disk. It can contain secrets.
    line.contains("provided tunnel token is not valid")
        || line.contains("invalid tunnel token")
        || line.contains("unauthorized: tunnel")
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Router,
        response::{IntoResponse, Redirect},
        routing::post,
    };

    #[test]
    fn accepts_dns_hostnames_and_https_origins() {
        for input in ["catdesk.example.com", " HTTPS://CatDesk.Example.com/ "] {
            assert_eq!(normalize_hostname(input).unwrap(), "catdesk.example.com");
        }
    }

    #[test]
    fn rejects_non_hostname_inputs() {
        for input in [
            "",
            "localhost",
            "127.0.0.1",
            "[::1]",
            "http://catdesk.example.com",
            "catdesk.example.com/mcp",
            "catdesk.example.com:443",
            "https://user:password@catdesk.example.com",
            "https://catdesk.example.com?query=1",
            "catdesk.example.com#fragment",
            "bad_host.example.com",
            "-bad.example.com",
            "bad..example.com",
        ] {
            assert!(normalize_hostname(input).is_err(), "accepted {input:?}");
        }
    }

    #[test]
    fn token_is_sent_only_to_the_child_environment() {
        assert_eq!(
            validate_token("  private-test-token\n").unwrap(),
            "private-test-token"
        );
        assert!(validate_token("cloudflared service install private-test-token").is_err());
        let command = command("private-test-token");
        let command = command.as_std();
        assert!(
            !command
                .get_args()
                .any(|arg| arg.to_string_lossy().contains("private-test-token"))
        );
        assert!(command.get_envs().any(|(key, value)| key == "TUNNEL_TOKEN"
            && value == Some(std::ffi::OsStr::new("private-test-token"))));
    }

    async fn serve(router: Router) -> (String, tokio::task::JoinHandle<io::Result<()>>) {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, router).await });
        (origin, task)
    }

    #[test]
    fn dashboard_setup_commands_yield_only_the_token() {
        let token = "test-token";
        for pasted in [
            "test-token",
            "cloudflared tunnel run --token test-token",
            "cloudflared.exe tunnel run --token test-token\n",
            "cloudflared service install test-token",
            "sudo cloudflared service install test-token",
            "cloudflared.exe service install test-token\r\n",
            "brew install cloudflared && sudo cloudflared service install test-token",
        ] {
            assert_eq!(token_from_paste(pasted).unwrap(), token, "{pasted:?}");
        }
    }

    #[test]
    fn token_paste_rejects_unrecognized_commands() {
        for pasted in [
            "",
            "brew install cloudflared",
            "sudo apt-get install cloudflared",
            "sudo cloudflared service install",
            "cloudflared.exe service install test-token --extra",
            "cloudflared tunnel run --token test-token ; echo other",
            "brew install cloudflared && sudo cloudflared service install test-token && echo other",
        ] {
            assert!(token_from_paste(pasted).is_err(), "accepted {pasted:?}");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn setup_connection_keeps_mcp_closed_and_releases_its_port_on_stop() {
        let origin = reserve_setup_origin(0).unwrap();
        let address = origin.local_addr().unwrap();
        let child = sleeping_child();
        let pid = child.id().unwrap();
        let mut setup = SetupConnection::supervise(child, origin);
        assert_eq!(setup.check_running().await, Ok(()));
        assert!(tokio::net::TcpStream::connect(address).await.is_err());
        assert!(tokio::net::TcpListener::bind(address).await.is_err());
        setup.stop().await.unwrap();
        assert_eq!(unsafe { libc::kill(pid as libc::pid_t, 0) }, -1);
        // Another parallel test can briefly reuse this ephemeral port as
        // soon as our socket closes. A leaked reservation would never let
        // the listener bind.
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                match tokio::net::TcpListener::bind(address).await {
                    Ok(_) => break,
                    Err(e) if e.kind() == io::ErrorKind::AddrInUse => {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                    Err(e) => panic!("could not rebind setup origin: {e}"),
                }
            }
        })
        .await
        .expect("setup origin port should be released");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn setup_reports_rejected_token_without_echoing_child_output() {
        let origin = reserve_setup_origin(0).unwrap();
        let child = Command::new("sh")
            .args([
                "-c",
                "echo 'Provided Tunnel token is not valid: test-secret-token' >&2; exit 1",
            ])
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut setup = SetupConnection::supervise(child, origin);
        let error = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if let Err(error) = setup.check_running().await {
                    break error;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(
            error,
            "Cloudflare rejected the Tunnel token; update it in Settings"
        );
        setup.stop().await.unwrap();
    }

    #[tokio::test]
    async fn probe_checks_this_router_and_accepts_only_discovery() {
        let probe = PublicProbe::new();
        let router = crate::server::with_cloudflare_probe(Router::new(), &probe);
        let (origin, server) = serve(router).await;
        let client = probe_client().unwrap();
        assert_eq!(probe.check(&client, &origin).await, Ok(()));
        let denied = client
            .post(format!("{origin}{}", probe.path))
            .json(&json!({"method": "tools/call"}))
            .send()
            .await
            .unwrap();
        assert_eq!(denied.status(), reqwest::StatusCode::NOT_FOUND);
        server.abort();

        let (wrong_origin, wrong_server) = serve(Router::new().route(
            &probe.path,
            post(|| async { axum::Json(json!({"jsonrpc": "2.0", "id": PROBE_ID})) }),
        ))
        .await;
        assert_eq!(
            probe.check(&client, &wrong_origin).await.unwrap_err(),
            "The public hostname did not reach this CatDesk Router"
        );
        wrong_server.abort();
    }

    #[tokio::test]
    async fn probe_does_not_follow_access_redirects() {
        let probe = PublicProbe::new();
        let (origin, server) = serve(Router::new().route(
            &probe.path,
            post(|| async { Redirect::temporary("/login").into_response() }),
        ))
        .await;
        let error = probe
            .check(&probe_client().unwrap(), &origin)
            .await
            .unwrap_err();
        assert!(error.contains("HTTP 307"), "{error}");
        server.abort();
    }

    #[cfg(unix)]
    fn test_state() -> SharedState {
        let workspace = std::env::temp_dir().join(format!("catdesk-cloudflare-{}", Uuid::new_v4()));
        std::sync::Arc::new(tokio::sync::Mutex::new(
            crate::state::AppState::new_for_test(
                3200,
                workspace.to_string_lossy().into_owned(),
                workspace.join("config.toml"),
            )
            .unwrap(),
        ))
    }

    #[cfg(unix)]
    fn sleeping_child() -> Child {
        Command::new("sleep")
            .arg("30")
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap()
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn falls_offline_after_the_startup_deadline_without_publishing_the_url() {
        let (origin, server) = serve(Router::new()).await;
        let state = test_state();
        let child = sleeping_child();
        let pid = child.id().unwrap();
        let (_stop, stop_rx) = oneshot::channel();
        tokio::time::timeout(
            Duration::from_secs(4),
            supervise(
                child,
                state.clone(),
                PublicProbe::new(),
                origin,
                probe_client().unwrap(),
                stop_rx,
                Duration::from_secs(1),
            ),
        )
        .await
        .unwrap();
        let app = state.lock().await;
        assert_eq!(app.tunnel_status, Some(TunnelStatus::Stopped));
        assert!(app.public_mcp_url().is_none());
        assert!(app.tunnel_error.as_deref().unwrap().contains("HTTP 404"));
        assert_eq!(unsafe { libc::kill(pid as libc::pid_t, 0) }, -1);
        server.abort();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn rejected_token_gets_a_safe_diagnostic() {
        let (origin, server) = serve(Router::new()).await;
        let state = test_state();
        let child = Command::new("sh")
            .args([
                "-c",
                "echo 'Provided Tunnel token is not valid: fake-private-token' >&2; exit 1",
            ])
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let (_stop, stop_rx) = oneshot::channel();
        tokio::time::timeout(
            Duration::from_secs(4),
            supervise(
                child,
                state.clone(),
                PublicProbe::new(),
                origin,
                probe_client().unwrap(),
                stop_rx,
                Duration::from_secs(3),
            ),
        )
        .await
        .unwrap();
        let app = state.lock().await;
        assert!(app.public_mcp_url().is_none());
        assert_eq!(
            app.tunnel_error.as_deref(),
            Some("Cloudflare rejected the Tunnel token; update it in Settings")
        );
        server.abort();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn supervisor_publishes_only_after_the_probe_and_reaps_on_shutdown() {
        let probe = PublicProbe::new();
        let (origin, server) =
            serve(crate::server::with_cloudflare_probe(Router::new(), &probe)).await;
        let state = test_state();
        let child = sleeping_child();
        let pid = child.id().unwrap();
        let (stop, stop_rx) = oneshot::channel();
        assert!(state.lock().await.public_mcp_url().is_none());
        let task = tokio::spawn(supervise(
            child,
            state.clone(),
            probe,
            origin.clone(),
            probe_client().unwrap(),
            stop_rx,
            Duration::from_secs(5),
        ));
        tokio::time::timeout(Duration::from_secs(4), async {
            loop {
                if state.lock().await.tunnel_status == Some(TunnelStatus::Running) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        {
            let app = state.lock().await;
            assert_eq!(
                app.public_mcp_url().unwrap(),
                format!("{origin}{}", app.mcp_path())
            );
        }
        TunnelTask::Cloudflare { task, stop }.stop().await;
        assert_eq!(unsafe { libc::kill(pid as libc::pid_t, 0) }, -1);
        let app = state.lock().await;
        assert_eq!(app.tunnel_status, Some(TunnelStatus::Stopped));
        assert!(app.public_mcp_url().is_none());
        server.abort();
    }
}
