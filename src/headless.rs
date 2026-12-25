use std::{future::Future, io, net::SocketAddr, path::Path, sync::Arc, time::Duration};
use tokio::{
    sync::{Mutex, mpsc::unbounded_channel},
    time::MissedTickBehavior,
};

use crate::{
    BrowserStartup, browser, browser_identity_matches, prepare_shared_workspace_router,
    redact_router_credentials, start_services,
    state::{AppConfig, AppState, Mode, SharedState, ToolMode, load_app_config},
    stop_workspace_services,
    tunnel::{TunnelProvider, TunnelStatus},
    workspace_root_from_env, workspace_router,
};

const TUNNEL_READY_TIMEOUT: Duration = Duration::from_secs(15);

pub(crate) async fn run(mode: Mode, access: ToolMode, local_only: bool) -> io::Result<()> {
    let config = load_app_config()?;
    let explicit_port = match std::env::var("PORT") {
        Ok(value) => Some(
            value
                .parse::<u16>()
                .ok()
                .filter(|port| *port != 0)
                .ok_or_else(|| invalid_input("PORT must be a number from 1 to 65535."))?,
        ),
        Err(std::env::VarError::NotPresent) => None,
        Err(error) => return Err(invalid_input(error)),
    };
    validate_config(&config, explicit_port, local_only)?;

    let workspace = workspace_root_from_env()?;
    if !Path::new(&workspace).is_dir() {
        return Err(invalid_input(format!(
            "CatDesk workspace is not a directory: {workspace}"
        )));
    }
    let existing_browser = if mode.browser_enabled() {
        Some(find_existing_browser(&config).await?)
    } else {
        None
    };

    // Subscribe before startup so a stop request is not lost while preparing the Worker.
    let shutdown = shutdown_signal()?;
    let mut app = AppState::new(
        explicit_port.unwrap_or(workspace_router::ROUTER_PORT),
        workspace,
    )?;
    app.mode = mode;
    app.tool_mode = access;
    app.local_only = local_only;
    if local_only && explicit_port.is_some() {
        // Persist a newly generated MCP slug so the proxy URL survives restarts.
        app.persist_state()?;
    }
    if let Some((browsers, selected)) = existing_browser {
        app.detected_browsers = browsers;
        app.selected_browser = Some(selected);
    }
    let state = Arc::new(Mutex::new(app));
    let result = serve(&state, &config, shutdown, local_only).await;
    stop_workspace_services(&state).await;
    if result.is_ok() {
        println!("CatDesk stopped.");
    }
    result
}

fn invalid_input(message: impl ToString) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.to_string())
}

fn validate_config(
    config: &AppConfig,
    explicit_port: Option<u16>,
    local_only: bool,
) -> io::Result<()> {
    if local_only {
        return Ok(());
    }
    let configured = |value: Option<&str>| value.is_some_and(|value| !value.trim().is_empty());
    if config.tunnel_provider == TunnelProvider::Cloudflare && explicit_port.is_some() {
        return Err(invalid_input(
            "Cloudflare Tunnel uses the shared Router on port 3200; start CatDesk without PORT.",
        ));
    }
    let tunnel_configured = match config.tunnel_provider {
        TunnelProvider::Ngrok => {
            configured(config.ngrok_authtoken.as_deref())
                && configured(config.ngrok_domain.as_deref())
        }
        TunnelProvider::Cloudflare => {
            configured(config.cloudflare_hostname.as_deref())
                && configured(config.cloudflare_tunnel_token.as_deref())
        }
    };
    if !tunnel_configured || !configured(config.mcp_slug.as_deref()) {
        return Err(invalid_input(format!(
            "Headless mode requires an existing CatDesk setup. Run catdesk without --headless to configure the {} tunnel and connect ChatGPT first.",
            config.tunnel_provider.label()
        )));
    }
    Ok(())
}

async fn find_existing_browser(
    config: &AppConfig,
) -> io::Result<(Vec<browser::DetectedBrowser>, browser::DetectedBrowser)> {
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        return Err(invalid_input(
            "Headless browser control requires browser detection, which CatDesk currently supports on Linux and macOS. Use --mode computer for headless computer control here.",
        ));
    }

    let selected = config.selected_browser.as_ref().ok_or_else(|| {
        invalid_input("Select a browser in CatDesk before using headless browser control.")
    })?;
    let browsers = browser::detect_browsers();
    let (active, address) = browsers
        .iter()
        .find_map(|candidate| {
            if !browser_identity_matches(candidate, selected)
                || !candidate.mcp_supported
                || !candidate.remote_debug_active
            {
                return None;
            }
            let address = candidate.remote_debug_target.as_deref()?.parse::<SocketAddr>().ok()?;
            address.ip().is_loopback().then(|| (candidate.clone(), address))
        })
        .ok_or_else(|| {
            invalid_input(
                "Headless browser control requires the selected browser to already be running with a local remote debugging port.",
            )
        })?;

    let response = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(2))
        .build()
        .map_err(io::Error::other)?
        .get(format!("http://{address}/json/version"))
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|error| {
            io::Error::other(format!(
                "The selected browser's remote debugging endpoint is unavailable: {error}"
            ))
        })?;
    if !response.status().is_success() {
        return Err(io::Error::other(format!(
            "The selected browser's remote debugging endpoint returned HTTP {}.",
            response.status().as_u16(),
        )));
    }
    Ok((browsers, active))
}

fn shutdown_signal() -> io::Result<impl Future<Output = ()>> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut interrupt = signal(SignalKind::interrupt())?;
        let mut terminate = signal(SignalKind::terminate())?;
        Ok(async move {
            tokio::select! {
                _ = interrupt.recv() => {},
                _ = terminate.recv() => {},
            }
        })
    }
    #[cfg(windows)]
    {
        let mut interrupt = tokio::signal::windows::ctrl_c()?;
        let mut ctrl_break = tokio::signal::windows::ctrl_break()?;
        Ok(async move {
            tokio::select! {
                _ = interrupt.recv() => {},
                _ = ctrl_break.recv() => {},
            }
        })
    }
}

fn safe_error(message: &str, app: &AppState, config: &AppConfig) -> io::Error {
    let details = [
        Some(app.mcp_slug.as_str()),
        config.ngrok_authtoken.as_deref(),
        config.cloudflare_tunnel_token.as_deref(),
    ];
    let secrets: Vec<_> = details.into_iter().flatten().collect();
    io::Error::other(redact_router_credentials(message, &secrets))
}

async fn serve(
    state: &SharedState,
    config: &AppConfig,
    shutdown: impl Future<Output = ()>,
    local_only: bool,
) -> io::Result<()> {
    prepare_shared_workspace_router(state.clone()).await?;
    let (ui_tx, mut ui_rx) = unbounded_channel();
    let _bridge = start_services(state.clone(), ui_tx, BrowserStartup::AttachOnly).await;
    {
        let app = state.lock().await;
        if !app.server_running {
            let message = app
                .logs
                .iter()
                .rev()
                .find(|entry| entry.level == "ERROR")
                .map(|entry| entry.message.as_str())
                .unwrap_or("CatDesk could not start its MCP server.");
            return Err(safe_error(message, &app, config));
        }
        if local_only {
            println!(
                "CatDesk ready (headless, local-only): {} | {} | {}",
                app.workspace_root,
                app.mode.label(),
                app.tool_mode.label(),
            );
            println!(
                "MCP endpoint: http://127.0.0.1:{}/<mcpSlug>/mcp (see ~/.catdesk/config.toml for mcpSlug)",
                if app.workspace_worker {
                    workspace_router::ROUTER_PORT
                } else {
                    app.port
                },
            );
        }
    }

    let mut status_poll = tokio::time::interval(Duration::from_millis(250));
    status_poll.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let readiness_budget = if !local_only && config.tunnel_provider == TunnelProvider::Ngrok {
        // Allow one Router heartbeat to observe the result of the bounded startup.
        crate::ngrok::STARTUP_TIMEOUT + Duration::from_secs(5)
    } else {
        TUNNEL_READY_TIMEOUT
    };
    let readiness_timeout = tokio::time::sleep(readiness_budget);
    tokio::pin!(shutdown, readiness_timeout);
    let mut ready = local_only;
    let mut previous_status = None;
    let mut previous_retry_notice = None;
    loop {
        tokio::select! {
            biased;
            _ = &mut shutdown => return Ok(()),
            _ = &mut readiness_timeout, if !ready => {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("Timed out waiting for the {} tunnel to become ready.", config.tunnel_provider.label()),
                ));
            }
            _ = status_poll.tick() => {
                let app = state.lock().await;
                if app.server_handle.as_ref().is_none_or(|handle| handle.is_finished()) {
                    return Err(io::Error::other("CatDesk's MCP server stopped."));
                }
                if !ready {
                    if app.tunnel_is_running() && app.public_url.is_some() {
                        ready = true;
                        previous_status = app.tunnel_status;
                        println!(
                            "CatDesk ready (headless): {} | {} | {}",
                            app.workspace_root,
                            app.mode.label(),
                            app.tool_mode.label(),
                        );
                        if app.chatgpt_connector_refresh_required {
                            eprintln!("Refresh the existing CatDesk connector in ChatGPT for this version.");
                        }
                    } else if config.tunnel_provider == TunnelProvider::Ngrok
                        && matches!(app.tunnel_status, Some(TunnelStatus::Starting | TunnelStatus::Retrying))
                    {
                        if previous_status != app.tunnel_status || previous_retry_notice != app.tunnel_error {
                            previous_status = app.tunnel_status;
                            previous_retry_notice = app.tunnel_error.clone();
                            if let Some(error) = &app.tunnel_error {
                                eprintln!("{error}");
                            } else {
                                eprintln!("ngrok tunnel: Connecting");
                            }
                        }
                    } else if let Some(error) = &app.tunnel_error {
                        return Err(safe_error(error, &app, config));
                    } else if app.tunnel_status == Some(TunnelStatus::Stopped) {
                        return Err(io::Error::other(format!(
                            "{} tunnel stopped before CatDesk became ready.",
                            config.tunnel_provider.label(),
                        )));
                    }
                } else if !local_only && previous_status != app.tunnel_status {
                    previous_status = app.tunnel_status;
                    if let Some(status) = app.tunnel_status {
                        eprintln!("{} tunnel: {status:?}", config.tunnel_provider.label());
                    } else {
                        eprintln!("{} tunnel: unavailable", config.tunnel_provider.label());
                    }
                }
            }
            event = ui_rx.recv() => {
                let event = event.ok_or_else(|| io::Error::other("CatDesk's MCP server stopped."))?;
                state.lock().await.apply_server_ui_event(event);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_only_requires_no_tunnel_or_existing_slug() {
        let mut config = AppConfig::default();
        assert!(validate_config(&config, None, true).is_ok());
        assert!(validate_config(&config, Some(3201), true).is_ok());
        config.tunnel_provider = TunnelProvider::Cloudflare;
        assert!(validate_config(&config, None, true).is_ok());
        assert!(validate_config(&config, Some(3201), true).is_ok());
    }

    #[test]
    fn requires_the_selected_provider_to_be_configured() {
        let mut config = AppConfig::default();
        assert!(validate_config(&config, None, false).is_err());

        config.mcp_slug = Some("test-slug".into());
        config.ngrok_authtoken = Some("token".into());
        assert!(validate_config(&config, None, false).is_err());

        config.ngrok_domain = Some("example.test".into());
        assert!(validate_config(&config, None, false).is_ok());

        config.tunnel_provider = TunnelProvider::Cloudflare;
        assert!(validate_config(&config, None, false).is_err());
        config.cloudflare_hostname = Some("example.test".into());
        config.cloudflare_tunnel_token = Some("token".into());
        assert!(validate_config(&config, None, false).is_ok());
        assert!(validate_config(&config, Some(3200), false).is_err());
    }
}
