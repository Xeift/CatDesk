use std::{error::Error as StdError, future::Future, io, time::Duration};

use ngrok::{
    forwarder::Forwarder,
    prelude::*,
    session::{ConnectError, RpcError},
    tunnel::HttpTunnel,
};
use reqwest::Url;
use tokio::{
    sync::oneshot,
    time::{Instant, sleep, timeout, timeout_at},
};

use crate::{
    record_router_event, redact_router_credentials,
    state::{SharedState, load_ngrok_authtoken},
    tunnel::{TunnelStatus, TunnelTask},
};

pub(crate) const STARTUP_TIMEOUT: Duration = Duration::from_secs(90);
const ATTEMPT_TIMEOUT: Duration = Duration::from_secs(10);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);
const RETRY_DELAYS: [Duration; 5] = [
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(8),
    Duration::from_secs(16),
    Duration::from_secs(30),
];

struct StartupFailure {
    message: String,
    retryable: bool,
}

impl StartupFailure {
    fn new(message: impl Into<String>, retryable: bool) -> Self {
        Self {
            message: message.into(),
            retryable,
        }
    }
}

fn error_chain(error: &dyn StdError) -> String {
    let mut message = error.to_string();
    let mut source = error.source();
    while let Some(error) = source {
        message.push_str(": ");
        message.push_str(&error.to_string());
        source = error.source();
    }
    message
}

fn is_transient_io(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::ConnectionRefused
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::NotConnected
            | io::ErrorKind::BrokenPipe
            | io::ErrorKind::UnexpectedEof
            | io::ErrorKind::TimedOut
            | io::ErrorKind::Interrupted
            | io::ErrorKind::WouldBlock
            | io::ErrorKind::NetworkDown
            | io::ErrorKind::NetworkUnreachable
            | io::ErrorKind::HostUnreachable
            | io::ErrorKind::AddrNotAvailable
    )
}

fn is_transient_error_chain(mut error: &(dyn StdError + 'static)) -> bool {
    loop {
        if error
            .downcast_ref::<io::Error>()
            .is_some_and(is_transient_io)
        {
            return true;
        }
        let Some(source) = error.source() else {
            return false;
        };
        error = source;
    }
}

fn is_retryable_connect(error: &ConnectError) -> bool {
    match error {
        // The SDK resolves its fixed service hostname during TCP connect.
        // DNS and TCP reachability failures can recover; invalid settings and
        // local permission errors cannot be fixed by waiting.
        ConnectError::Tcp(error) => !matches!(
            error.kind(),
            io::ErrorKind::PermissionDenied
                | io::ErrorKind::InvalidInput
                | io::ErrorKind::InvalidData
                | io::ErrorKind::Unsupported
        ),
        // Only transport interruptions are retryable at TLS time. Certificate
        // verification and protocol errors remain terminal.
        ConnectError::Tls(error) => is_transient_io(error),
        ConnectError::ProxyConnect(error) => is_transient_error_chain(error.as_ref()),
        _ => false,
    }
}

fn is_retryable_bind(error: &RpcError) -> bool {
    match error {
        RpcError::Send(error) | RpcError::Receive(error) => is_transient_io(error),
        _ => false,
    }
}

struct NgrokConfig {
    authtoken: String,
    domain: Option<String>,
    forwards_to: Url,
    mcp_path: String,
    mcp_slug: String,
}

impl NgrokConfig {
    fn redact(&self, message: &str) -> String {
        redact_router_credentials(message, &[&self.authtoken, &self.mcp_slug])
    }
}

async fn connect_once(
    config: &NgrokConfig,
) -> Result<(ngrok::Session, Forwarder<HttpTunnel>), StartupFailure> {
    let deadline = Instant::now() + ATTEMPT_TIMEOUT;
    let mut builder = ngrok::Session::builder();
    builder.authtoken(config.authtoken.clone());
    let mut session = timeout_at(deadline, builder.connect())
        .await
        .map_err(|_| StartupFailure::new("Timed out connecting to ngrok", true))?
        .map_err(|error| {
            StartupFailure::new(
                format!("Failed to connect ngrok session: {}", error_chain(&error)),
                is_retryable_connect(&error),
            )
        })?;

    let mut endpoint = session.http_endpoint();
    if let Some(domain) = config.domain.as_ref().filter(|domain| !domain.is_empty()) {
        endpoint.domain(domain.clone());
    }
    let failure = match timeout_at(
        deadline,
        endpoint.listen_and_forward(config.forwards_to.clone()),
    )
    .await
    {
        Ok(Ok(forwarder)) => return Ok((session, forwarder)),
        Ok(Err(error)) => StartupFailure::new(
            format!("Failed to open ngrok tunnel: {}", error_chain(&error)),
            is_retryable_bind(&error),
        ),
        Err(_) => StartupFailure::new("Timed out opening ngrok tunnel", true),
    };
    // Never open another session if closing this one could not be confirmed.
    match timeout(CLOSE_TIMEOUT, session.close()).await {
        Ok(Ok(())) => Err(failure),
        Ok(Err(error)) => Err(StartupFailure::new(
            format!(
                "{}; could not close ngrok session: {}",
                failure.message,
                error_chain(&error)
            ),
            false,
        )),
        Err(_) => Err(StartupFailure::new(
            format!("{}; timed out closing ngrok session", failure.message),
            false,
        )),
    }
}

async fn retry_startup<T, Connect, Attempt, OnRetry, RetryNotice>(
    mut connect: Connect,
    mut on_retry: OnRetry,
    delays: &[Duration],
    startup_timeout: Duration,
) -> Result<T, String>
where
    Connect: FnMut() -> Attempt,
    Attempt: Future<Output = Result<T, StartupFailure>>,
    OnRetry: FnMut(usize, Duration, String) -> RetryNotice,
    RetryNotice: Future<Output = ()>,
{
    let mut last_failure = None;
    let result = timeout(startup_timeout, async {
        let mut retries = 0;
        loop {
            let failure = match connect().await {
                Ok(value) => return Ok(value),
                Err(failure) => failure,
            };
            if !failure.retryable {
                return Err(failure.message);
            }
            let Some(delay) = delays.get(retries).copied() else {
                return Err(format!(
                    "ngrok startup failed after {} attempts: {}",
                    retries + 1,
                    failure.message
                ));
            };
            retries += 1;
            last_failure = Some(failure.message.clone());
            on_retry(retries, delay, failure.message).await;
            sleep(delay).await;
        }
    })
    .await;
    match result {
        Ok(result) => result,
        Err(_) => {
            let message = format!(
                "ngrok startup timed out after {} seconds",
                startup_timeout.as_secs()
            );
            Err(match last_failure {
                Some(error) => format!("{message}: {error}"),
                None => message,
            })
        }
    }
}

/// Start one asynchronous ngrok tunnel supervisor using the embedded Rust SDK.
pub async fn start(state: SharedState) -> Result<(), String> {
    let authtoken = load_ngrok_authtoken()
        .map_err(|e| format!("Failed to read ~/.catdesk/config.toml: {e}"))?
        .filter(|token| !token.trim().is_empty())
        .ok_or_else(|| "ngrok authtoken is not configured".to_string())?;
    let mut app = state.lock().await;
    if app.tunnel_task.is_some() {
        return Err("ngrok is already started".into());
    }
    let forwards_to = format!("http://127.0.0.1:{}", app.port)
        .parse()
        .map_err(|e| format!("Invalid forward URL: {e}"))?;
    let config = NgrokConfig {
        authtoken,
        domain: app.ngrok_domain.clone(),
        forwards_to,
        mcp_path: app.mcp_path(),
        mcp_slug: app.mcp_slug.clone(),
    };

    let (stop, stop_rx) = oneshot::channel();
    app.tunnel_status = Some(TunnelStatus::Starting);
    app.tunnel_error = None;
    app.ngrok_started_once = false;
    let task = tokio::spawn(supervise(state.clone(), config, stop_rx));
    app.tunnel_task = Some(TunnelTask::Ngrok { task, stop });
    Ok(())
}

async fn supervise(state: SharedState, config: NgrokConfig, mut stop: oneshot::Receiver<()>) {
    let result = tokio::select! {
        biased;
        _ = &mut stop => return,
        result = retry_startup(
            || connect_once(&config),
            |retry, delay, error| {
                let state = state.clone();
                let error = config.redact(&error);
                async move {
                    let message = format!(
                        "ngrok retry {retry}/{} in {}s: {error}",
                        RETRY_DELAYS.len(), delay.as_secs()
                    );
                    let router = {
                        let mut app = state.lock().await;
                        app.tunnel_status = Some(TunnelStatus::Retrying);
                        app.tunnel_error = Some(message.clone());
                        app.log("WARN", message.clone());
                        app.workspace_router
                    };
                    if router {
                        record_router_event("router-tunnel-retry", format!("pid={} {message}", std::process::id())).await;
                    }
                }
            },
            &RETRY_DELAYS,
            STARTUP_TIMEOUT,
        ) => result,
    };
    let (mut session, mut forwarder) = match result {
        Ok(connection) => connection,
        Err(error) => {
            let error = config.redact(&error);
            let router = {
                let mut app = state.lock().await;
                app.tunnel_status = Some(TunnelStatus::Stopped);
                app.tunnel_error = Some(error.clone());
                app.log("ERROR", error.clone());
                app.workspace_router
            };
            if router {
                record_router_event(
                    "router-tunnel-error",
                    format!("pid={} error={error}", std::process::id()),
                )
                .await;
            }
            return;
        }
    };
    let url = forwarder.url().to_string();
    {
        let mut app = state.lock().await;
        app.tunnel_status = Some(TunnelStatus::Running);
        app.tunnel_error = None;
        app.ngrok_started_once = true;
        app.public_url = Some(url.clone());
        app.log("INFO", "ngrok SDK tunnel started".into());
        app.log("INFO", format!("ngrok URL: {url}"));
        app.log("INFO", format!("MCP Server URL: {url}{}", config.mcp_path));

        if app.ngrok_domain.is_none() {
            if let Ok(parsed_url) = reqwest::Url::parse(&url) {
                if let Some(host) = parsed_url.host_str() {
                    app.ngrok_domain = Some(host.to_string());
                    app.log("INFO", format!("Auto-saved ngrok static domain: {host}"));
                    app.persist_state_with_log();
                }
            }
        }
    }

    let result = tokio::select! {
        biased;
        _ = &mut stop => {
            forwarder.join().abort();
            let _ = forwarder.join().await;
            let _ = timeout(CLOSE_TIMEOUT, session.close()).await;
            return;
        }
        result = forwarder.join() => result,
    };
    let _ = timeout(CLOSE_TIMEOUT, session.close()).await;
    let (level, error) = match result {
        Ok(Ok(())) => ("WARN", "ngrok tunnel exited".into()),
        Ok(Err(error)) => ("ERROR", format!("ngrok tunnel failed: {error}")),
        Err(error) => ("ERROR", format!("ngrok tunnel join failed: {error}")),
    };
    let error = config.redact(&error);
    let mut app = state.lock().await;
    app.log(level, error.clone());
    app.tunnel_status = Some(TunnelStatus::Stopped);
    app.tunnel_error = Some(error);
    app.public_url = None;
    app.remote_connected = false;
    app.last_remote_activity_ms = None;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    #[test]
    fn retries_interrupted_tls_but_not_invalid_certificates() {
        assert!(is_retryable_connect(&ConnectError::Tls(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "interrupted handshake",
        ))));
        assert!(!is_retryable_connect(&ConnectError::Tls(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid certificate",
        ))));
        assert!(is_retryable_connect(&ConnectError::Tcp(io::Error::new(
            io::ErrorKind::ConnectionRefused,
            "network not ready",
        ))));
        assert!(!is_retryable_connect(&ConnectError::Tcp(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "permission denied",
        ))));
        assert!(!is_retryable_connect(&ConnectError::Canceled));
    }

    #[tokio::test]
    async fn startup_retries_transient_failures_and_then_succeeds() {
        let attempts = Cell::new(0);
        let notices = RefCell::new(Vec::new());
        let result = retry_startup(
            || async {
                attempts.set(attempts.get() + 1);
                if attempts.get() == 3 {
                    Ok("connected")
                } else {
                    Err(StartupFailure::new("network not ready", true))
                }
            },
            |retry, delay, _| {
                let notices = &notices;
                async move {
                    notices.borrow_mut().push((retry, delay));
                }
            },
            &[Duration::ZERO; 5],
            Duration::from_secs(1),
        )
        .await;
        assert_eq!(result.unwrap(), "connected");
        assert_eq!(attempts.get(), 3);
        assert_eq!(
            *notices.borrow(),
            vec![(1, Duration::ZERO), (2, Duration::ZERO)]
        );
    }

    #[tokio::test]
    async fn startup_stops_after_five_retries_or_a_terminal_error() {
        for (retryable, expected_attempts) in [(true, 6), (false, 1)] {
            let attempts = Cell::new(0);
            let result = retry_startup(
                || async {
                    attempts.set(attempts.get() + 1);
                    Err::<(), _>(StartupFailure::new("no connection", retryable))
                },
                |_, _, _| async {},
                &[Duration::ZERO; 5],
                Duration::from_secs(1),
            )
            .await;
            assert!(result.is_err());
            assert_eq!(attempts.get(), expected_attempts);
        }
        assert_eq!(RETRY_DELAYS.map(|delay| delay.as_secs()), [2, 4, 8, 16, 30]);
    }

    #[tokio::test]
    async fn startup_deadline_bounds_a_stalled_attempt() {
        let result = retry_startup(
            std::future::pending::<Result<(), StartupFailure>>,
            |_, _, _| async {},
            &RETRY_DELAYS,
            Duration::from_millis(10),
        )
        .await;
        assert!(result.unwrap_err().contains("timed out"));
        assert_eq!(STARTUP_TIMEOUT, Duration::from_secs(90));
    }
}
