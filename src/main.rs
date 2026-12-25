mod binagotchy_gen;
mod browser;
mod change_tracking;
mod cloudflare;
mod command;
mod command_jobs;
mod dashboard_layout;
mod devtools;
mod file_lock;
mod handoff;
mod headless;
mod instruction_model;
mod launch_args;
#[cfg(target_os = "linux")]
mod linux_sandbox;
mod macos_terminal;
mod mascot;
mod mcp;
mod ngrok;
mod palette;
mod process_runner;
mod router_log;
mod server;
mod startup;
mod state;
mod token_pricing;
mod tunnel;
mod workspace_router;
mod workspace_tools;

use crossterm::{
    ExecutableCommand,
    event::{
        self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
        Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    },
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use dashboard_layout::{DashboardGeometry, DashboardLayout, DashboardPreference, Divider, Dock, Panel, SplitAxis};
use devtools::DevtoolsBridge;
use mascot::{TUI_MASCOT_BLOCK_HEIGHT, TUI_MASCOT_BLOCK_WIDTH, render_tui_lines_fitting};
use palette::{Palette, TUI_PALETTE};
use ratatui::{
    prelude::*,
    widgets::{Block, Borders, Clear, List, ListItem, Paragraph, Wrap},
};
use state::{
    AppState, FLOW_ANIM_CELLS, FlowAnimKind, FlowAnimSegment, FlowDirection, FlowLane,
    LogEntry, Mode, ServerUiEvent, SharedState, ShowDetailMode,
    ToolMode, UiLanguage, UsageSummary, UsageTotals, WidgetCornerStyle, app_config_path, flow_anim_lit_count,
    load_app_config, load_macos_terminal_profile, load_ngrok_authtoken, load_ngrok_domain,
    local_now, save_macos_terminal_profile, save_ngrok_authtoken, save_ngrok_domain,
    save_dashboard_layout, save_tunnel_settings, save_widget_corner_style, user_home_dir,
};
use std::collections::HashMap;
use std::io::{Write, stdout};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};
use tokio::sync::{
    Mutex,
    mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel},
};
use tunnel::{TunnelProvider, TunnelStatus};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

const FLOW_ROW_CELLS: usize = FLOW_ANIM_CELLS;
const REMOTE_CONNECT_UI_GRACE_MS: u128 = 8_000;
const UI_POLL_INTERVAL: Duration = Duration::from_nanos(1_000_000_000 / 60);
const WORKSPACE_SELECTION_POLL_INTERVAL: Duration = Duration::from_millis(250);
const LAYOUT_HANDLE_PULSE_MS: u128 = 500;
const MCP_URL_REVEAL_DURATION: Duration = Duration::from_secs(10);
const MCP_URL_MASK: &str = "https://▓▓▓▓▓▓▓▓/▓▓▓▓▓▓▓▓/mcp";
const MCP_PATH_MASK: &str = "/▓▓▓▓▓▓▓▓/mcp";
const NGROK_URL_MASK: &str = "https://▓▓▓▓▓▓▓▓";
const NGROK_DOMAIN_MASK: &str = "▓▓▓▓▓▓▓▓";
const MCP_URL_REVEAL_BAR_CELLS: usize = 10;
const STATUS_PANEL_HEIGHT: u16 = TUI_MASCOT_BLOCK_HEIGHT + 6;
const DASHBOARD_WAITING_RAIL_COLOR: Color = Color::Rgb(91, 112, 134);
const STATUS_LABEL_WIDTH: usize = 19;
const PRICE_DISPLAY_DECIMALS: usize = 6;
const USAGE_VALUE_WIDTHS: [usize; 5] = [5, 5, 5, 5, 12];
const FLOW_TELEMETRY_TOKEN_WIDTH: usize = 5;
const FLOW_TELEMETRY_COST_WIDTH: usize = 9;
const FLOW_TELEMETRY_REQUEST_WIDTH: usize = 3;
const FLOW_TELEMETRY_ELAPSED_WIDTH: usize = 6;
const USAGE_COUNT_ANIM_DURATION: Duration = Duration::from_millis(480);
const NGROK_SETUP_URL: &str = "https://dashboard.ngrok.com/get-started/setup";
const CLOUDFLARE_SETUP_URL: &str = "https://dash.cloudflare.com/?to=/:account/tunnels";
const CHATGPT_CONNECTOR_SETTINGS_URL: &str = "https://chatgpt.com/apps#settings/Connectors";
const CHATGPT_PLUGIN_SETTINGS_URL: &str = "https://chatgpt.com/#settings/Plugins";

// ── Selection ───────────────────────────────────────────────

struct Selection {
    start: Option<(u16, u16)>,
    end: Option<(u16, u16)>,
    dragging: bool,
}

#[derive(Clone)]
struct LogView {
    max_scroll: usize,
    effective_scroll: usize,
    area: Rect,
    visible_log_ids: Vec<u64>,
}

impl LogView {
    fn log_id_at(&self, column: u16, row: u16) -> Option<u64> {
        let inner_left = self.area.x.saturating_add(1);
        let inner_right = self
            .area
            .x
            .saturating_add(self.area.width.saturating_sub(1));
        let inner_top = self.area.y.saturating_add(1);
        let inner_bottom = self
            .area
            .y
            .saturating_add(self.area.height.saturating_sub(1));
        if column < inner_left || column >= inner_right || row < inner_top || row >= inner_bottom {
            return None;
        }
        self.visible_log_ids
            .get(row.saturating_sub(inner_top) as usize)
            .copied()
    }
}

impl Selection {
    fn new() -> Self {
        Self {
            start: None,
            end: None,
            dragging: false,
        }
    }
    fn clear(&mut self) {
        self.start = None;
        self.end = None;
        self.dragging = false;
    }
    fn range(&self) -> Option<((u16, u16), (u16, u16))> {
        match (self.start, self.end) {
            (Some(s), Some(e)) => {
                let (r0, c0, r1, c1) = if (s.1, s.0) <= (e.1, e.0) {
                    (s.1, s.0, e.1, e.0)
                } else {
                    (e.1, e.0, s.1, s.0)
                };
                Some(((c0, r0), (c1, r1)))
            }
            _ => None,
        }
    }
}

fn extract_from_screen(lines: &[String], start: (u16, u16), end: (u16, u16)) -> String {
    let (c0, r0) = start;
    let (c1, r1) = end;
    let mut result = String::new();
    for row in r0..=r1 {
        let idx = row as usize;
        if idx >= lines.len() {
            break;
        }
        let line: Vec<char> = lines[idx].chars().collect();
        let cs = if row == r0 { c0 as usize } else { 0 };
        let ce = if row == r1 {
            (c1 as usize).min(line.len().saturating_sub(1))
        } else {
            line.len().saturating_sub(1)
        };
        for col in cs..=ce {
            if col < line.len() {
                result.push(line[col]);
            }
        }
        if row != r1 {
            result.push('\n');
        }
    }
    result
        .lines()
        .map(|l| l.trim_end())
        .collect::<Vec<_>>()
        .join("\n")
}

fn current_anim_segment(flow: &FlowLane, now_millis: u128) -> Option<FlowAnimSegment> {
    if let Some(seg) = flow
        .anim_queue
        .iter()
        .find(|seg| seg.started_ms <= now_millis && now_millis < seg.ends_ms)
    {
        return Some(*seg);
    }
    flow.anim_queue.front().copied()
}

fn should_display_flow_row(flow: &FlowLane, remote_connected: bool) -> bool {
    remote_connected || flow.closing_started_ms.is_some() || !flow.anim_queue.is_empty()
}

fn flow_direction(flow: Option<&FlowLane>, now_millis: u128) -> FlowDirection {
    if let Some(flow) = flow {
        if let Some(seg) = current_anim_segment(flow, now_millis) {
            return seg.direction;
        }
        return flow.last_direction;
    }
    FlowDirection::Forward
}

fn flow_lit_count(flow: Option<&FlowLane>, now_millis: u128, cells: usize) -> usize {
    let Some(flow) = flow else {
        return 0;
    };
    if flow.closing_started_ms.is_some() {
        return 0;
    }
    current_anim_segment(flow, now_millis)
        .map(|seg| flow_anim_lit_count(seg, now_millis).min(cells))
        .unwrap_or(0)
}

fn debug_lane(direction: Option<FlowDirection>, lit_count: usize, cells: usize) -> String {
    let mut out = String::with_capacity(cells);
    for i in 0..cells {
        let lit_here = match direction {
            Some(FlowDirection::Forward) => lit_count > 0 && i < lit_count,
            Some(FlowDirection::Backward) => lit_count > 0 && i >= cells.saturating_sub(lit_count),
            None => false,
        };
        out.push(if lit_here { '#' } else { '-' });
    }
    out
}

#[derive(Clone, Copy)]
struct DashboardMotion {
    direction: FlowDirection,
    lit: usize,
    session: Option<workspace_router::DashboardSessionKey>,
}

fn flow_topology_progress(flow: &FlowLane, now_millis: u128) -> Option<DashboardMotion> {
    let lit = flow_lit_count(Some(flow), now_millis, FLOW_ROW_CELLS);
    (lit > 0).then(|| DashboardMotion {
        direction: flow_direction(Some(flow), now_millis),
        lit,
        session: flow.dashboard_session,
    })
}

fn terminal_cell_width(text: &str) -> usize {
    UnicodeWidthStr::width(text)
}

fn pad_right_to_cell_width(text: &str, width: usize) -> String {
    format!(
        "{text}{}",
        " ".repeat(width.saturating_sub(terminal_cell_width(text)))
    )
}

fn trim_line(text: &str, max_cells: usize) -> String {
    if terminal_cell_width(text) <= max_cells {
        return text.to_string();
    }
    if max_cells <= 3 {
        return ".".repeat(max_cells);
    }

    let target_width = max_cells - 3;
    let mut kept = String::new();
    let mut width = 0usize;
    for ch in text.chars() {
        let ch_width = ch.width().unwrap_or(0);
        if width.saturating_add(ch_width) > target_width {
            break;
        }
        kept.push(ch);
        width = width.saturating_add(ch_width);
    }
    format!("{kept}...")
}

fn format_token_compact(value: u64) -> String {
    if value < 1_000 {
        return value.to_string();
    }

    let (unit, suffix) = if value >= 1_000_000_000 {
        (1_000_000_000.0, "B")
    } else if value >= 1_000_000 {
        (1_000_000.0, "M")
    } else {
        (1_000.0, "K")
    };
    let scaled = value as f64 / unit;
    let decimals = if scaled >= 100.0 { 0 } else { 1 };
    let formatted = format!("{scaled:.prec$}", prec = decimals);
    format!("{}{}", formatted.trim_end_matches(".0"), suffix)
}

fn format_usd_compact(usd: f64) -> String {
    let formatted = format!("{usd:.prec$}", prec = PRICE_DISPLAY_DECIMALS);
    let trimmed = formatted.trim_end_matches('0').trim_end_matches('.');
    if trimmed.is_empty() {
        "0".to_string()
    } else {
        trimmed.to_string()
    }
}

fn mcp_url_reveal_seconds(remaining: Duration) -> u64 {
    remaining
        .as_millis()
        .div_ceil(1_000)
        .min(MCP_URL_REVEAL_DURATION.as_secs() as u128) as u64
}

fn reveal_button_span(label: &str, palette: &Palette, hovered: bool) -> Span<'static> {
    let style = if hovered {
        Style::default()
            .fg(palette.toast_fg)
            .bg(palette.toast_bg)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default()
            .fg(palette.primary_fg)
            .bg(palette.muted_fg)
            .add_modifier(Modifier::BOLD)
    };
    Span::styled(format!(" {label} "), style)
}

fn reveal_button_hovered(
    screen_lines: &[String],
    column: u16,
    row: u16,
    ui_language: UiLanguage,
) -> bool {
    let Some(line) = screen_lines.get(row as usize) else {
        return false;
    };
    if !(line.contains("MCP Server URL") || line.contains("MCP 伺服器 URL")) {
        return false;
    }
    let label = ui_language.text("Click to reveal", "點擊顯示");
    let Some(byte_start) = line.find(label) else {
        return false;
    };
    let label_start = terminal_cell_width(&line[..byte_start]);
    let button_start = label_start.saturating_sub(1);
    let button_end = label_start + terminal_cell_width(label) + 1;
    let column = column as usize;
    (button_start..button_end).contains(&column)
}

fn post_mcp_path(message: &str) -> Option<&str> {
    let rest = message
        .strip_prefix("POST ")
        .or_else(|| message.strip_prefix("→ POST "))
        .or_else(|| message.strip_prefix("← POST "))?;
    let (path, _) = rest.split_once(' ')?;
    let mut parts = path.split('/');
    let is_mcp_path = parts.next() == Some("")
        && parts.next().is_some_and(|slug| !slug.is_empty())
        && parts.next() == Some("mcp")
        && parts.next().is_none();
    is_mcp_path.then_some(path)
}

fn mask_mcp_path_in_log(message: &str, revealed: bool) -> String {
    if revealed {
        return message.to_string();
    }
    let Some(path) = post_mcp_path(message) else {
        return message.to_string();
    };
    message.replacen(path, MCP_PATH_MASK, 1)
}

fn is_secret_log_message(message: &str) -> bool {
    message.starts_with("MCP Server URL: ")
        || message.starts_with("ngrok URL: ")
        || message.starts_with("Auto-saved ngrok static domain: ")
        || post_mcp_path(message).is_some()
}

fn mask_secret_log_message(message: &str, revealed: bool) -> String {
    if revealed {
        return message.to_string();
    }
    if message.starts_with("MCP Server URL: ") {
        return format!("MCP Server URL: {MCP_URL_MASK}");
    }
    if message.starts_with("ngrok URL: ") {
        return format!("ngrok URL: {NGROK_URL_MASK}");
    }
    if message.starts_with("Auto-saved ngrok static domain: ") {
        return format!("Auto-saved ngrok static domain: {NGROK_DOMAIN_MASK}");
    }
    mask_mcp_path_in_log(message, false)
}

fn localize_runtime_value(value: &str) -> String {
    match value {
        "Computer" => "電腦".into(),
        "Browser" => "瀏覽器".into(),
        "Both" => "兩者".into(),
        "Read & write" => "讀寫".into(),
        "Read-only" => "唯讀".into(),
        "Disable" => "停用".into(),
        "Expanded" => "展開".into(),
        "Collapsed" => "收合".into(),
        "enabled" => "已啟用".into(),
        "disabled" => "已停用".into(),
        "not active" => "未啟用".into(),
        _ => value
            .replace("launch new browser instance", "啟動新的瀏覽器執行個體")
            .replace("Chromium (supported)", "Chromium（支援）")
            .replace(
                "Not supported yet (CDP bridge for Firefox not wired)",
                "尚未支援（Firefox 的 CDP bridge 尚未接上）",
            ),
    }
}

fn localize_log_message(message: &str, ui_language: UiLanguage) -> String {
    if !ui_language.is_traditional_chinese() {
        return message.to_string();
    }

    match message {
        "No local browser found in PATH" => "在 PATH 中找不到本機瀏覽器".into(),
        "No detected browser supports remote debugging" => "偵測到的瀏覽器都不支援遠端除錯".into(),
        "No browser currently runs with remote debugging" => {
            "目前沒有瀏覽器以遠端除錯模式執行".into()
        }
        "No browser was selected before startup" => "啟動前未選取瀏覽器".into(),
        "Browser mode requires selecting a supported Chromium browser" => {
            "瀏覽器模式需要選取受支援的 Chromium 瀏覽器".into()
        }
        "No available local port in range 9222-9322 for remote debugging" => {
            "9222-9322 範圍內沒有可用的本機遠端除錯連接埠".into()
        }
        "Starting chrome-devtools-mcp..." => "正在啟動 chrome-devtools-mcp...".into(),
        "chrome-devtools-mcp started" => "chrome-devtools-mcp 已啟動".into(),
        "ChatGPT connector refresh acknowledged" => "已確認重新整理 ChatGPT Connector".into(),
        "ngrok SDK tunnel started" => "ngrok SDK 隧道已啟動".into(),
        "ngrok tunnel exited" => "ngrok 隧道已結束".into(),
        "Generated new random MCP slug" => "已產生新的隨機 MCP slug".into(),
        "Updated ngrok static domain" => "已更新 ngrok 固定網域".into(),
        "Token billing totals reset" => "已重設 Token 計費總計".into(),
        "DELETE mcp endpoint: stateless reset" => "DELETE mcp endpoint：無狀態重設".into(),
        _ => {
            for (prefix, localized_prefix, localize_value) in [
                (
                    "MCP Server started on port ",
                    "MCP 伺服器已啟動，連接埠 ",
                    false,
                ),
                ("MCP Server URL: ", "MCP 伺服器 URL：", false),
                ("ngrok URL: ", "ngrok URL：", false),
                (
                    "Auto-saved ngrok static domain: ",
                    "已自動儲存 ngrok 固定網域：",
                    false,
                ),
                (
                    "Saved ngrok authtoken to ",
                    "已儲存 ngrok authtoken 至 ",
                    false,
                ),
                ("Saved ngrok domain to ", "已儲存 ngrok 網域至 ", false),
                ("Selected browser: ", "選取的瀏覽器：", false),
                (
                    "Selected browser remote debugging: ",
                    "選取瀏覽器的遠端除錯：",
                    true,
                ),
                ("UI language: ", "介面語言：", true),
                ("Mode: ", "模式：", true),
                ("Tool mode: ", "工具模式：", true),
                ("Widget detail mode: ", "Widget 詳細模式：", true),
                (
                    "Set CatDesk as co-author: ",
                    "將 CatDesk 設為共同作者：",
                    true,
                ),
                ("Local browsers: ", "本機瀏覽器：", false),
                ("Remote debugging supported: ", "支援遠端除錯：", false),
                ("Remote debugging active: ", "已啟用遠端除錯：", false),
                ("Using browser: ", "使用瀏覽器：", true),
                (
                    "Failed to create user data dir ",
                    "無法建立使用者資料目錄 ",
                    false,
                ),
                ("Failed to bind port ", "無法綁定連接埠 ", false),
                ("Exported logs to ", "紀錄已匯出至 ", false),
                ("Failed to export logs: ", "紀錄匯出失敗：", false),
                (
                    "Failed to persist app state: ",
                    "無法儲存應用程式狀態：",
                    false,
                ),
                ("ngrok tunnel failed: ", "ngrok 隧道失敗：", false),
                (
                    "ngrok tunnel join failed: ",
                    "ngrok 隧道結束等待失敗：",
                    false,
                ),
                ("chrome-devtools-mcp: ", "chrome-devtools-mcp：", false),
                ("ngrok: ", "ngrok：", false),
            ] {
                if let Some(rest) = message.strip_prefix(prefix) {
                    let rest = if localize_value {
                        localize_runtime_value(rest)
                    } else {
                        rest.to_string()
                    };
                    return format!("{localized_prefix}{rest}");
                }
            }

            if let Some(rest) = message.strip_prefix("Selected browser ")
                && let Some(browser) =
                    rest.strip_suffix(" is not supported yet for chrome-devtools-mcp")
            {
                return format!("選取的瀏覽器 {browser} 尚未支援 chrome-devtools-mcp");
            }
            if let Some(rest) = message.strip_prefix("Failed to launch ")
                && let Some((browser, error)) = rest.split_once(" with remote debugging: ")
            {
                return format!("無法以遠端除錯模式啟動 {browser}：{error}");
            }
            if let Some(rest) = message.strip_prefix("Launched ")
                && let Some((browser, target)) = rest.split_once(" with remote debugging on ")
            {
                return format!("已以遠端除錯模式啟動 {browser}，位置 {target}");
            }
            if let Some(rest) = message.strip_prefix("Remote debugging ready for ")
                && let Some((browser, target)) = rest.split_once(" at ")
            {
                return format!("{browser} 的遠端除錯已就緒，位置 {target}");
            }
            if let Some(rest) = message.strip_prefix("Remote debugging endpoint for ")
                && let Some(browser) = rest.strip_suffix(" did not become ready in time")
            {
                return format!("{browser} 的遠端除錯端點未能及時就緒");
            }
            if let Some(rest) = message.strip_prefix("Browser: ") {
                return format!(
                    "瀏覽器：{}",
                    localize_runtime_value(rest)
                        .replace(" (binary: ", "（執行檔：")
                        .replace(", path: ", "，路徑：")
                        .replace(", support: ", "，支援：")
                        .replace(", remote debug flag: ", "，遠端除錯參數：")
                        .replace(", remote debug active: ", "，遠端除錯啟用：")
                        .replace(", pid: ", "，PID：")
                );
            }

            message
                .replace("parse error", "解析錯誤")
                .replace("invalid request", "無效請求")
                .replace("invalid-request", "無效請求")
                .replace("validation-error", "驗證錯誤")
                .replace("non-request JSON-RPC", "非請求 JSON-RPC")
                .replace("stateless reset", "無狀態重設")
        }
    }
}

fn secret_log_copy_value(message: &str) -> Option<String> {
    message
        .strip_prefix("MCP Server URL: ")
        .or_else(|| message.strip_prefix("ngrok URL: "))
        .or_else(|| message.strip_prefix("Auto-saved ngrok static domain: "))
        .map(str::to_string)
}

fn wrap_log_message(message: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut wrapped = Vec::new();
    for logical_line in message.split('\n') {
        if logical_line.is_empty() {
            wrapped.push(String::new());
            continue;
        }
        let chars = logical_line.chars().collect::<Vec<_>>();
        let mut start = 0usize;
        while start < chars.len() {
            let mut end = start;
            let mut used_width = 0usize;
            while end < chars.len() {
                let ch_width = chars[end].width().unwrap_or(0);
                if used_width.saturating_add(ch_width) > width {
                    break;
                }
                used_width = used_width.saturating_add(ch_width);
                end += 1;
            }

            if end == chars.len() {
                wrapped.push(chars[start..].iter().collect());
                break;
            }
            if end == start {
                end += 1;
            }

            let split = if chars.get(end).is_some_and(|ch| ch.is_whitespace()) {
                end
            } else {
                chars[start..end]
                    .iter()
                    .rposition(|ch| ch.is_whitespace())
                    .filter(|offset| *offset > 0)
                    .map(|offset| start + offset)
                    .unwrap_or(end)
            };
            let line = chars[start..split]
                .iter()
                .collect::<String>()
                .trim_end()
                .to_string();
            wrapped.push(line);
            start = split;
            while start < chars.len() && chars[start].is_whitespace() {
                start += 1;
            }
        }
    }
    if wrapped.is_empty() {
        wrapped.push(String::new());
    }
    wrapped
}

fn format_log_export_filename(now: time::OffsetDateTime) -> std::io::Result<String> {
    let stamp = now
        .format(time::macros::format_description!(
            "[year][month][day]-[hour][minute][second]"
        ))
        .map_err(std::io::Error::other)?;
    let offset_seconds = now.offset().whole_seconds();
    let offset_suffix = if offset_seconds == 0 {
        "Z".to_string()
    } else {
        let sign = if offset_seconds < 0 { '-' } else { '+' };
        let absolute = offset_seconds.unsigned_abs();
        let hours = absolute / 3600;
        let minutes = (absolute % 3600) / 60;
        format!("{sign}{hours:02}{minutes:02}")
    };
    Ok(format!(
        "catdesk-{stamp}-{:03}{offset_suffix}.log",
        now.millisecond()
    ))
}

fn export_logs_to_dir(
    logs: &[LogEntry],
    directory: &std::path::Path,
) -> std::io::Result<std::path::PathBuf> {
    std::fs::create_dir_all(directory)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700))?;
    }

    let now = local_now();
    let path = directory.join(format_log_export_filename(now)?);
    let mut file = std::fs::File::create(&path)?;
    for entry in logs {
        let message = mask_secret_log_message(&entry.message, false);
        writeln!(file, "{} {:5} {}", entry.time, entry.level, message)?;
    }
    file.flush()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(path)
}

fn export_logs(logs: &[LogEntry]) -> std::io::Result<std::path::PathBuf> {
    export_logs_to_dir(logs, &user_home_dir()?.join(".catdesk").join("logs"))
}

fn mcp_url_reveal_bar_segments(remaining: Duration) -> (String, String) {
    let total_millis = MCP_URL_REVEAL_DURATION.as_millis();
    let remaining_millis = remaining.as_millis().min(total_millis);
    let lit = remaining_millis
        .saturating_mul(MCP_URL_REVEAL_BAR_CELLS as u128)
        .div_ceil(total_millis) as usize;
    (
        "━".repeat(lit.min(MCP_URL_REVEAL_BAR_CELLS)),
        "─".repeat(MCP_URL_REVEAL_BAR_CELLS.saturating_sub(lit)),
    )
}

fn formatted_usage_values(usage: &UsageTotals, cost_usd: f64) -> [String; 5] {
    [
        format_token_compact(usage.tool_input_tokens),
        format_token_compact(usage.tool_output_tokens),
        format_token_compact(usage.total_tokens),
        format_token_compact(usage.tool_call_count),
        format_usd_compact(cost_usd),
    ]
}

#[derive(Clone, Debug)]
struct UsageAnimationFrame {
    usage: UsageTotals,
    cost_usd: f64,
    has_priced_tokens: bool,
    has_unpriced_tokens: bool,
}

#[derive(Clone, Debug, Default)]
struct UsageAnimationRow {
    initialized: bool,
    from_usage: UsageTotals,
    target_usage: UsageTotals,
    from_cost_usd: f64,
    target_cost_usd: f64,
    started_at: Option<Instant>,
}

impl UsageAnimationRow {
    fn sample_values(&self, now: Instant) -> (UsageTotals, f64) {
        if !self.initialized {
            return (UsageTotals::default(), 0.0);
        }

        let progress = self
            .started_at
            .map(|started_at| {
                (now.saturating_duration_since(started_at).as_secs_f64()
                    / USAGE_COUNT_ANIM_DURATION.as_secs_f64())
                .clamp(0.0, 1.0)
            })
            .unwrap_or(1.0);
        let eased = 1.0 - (1.0 - progress).powi(3);
        let lerp_u64 = |from: u64, target: u64| -> u64 {
            if target >= from {
                from.saturating_add(((target - from) as f64 * eased).round() as u64)
            } else {
                from.saturating_sub(((from - target) as f64 * eased).round() as u64)
            }
        };

        (
            UsageTotals {
                tool_input_tokens: lerp_u64(
                    self.from_usage.tool_input_tokens,
                    self.target_usage.tool_input_tokens,
                ),
                tool_output_tokens: lerp_u64(
                    self.from_usage.tool_output_tokens,
                    self.target_usage.tool_output_tokens,
                ),
                total_tokens: lerp_u64(
                    self.from_usage.total_tokens,
                    self.target_usage.total_tokens,
                ),
                tool_call_count: lerp_u64(
                    self.from_usage.tool_call_count,
                    self.target_usage.tool_call_count,
                ),
            },
            self.from_cost_usd + (self.target_cost_usd - self.from_cost_usd) * eased,
        )
    }

    fn update(&mut self, summary: &UsageSummary, now: Instant) -> UsageAnimationFrame {
        let target_usage = &summary.totals;
        let target_cost_usd = summary.estimate.usd;
        let has_priced_tokens = summary.estimate.unpriced_tokens < target_usage.total_tokens;
        let has_unpriced_tokens = summary.estimate.unpriced_tokens > 0;
        if !self.initialized {
            self.initialized = true;
            self.from_usage = target_usage.clone();
            self.target_usage = target_usage.clone();
            self.from_cost_usd = target_cost_usd;
            self.target_cost_usd = target_cost_usd;
            return UsageAnimationFrame {
                usage: target_usage.clone(),
                cost_usd: target_cost_usd,
                has_priced_tokens,
                has_unpriced_tokens,
            };
        }

        let target_changed = target_usage != &self.target_usage
            || (target_cost_usd - self.target_cost_usd).abs() > f64::EPSILON;
        if target_changed {
            let decreased = target_usage.tool_input_tokens < self.target_usage.tool_input_tokens
                || target_usage.tool_output_tokens < self.target_usage.tool_output_tokens
                || target_usage.total_tokens < self.target_usage.total_tokens
                || target_usage.tool_call_count < self.target_usage.tool_call_count
                || target_cost_usd + f64::EPSILON < self.target_cost_usd;

            if decreased {
                self.from_usage = target_usage.clone();
                self.target_usage = target_usage.clone();
                self.from_cost_usd = target_cost_usd;
                self.target_cost_usd = target_cost_usd;
                self.started_at = None;
            } else {
                let (current_usage, current_cost_usd) = self.sample_values(now);
                self.from_usage = current_usage;
                self.target_usage = target_usage.clone();
                self.from_cost_usd = current_cost_usd;
                self.target_cost_usd = target_cost_usd;
                self.started_at = Some(now);
            }
        }

        let (usage, cost_usd) = self.sample_values(now);
        if self.started_at.is_some_and(|started_at| {
            now.saturating_duration_since(started_at) >= USAGE_COUNT_ANIM_DURATION
        }) {
            self.from_usage = self.target_usage.clone();
            self.from_cost_usd = self.target_cost_usd;
            self.started_at = None;
        }

        UsageAnimationFrame {
            usage,
            cost_usd,
            has_priced_tokens,
            has_unpriced_tokens,
        }
    }
}

#[derive(Debug, Default)]
struct UsageAnimationState {
    session: UsageAnimationRow,
    all_time: UsageAnimationRow,
}

impl UsageAnimationState {
    fn frames(
        &mut self,
        session_usage: &UsageSummary,
        all_time_usage: &UsageSummary,
        now: Instant,
    ) -> (UsageAnimationFrame, UsageAnimationFrame) {
        (
            self.session.update(session_usage, now),
            self.all_time.update(all_time_usage, now),
        )
    }
}

fn usage_value_spans(value: &str, width: usize, base_color: Color) -> Vec<Span<'static>> {
    vec![Span::styled(
        format!("{value:<width$}"),
        Style::default().fg(base_color).add_modifier(Modifier::BOLD),
    )]
}

fn usage_line(
    frame: &UsageAnimationFrame,
    status_label: Span<'static>,
    palette: &Palette,
    value_widths: &[usize; 5],
    ui_language: UiLanguage,
) -> Line<'static> {
    let annotation_style = Style::default().fg(palette.muted_fg);
    let label_style = Style::default().fg(palette.muted_fg);
    let values = formatted_usage_values(&frame.usage, frame.cost_usd);

    let mut spans = vec![status_label, Span::styled("↓", label_style)];
    spans.extend(usage_value_spans(
        &values[0],
        value_widths[0],
        palette.secondary_fg,
    ));
    spans.push(Span::styled(
        ui_language.text(" (tool input, llm output)", "（工具輸入、LLM 輸出）"),
        annotation_style,
    ));
    spans.push(Span::raw("  "));
    spans.push(Span::styled("↑", label_style));
    spans.extend(usage_value_spans(
        &values[1],
        value_widths[1],
        palette.secondary_fg,
    ));
    spans.push(Span::raw("  "));
    spans.push(Span::styled("Σ", label_style));
    spans.extend(usage_value_spans(
        &values[2],
        value_widths[2],
        palette.secondary_fg,
    ));
    spans.push(Span::raw("  "));
    spans.push(Span::styled("ƒ", label_style));
    spans.extend(usage_value_spans(
        &values[3],
        value_widths[3],
        palette.secondary_fg,
    ));
    spans.push(Span::raw("  "));
    if frame.has_unpriced_tokens && !frame.has_priced_tokens {
        spans.push(Span::styled(
            ui_language.text("Unpriced", "未估價"),
            annotation_style,
        ));
    } else {
        spans.push(Span::styled("$", label_style));
        spans.extend(usage_value_spans(
            &values[4],
            value_widths[4],
            palette.success_fg,
        ));
        if frame.has_unpriced_tokens {
            spans.push(Span::styled(
                ui_language.text("+ unpriced", "+ 未估價"),
                annotation_style,
            ));
        }
    }

    Line::from(spans)
}

fn center_dashboard_detail(
    mut line: Line<'static>,
    center_x: usize,
    available_width: usize,
) -> Line<'static> {
    let width = line.width();
    let left = center_x
        .saturating_sub(width.div_ceil(2))
        .min(available_width.saturating_sub(width));
    line.spans.insert(0, Span::raw(" ".repeat(left)));
    line
}

fn dashboard_tool_line(
    text: &str,
    style: Style,
    center_x: usize,
    columns: &std::ops::Range<usize>,
) -> Line<'static> {
    let width = columns.len();
    let text = trim_line(text, width);
    let mut line = center_dashboard_detail(
        Line::styled(text, style),
        center_x.saturating_sub(columns.start),
        width,
    );
    line.spans.insert(0, Span::raw(" ".repeat(columns.start)));
    line
}

fn format_last_tool_call_elapsed(last_tool_call_ms: Option<u128>, now_millis: u128) -> String {
    let Some(last_tool_call_ms) = last_tool_call_ms else {
        return "--".to_string();
    };
    let elapsed_ms = now_millis.saturating_sub(last_tool_call_ms);
    if elapsed_ms > 99_000 {
        "99+ s".to_string()
    } else {
        format!("{:.1} s", elapsed_ms as f64 / 1_000.0)
    }
}

fn flow_telemetry_line(
    usage: Option<&UsageSummary>,
    request_count: u64,
    last_tool_call_ms: Option<u128>,
    now_millis: u128,
    palette: &Palette,
) -> Line<'static> {
    let label_style = Style::default().fg(palette.muted_fg);
    let value_style = Style::default()
        .fg(palette.secondary_fg)
        .add_modifier(Modifier::BOLD);
    let price_style = Style::default()
        .fg(palette.success_fg)
        .add_modifier(Modifier::BOLD);
    let meta_value_style = Style::default().fg(palette.title_fg);

    let input = usage
        .map(|usage| format_token_compact(usage.totals.tool_input_tokens))
        .unwrap_or_else(|| "--".to_string());
    let output = usage
        .map(|usage| format_token_compact(usage.totals.tool_output_tokens))
        .unwrap_or_else(|| "--".to_string());
    let cost = usage
        .map(|usage| {
            if usage.estimate.unpriced_tokens > 0 {
                "?".to_string()
            } else {
                format_usd_compact(usage.estimate.usd)
            }
        })
        .unwrap_or_else(|| "--".to_string());
    let elapsed = format_last_tool_call_elapsed(last_tool_call_ms, now_millis);

    let input_field = format!("{input:<FLOW_TELEMETRY_TOKEN_WIDTH$}");
    let output_field = format!("{output:<FLOW_TELEMETRY_TOKEN_WIDTH$}");
    let cost_field = format!("{cost:<FLOW_TELEMETRY_COST_WIDTH$}");
    let request_field = format!("{request_count:<FLOW_TELEMETRY_REQUEST_WIDTH$}");
    let elapsed_field = format!("{elapsed:>FLOW_TELEMETRY_ELAPSED_WIDTH$}");

    let usage_style = if usage.is_some() {
        value_style
    } else {
        label_style
    };
    let cost_style = if usage.is_some_and(|usage| usage.estimate.unpriced_tokens == 0) {
        price_style
    } else {
        label_style
    };

    Line::from(vec![
        Span::styled("↓", label_style),
        Span::styled(input_field, usage_style),
        Span::raw("  "),
        Span::styled("↑", label_style),
        Span::styled(output_field, usage_style),
        Span::raw("  "),
        Span::styled("$", label_style),
        Span::styled(cost_field, cost_style),
        Span::raw("  "),
        Span::styled("⟨Req ", label_style),
        Span::styled(request_field, meta_value_style),
        Span::styled("· ", label_style),
        Span::styled(elapsed_field, meta_value_style),
        Span::styled("⟩", label_style),
    ])
}

fn flow_phase(flow: &FlowLane, now_millis: u128) -> &'static str {
    if flow.closing_started_ms.is_some() {
        return "close";
    }
    if let Some(seg) = current_anim_segment(flow, now_millis) {
        return match seg.kind {
            FlowAnimKind::Turn => "turn",
            FlowAnimKind::Move => match seg.direction {
                FlowDirection::Forward => "request",
                FlowDirection::Backward => "response",
            },
        };
    }
    "idle"
}

fn latest_flow_action(flow: &FlowLane) -> String {
    flow.events
        .iter()
        .rev()
        .find_map(|event| {
            if let Some(tool) = event.strip_prefix("tools/call:") {
                if tool.is_empty() {
                    None
                } else {
                    Some(tool.to_string())
                }
            } else if event.is_empty() {
                None
            } else {
                Some(event.clone())
            }
        })
        .unwrap_or_else(|| "unknown".to_string())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FlowPhaseStepState {
    Future,
    Pending,
    Complete,
}

struct FlowPhaseStepView {
    label: String,
    state: FlowPhaseStepState,
}

struct FlowPhaseView {
    title: &'static str,
    complete: bool,
    steps: Vec<FlowPhaseStepView>,
}

fn flow_event_pending(flow: &FlowLane, event: &str, now_millis: u128) -> bool {
    current_anim_segment(flow, now_millis).is_some() && latest_flow_action(flow) == event
}

fn flow_phase_step_view(
    flow: Option<&FlowLane>,
    event: &str,
    label: String,
    complete: bool,
    now_millis: u128,
) -> FlowPhaseStepView {
    let state = if complete {
        FlowPhaseStepState::Complete
    } else if flow.is_some_and(|flow| flow_event_pending(flow, event, now_millis)) {
        FlowPhaseStepState::Pending
    } else {
        FlowPhaseStepState::Future
    };
    FlowPhaseStepView { label, state }
}

fn flow_phase_views(
    flow: Option<&FlowLane>,
    mode: ShowDetailMode,
    ui_language: UiLanguage,
    now_millis: u128,
) -> Vec<FlowPhaseView> {
    let discover_complete = flow.is_some_and(|flow| flow.bootstrap_progress.discover_complete);
    let tools_list_complete = flow.is_some_and(|flow| flow.bootstrap_progress.tools_list_complete);
    let mut phases = vec![FlowPhaseView {
        title: ui_language.text("Connecting", "連線中"),
        complete: discover_complete && tools_list_complete,
        steps: vec![
            flow_phase_step_view(
                flow,
                "server/discover",
                "discover".to_string(),
                discover_complete,
                now_millis,
            ),
            flow_phase_step_view(
                flow,
                "tools/list",
                "tools/list".to_string(),
                tools_list_complete,
                now_millis,
            ),
        ],
    }];

    if mode != ShowDetailMode::Disable {
        let steps = flow
            .map(|flow| {
                flow.bootstrap_progress
                    .expected_widgets
                    .iter()
                    .map(|widget| {
                        let event = format!("resources/read:{}", widget.tool_name);
                        flow_phase_step_view(
                            Some(flow),
                            &event,
                            widget.label.clone(),
                            flow.bootstrap_progress
                                .loaded_widget_tool_names
                                .contains(&widget.tool_name),
                            now_millis,
                        )
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let complete = flow.is_some_and(|flow| {
            flow.bootstrap_progress.tools_list_complete
                && flow.bootstrap_progress.widgets_complete()
        });
        phases.push(FlowPhaseView {
            title: ui_language.text("Loading widgets", "載入 Widget"),
            complete,
            steps,
        });
    }

    phases
}

fn flow_phase_status_label(phase: &FlowPhaseView) -> Option<String> {
    if phase.complete {
        return Some("✓".to_string());
    }
    if let Some(step) = phase
        .steps
        .iter()
        .find(|step| step.state == FlowPhaseStepState::Pending)
    {
        return Some(step.label.clone());
    }
    phase
        .steps
        .iter()
        .rev()
        .find(|step| step.state == FlowPhaseStepState::Complete)
        .map(|step| step.label.clone())
}

fn flow_phase_lines(
    flow: Option<&FlowLane>,
    mode: ShowDetailMode,
    palette: &Palette,
    status_style: Style,
    ui_language: UiLanguage,
    now_millis: u128,
) -> Vec<Line<'static>> {
    const TITLE_STATUS_GAP: usize = 4;
    const STATUS_ANIM_GAP: usize = 4;
    let phases = flow_phase_views(flow, mode, ui_language, now_millis);
    let title_width = phases
        .iter()
        .enumerate()
        .map(|(phase_index, phase)| {
            format!(
                "    {} {}  {}",
                ui_language.text("Phase", "階段"),
                phase_index + 1,
                phase.title
            )
        })
        .map(|title| terminal_cell_width(&title))
        .max()
        .unwrap_or(0);
    let status_width = phases
        .iter()
        .flat_map(|phase| {
            std::iter::once("✓".to_string())
                .chain(phase.steps.iter().map(|step| step.label.clone()))
                .map(|status| terminal_cell_width(&format!("[{status}]")))
        })
        .max()
        .unwrap_or(0);
    let pending_style = Style::default()
        .fg(palette.info_fg)
        .add_modifier(Modifier::BOLD);
    let complete_style = Style::default()
        .fg(palette.success_fg)
        .add_modifier(Modifier::BOLD);
    let future_style = Style::default().fg(palette.muted_fg);
    let label_style = Style::default().fg(palette.primary_fg);

    phases
        .iter()
        .enumerate()
        .map(|(phase_index, phase)| {
            let title = format!(
                "    {} {}  {}",
                ui_language.text("Phase", "階段"),
                phase_index + 1,
                phase.title
            );
            let title_padding = title_width.saturating_sub(terminal_cell_width(&title));
            let status_text = flow_phase_status_label(phase)
                .map(|label| format!("[{label}]"))
                .unwrap_or_default();
            let status_padding = status_width.saturating_sub(terminal_cell_width(&status_text));
            let mut spans = vec![
                Span::styled(title, label_style),
                Span::styled(" ".repeat(title_padding + TITLE_STATUS_GAP), future_style),
                Span::styled(status_text, status_style),
                Span::styled(" ".repeat(status_padding + STATUS_ANIM_GAP), future_style),
            ];
            for (step_offset, step) in phase.steps.iter().enumerate() {
                if step_offset > 0 {
                    spans.push(Span::raw(" "));
                }
                match step.state {
                    FlowPhaseStepState::Future => {
                        spans.push(Span::styled("✧", future_style));
                    }
                    FlowPhaseStepState::Pending => {
                        spans.push(Span::styled("✧", pending_style));
                    }
                    FlowPhaseStepState::Complete => {
                        spans.push(Span::styled("✦", complete_style));
                    }
                }
            }
            Line::from(spans)
        })
        .collect()
}

fn flow_bootstrap_complete(flow: &FlowLane) -> bool {
    flow.bootstrap_progress.is_complete()
}

fn flow_bootstrap_status_visible(flow: &FlowLane, now_millis: u128) -> bool {
    if !flow_bootstrap_complete(flow) {
        return true;
    }
    if current_anim_segment(flow, now_millis).is_some() {
        return true;
    }
    flow.bootstrap_status_close_deadline_ms
        .is_some_and(|deadline| now_millis < deadline)
}

fn flow_bootstrap_countdown_remaining_seconds(flow: &FlowLane, now_millis: u128) -> Option<u128> {
    let deadline = flow.bootstrap_status_close_deadline_ms?;
    if now_millis >= deadline {
        return Some(0);
    }
    Some((deadline.saturating_sub(now_millis) + 999) / 1000)
}

fn active_bootstrap_status_flow<'a>(app: &'a AppState, now_millis: u128) -> Option<&'a FlowLane> {
    app.flows.iter().find(|flow| {
        should_display_flow_row(flow, app.remote_connected)
            && flow.bootstrap_status_active
            && flow.closing_started_ms.is_none()
            && flow_bootstrap_status_visible(flow, now_millis)
    })
}

fn should_show_connect_guide(app: &AppState, now_millis: u128) -> bool {
    let both_running = app.server_running && app.tunnel_is_running();
    let has_url = app.public_url.is_some();
    let visible_flow_count = app
        .flows
        .iter()
        .filter(|flow| should_display_flow_row(flow, app.remote_connected))
        .count() as u16;
    let within_connect_grace = app
        .last_remote_activity_ms
        .map(|t| now_millis.saturating_sub(t) < REMOTE_CONNECT_UI_GRACE_MS)
        .unwrap_or(false);
    !app.is_returning_user
        && both_running
        && has_url
        && !app.remote_connected
        && visible_flow_count == 0
        && !within_connect_grace
}

fn flow_bootstrap_status_lines(
    app: &AppState,
    flow: &FlowLane,
    palette: &Palette,
    area: Rect,
    now_millis: u128,
) -> Vec<Line<'static>> {
    let action_label = latest_flow_action(flow);
    let bootstrap_complete = flow_bootstrap_complete(flow);
    let ui_language = app.ui_language;
    let header_title = if bootstrap_complete {
        ui_language.text("Bootstrap completed", "初始化完成")
    } else {
        ui_language.text("Connector bootstrap in progress", "Connector 初始化進行中")
    };
    let topology = dashboard_topology_lines(
        app,
        palette,
        area,
        flow_topology_progress(flow, now_millis),
    );
    let width = usize::from(area.width);
    let call_text = trim_line(&action_label, FLOW_ROW_CELLS.min(width));

    let mut lines = vec![
        Line::from(Span::styled(
            format!("  {header_title}"),
            Style::default()
                .fg(palette.title_fg)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        center_dashboard_detail(
            Line::styled(
                call_text,
                Style::default().fg(palette.info_fg).add_modifier(Modifier::BOLD),
            ),
            topology.center_x,
            width,
        ),
    ];
    lines.extend(topology.lines);
    lines.push(Line::from(""));
    lines.extend(flow_phase_lines(
        Some(flow),
        app.show_detail_mode,
        palette,
        Style::default()
            .fg(palette.info_fg)
            .add_modifier(Modifier::BOLD),
        ui_language,
        now_millis,
    ));
    lines.push(Line::from(""));

    let footer_text = if bootstrap_complete && current_anim_segment(flow, now_millis).is_none() {
        match flow_bootstrap_countdown_remaining_seconds(flow, now_millis) {
            Some(0) => ui_language.text("Completed.", "已完成。").to_string(),
            Some(seconds) => {
                if ui_language.is_traditional_chinese() {
                    format!("已完成，{seconds} 秒後關閉...")
                } else {
                    format!("Completed. Closing in {seconds}s...")
                }
            }
            None => ui_language.text("Completed.", "已完成。").to_string(),
        }
    } else {
        ui_language
            .text(
                "Auto closes after bootstrap is completed.",
                "初始化完成後會自動關閉。",
            )
            .to_string()
    };
    lines.push(Line::from(Span::styled(
        format!("  {footer_text}"),
        Style::default().fg(palette.muted_fg),
    )));
    lines
}

fn build_animation_snapshot(app: &AppState) -> Vec<String> {
    if app.flows.is_empty() {
        return Vec::new();
    }
    let now_millis = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let mut rows = Vec::new();
    for flow in app
        .flows
        .iter()
        .filter(|flow| should_display_flow_row(flow, app.remote_connected))
    {
        let latest_action = latest_flow_action(flow);
        let closing = flow.closing_started_ms.is_some();
        let lane_active = closing
            || !flow.anim_queue.is_empty()
            || (app.server_running && app.tunnel_is_running() && app.remote_connected);
        let direction = Some(flow_direction(Some(flow), now_millis)).filter(|_| lane_active);
        let phase = flow_phase(flow, now_millis);
        let lit = flow_lit_count(Some(flow), now_millis, FLOW_ROW_CELLS);
        let lane = debug_lane(direction, lit, FLOW_ROW_CELLS);
        rows.push(format!(
            "flow {} phase={:<8} tool={:<16} Your computer {} ChatGPT Web (via {})",
            flow.short_id, phase, latest_action, lane, app.tunnel_provider.label()
        ));
    }
    if rows.is_empty() {
        return Vec::new();
    }
    rows
}

#[cfg(target_os = "macos")]
fn clipboard_copy(text: &str) -> bool {
    let mut child = match std::process::Command::new("/usr/bin/pbcopy")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(_) => return false,
    };

    let Some(mut stdin) = child.stdin.take() else {
        let _ = child.wait();
        return false;
    };

    if stdin.write_all(text.as_bytes()).is_err() {
        drop(stdin);
        let _ = child.wait();
        return false;
    }

    drop(stdin);

    match child.wait() {
        Ok(status) => status.success(),
        Err(_) => false,
    }
}

#[cfg(target_os = "windows")]
fn clipboard_copy(text: &str) -> bool {
    let mut child = match std::process::Command::new("clip.exe")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(_) => return false,
    };

    let Some(mut stdin) = child.stdin.take() else {
        let _ = child.wait();
        return false;
    };

    if stdin.write_all(text.as_bytes()).is_err() {
        drop(stdin);
        let _ = child.wait();
        return false;
    }

    drop(stdin);

    match child.wait() {
        Ok(status) => status.success(),
        Err(_) => false,
    }
}

#[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
fn clipboard_copy(text: &str) -> bool {
    use base64::Engine as _;

    let encoded = base64::engine::general_purpose::STANDARD.encode(text.as_bytes());
    let mut out = stdout();
    write!(out, "\x1b]52;c;{encoded}\x07")
        .and_then(|_| out.flush())
        .is_ok()
}

#[cfg(target_os = "macos")]
fn clipboard_paste() -> Option<String> {
    let output = std::process::Command::new("/usr/bin/pbpaste")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout)
        .ok()
        .filter(|text| !text.is_empty())
}

#[cfg(target_os = "windows")]
fn clipboard_paste() -> Option<String> {
    let output = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-Command", "Get-Clipboard -Raw"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout)
        .ok()
        .filter(|text| !text.is_empty())
}

#[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
fn clipboard_paste() -> Option<String> {
    const CLIPBOARD_COMMANDS: &[(&str, &[&str])] = &[
        ("wl-paste", &["-n"]),
        ("xclip", &["-selection", "clipboard", "-o"]),
        ("xsel", &["--clipboard", "--output"]),
    ];

    for (program, args) in CLIPBOARD_COMMANDS {
        let output = match std::process::Command::new(program)
            .args(*args)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .output()
        {
            Ok(output) if output.status.success() => output,
            _ => continue,
        };

        if let Ok(text) = String::from_utf8(output.stdout) {
            if !text.is_empty() {
                return Some(text);
            }
        }
    }

    None
}

fn key_is_clipboard_paste(key: &crossterm::event::KeyEvent) -> bool {
    matches!(key.code, KeyCode::Insert) && key.modifiers.contains(KeyModifiers::SHIFT)
        || matches!(key.code, KeyCode::Char(c) if c.eq_ignore_ascii_case(&'v'))
            && key.modifiers.contains(KeyModifiers::CONTROL)
}

fn text_input_key_is_cancel(code: KeyCode) -> bool {
    matches!(code, KeyCode::Esc)
}

fn normalize_ngrok_authtoken_input(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    let parts: Vec<&str> = trimmed.split_whitespace().collect();
    if let Some(idx) = parts.iter().position(|part| *part == "add-authtoken") {
        if let Some(token) = parts.get(idx + 1) {
            return token.trim_matches(['"', '\'']).to_string();
        }
    }

    trimmed.to_string()
}

fn drain_server_ui_events(app: &mut AppState, ui_events: &mut UnboundedReceiver<ServerUiEvent>) {
    while let Ok(event) = ui_events.try_recv() {
        app.apply_server_ui_event(event);
    }
}

// ── Main ────────────────────────────────────────────────────

fn parse_terminal_profile_choice(input: &str) -> Option<bool> {
    match input.trim().to_ascii_lowercase().as_str() {
        "" | "y" | "yes" => Some(true),
        "n" | "no" => Some(false),
        _ => None,
    }
}

fn prompt_macos_terminal_profile() -> std::io::Result<bool> {
    loop {
        println!("CatDesk can apply its Terminal.app profile for the best TUI appearance.");
        print!("Use the CatDesk Terminal.app profile? [Y/n]: ");
        std::io::stdout().flush()?;

        let mut input = String::new();
        std::io::stdin().read_line(&mut input)?;
        if let Some(enabled) = parse_terminal_profile_choice(&input) {
            return Ok(enabled);
        }
        eprintln!("Please answer y/yes or n/no.");
    }
}

fn macos_terminal_profile_enabled() -> std::io::Result<bool> {
    if !macos_terminal::should_prompt_for_terminal_profile() {
        return Ok(true);
    }
    if let Some(enabled) = load_macos_terminal_profile()? {
        return Ok(enabled);
    }

    let enabled = prompt_macos_terminal_profile()?;
    save_macos_terminal_profile(enabled)?;
    Ok(enabled)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    if std::env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new(workspace_tools::SEARCH_WORKER_ARG))
    {
        return workspace_tools::run_search_worker().map_err(Into::into);
    }

    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let launch = match launch_args::parse(&args) {
        Ok(launch_args::Launch::Help) => {
            println!("{}", launch_args::USAGE);
            return Ok(());
        }
        Ok(launch) => launch,
        Err(error) => {
            eprintln!("{error}\n\n{}", launch_args::USAGE);
            std::process::exit(2);
        }
    };
    let result = run_catdesk(launch);
    if matches!(launch, launch_args::Launch::Headless { .. })
        && let Err(error) = &result
    {
        eprintln!("CatDesk: {error}");
        std::process::exit(1);
    }
    result
}

#[tokio::main]
async fn run_catdesk(launch: launch_args::Launch) -> Result<(), Box<dyn std::error::Error>> {
    // rustls 0.23 refuses to pick a process-level CryptoProvider when more than
    // one provider feature is enabled, and panics on first use. Both end up
    // enabled here through feature unification: ngrok requires aws-lc-rs, while
    // reqwest's rustls-tls pulls in ring. Install one explicitly instead of
    // relying on automatic selection. aws-lc-rs is chosen because ngrok already
    // requires it, so it is always present.
    //
    // An error means a provider was already installed, which is equally fine.
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();

    if let launch_args::Launch::BackgroundRouter { local_only } = launch {
        let default_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |panic| {
            let pid = std::process::id();
            if let Err(error) =
                append_router_event("router-panic", &format!("pid={pid} error={panic}"))
            {
                eprintln!("Could not write Router log: {error}");
            }
            default_hook(panic);
        }));
        let result = run_background_router(local_only).await;
        if let Err(error) = &result {
            let pid = std::process::id();
            let detail = router_error_chain(error.as_ref());
            record_router_event("router-error", format!("pid={pid} error={detail}")).await;
        }
        return result;
    }

    if let launch_args::Launch::Headless {
        mode,
        access,
        local_only,
    } = launch
    {
        return headless::run(mode, access, local_only).await.map_err(Into::into);
    }

    let terminal_profile_enabled = macos_terminal_profile_enabled()?;
    match macos_terminal::maybe_relaunch_in_terminal_profile(terminal_profile_enabled) {
        Ok(macos_terminal::LaunchAction::Continue) => {}
        #[cfg(target_os = "macos")]
        Ok(macos_terminal::LaunchAction::ExitAfterProfileBootstrap) => {
            eprintln!(
                "CatDesk applied the Terminal.app profile. Run the same command again in this tab."
            );
            return Ok(());
        }
        Err(error) => {
            return Err(std::io::Error::other(format!(
                "CatDesk: macOS Terminal profile bootstrap failed: {error}"
            ))
            .into());
        }
    }

    let explicit_port = std::env::var("PORT")
        .ok()
        .and_then(|v| v.parse::<u16>().ok());
    let workspace_root = workspace_root_from_env()?;

    let app = AppState::new(
        explicit_port.unwrap_or(workspace_router::ROUTER_PORT),
        workspace_root.clone(),
    )?;
    let state: SharedState = Arc::new(Mutex::new(app));
    {
        let mut app = state.lock().await;
        app.persist_state_with_log();
    }

    enable_raw_mode()?;
    stdout().execute(EnterAlternateScreen)?;
    stdout().execute(EnableBracketedPaste)?;
    stdout().execute(EnableMouseCapture)?;

    // Restore the terminal if the thread driving the TUI panics. The normal
    // teardown below only runs on the ordinary exit path, so without this a
    // panic leaves raw mode and mouse capture enabled: the terminal keeps
    // emitting SGR mouse reports such as `35;81;24M` that nothing consumes, and
    // the shell stays unusable until the user runs `reset`.
    //
    // The hook is process-global, but tokio catches panics in spawned tasks and
    // keeps the rest of the runtime alive. start_services launches axum before
    // the TUI, so tearing the terminal down for any panic would corrupt a
    // display that is still running. Restore only when the panicking thread is
    // the one that set the terminal up.
    {
        let terminal_thread = std::thread::current().id();
        let default_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if std::thread::current().id() == terminal_thread {
                let _ = stdout().execute(DisableBracketedPaste);
                let _ = stdout().execute(DisableMouseCapture);
                let _ = disable_raw_mode();
                let _ = stdout().execute(LeaveAlternateScreen);
            }
            default_hook(info);
        }));
    }

    let backend = CrosstermBackend::new(stdout());
    let mut terminal = Terminal::new(backend)?;

    let startup_mascot = state.lock().await.mascot.clone();
    startup::run_startup_intro(&mut terminal, &startup_mascot).await?;

    let result = run_app(&mut terminal, state.clone()).await;

    stdout().execute(DisableBracketedPaste)?;
    stdout().execute(DisableMouseCapture)?;
    disable_raw_mode()?;
    stdout().execute(LeaveAlternateScreen)?;

    // Cleanup after the TUI is gone so quit never appears frozen on screen.
    stop_workspace_services(&state).await;
    result
}

fn workspace_root_from_env() -> std::io::Result<String> {
    match std::env::var("WORKSPACE_ROOT") {
        Ok(path) => Ok(path),
        Err(std::env::VarError::NotPresent) => {
            Ok(std::env::current_dir()?.to_string_lossy().into_owned())
        }
        Err(error) => Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, error)),
    }
}

async fn stop_workspace_services(state: &SharedState) {
    let command_jobs = { state.lock().await.command_jobs.clone() };
    command_jobs.cancel_all().await;
    let (registered_workspace, registered_port) = {
        let app = state.lock().await;
        (app.workspace_root.clone(), app.port)
    };
    let tunnel = {
        let mut app = state.lock().await;
        if let Some(handle) = app.server_handle.take() {
            handle.abort();
        }
        if let Some(child) = app.remote_browser_child.as_mut() {
            let _ = child.start_kill();
        }
        if let Some(child) = app.devtools_child.as_mut() {
            let _ = child.start_kill();
        }
        app.server_running = false;
        app.tunnel_status = Some(TunnelStatus::Stopped);
        app.public_url = None;
        app.remote_connected = false;
        app.last_remote_activity_ms = None;
        app.tunnel_task.take()
    };
    if let Some(tunnel) = tunnel {
        tunnel.stop().await;
    }
    let _ = workspace_router::unregister_workspace(&registered_workspace, registered_port);
    {
        let mut app = state.lock().await;
        if let Some(heartbeat) = app.router_client_heartbeat.take() {
            heartbeat.abort();
        }
        app.router_client_guard.take();
    }
}

async fn prepare_shared_workspace_router(state: SharedState) -> std::io::Result<()> {
    if std::env::var("PORT")
        .ok()
        .and_then(|value| value.parse::<u16>().ok())
        .is_some()
    {
        return Ok(());
    }

    let start_lock = tokio::task::spawn_blocking(workspace_router::acquire_router_start_lock)
        .await
        .map_err(|error| std::io::Error::other(error.to_string()))??;
    let (workspace_root, local_only) = {
        let app = state.lock().await;
        (app.workspace_root.clone(), app.local_only)
    };
    let client = tokio::task::spawn_blocking({
        let root = workspace_root.clone();
        move || workspace_router::register_router_client(&root)
    })
    .await
    .map_err(std::io::Error::other)??;

    let mcp_slug = {
        let mut app = state.lock().await;
        let config = load_app_config()?;
        if !local_only && app.tunnel_provider != config.tunnel_provider {
            return Err(std::io::Error::other(
                "Tunnel provider changed while CatDesk was starting; restart CatDesk",
            ));
        }
        if let Some(mcp_slug) = config.mcp_slug {
            app.mcp_slug = mcp_slug;
        }
        if local_only {
            app.persist_state()?;
        } else {
            app.persist_state_with_log();
        }
        app.mcp_slug.clone()
    };

    let provider = state.lock().await.tunnel_provider;
    let health = match ensure_background_router(&mcp_slug, provider, local_only, None).await {
        Ok(health) => health,
        Err(error) => {
            drop(client);
            drop(start_lock);
            return Err(error);
        }
    };
    let port = tokio::task::spawn_blocking({
        let root = workspace_root.clone();
        move || workspace_router::reserve_worker_port(&root)
    })
    .await
    .map_err(std::io::Error::other)??;

    let heartbeat_workspace = workspace_root.clone();
    let heartbeat_mcp_slug = mcp_slug.clone();
    let heartbeat_state = state.clone();
    let mut last_router_pid = health.pid;
    let heartbeat = tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(5));
        loop {
            interval.tick().await;
            let root = heartbeat_workspace.clone();
            let dashboard =
                tokio::task::spawn_blocking(move || workspace_router::touch_router_client(&root))
                    .await
                    .ok()
                    .and_then(Result::ok);
            let (health, trigger) = match workspace_router::router_health(&heartbeat_mcp_slug).await
            {
                Ok(health) if health.local_only == local_only
                    && (local_only || health.tunnel_provider == provider) => {
                    last_router_pid = health.pid;
                    // The ngrok supervisor owns startup retries. Restart only
                    // when Router health fails, not while its tunnel starts or stops.
                    (Some(health), None)
                }
                Ok(health) => (
                    None,
                    Some(format!(
                        "Router health reported {} instead of {}",
                        if health.local_only { "local-only" } else { health.tunnel_provider.label() },
                        if local_only { "local-only" } else { provider.label() }
                    )),
                ),
                Err(error) => (None, Some(error)),
            };
            {
                let mut app = heartbeat_state.lock().await;
                app.dashboard_routing = dashboard;
                apply_router_health(&mut app, health);
            }
            if let Some(trigger) = trigger
                && let Some(start_lock) =
                    tokio::task::spawn_blocking(workspace_router::acquire_router_start_lock)
                        .await
                        .ok()
                        .and_then(Result::ok)
            {
                let _start_lock = start_lock;
                let restart = RouterRestart {
                    previous_pid: last_router_pid,
                    trigger,
                };
                if let Ok(health) =
                    ensure_background_router(&heartbeat_mcp_slug, provider, local_only, Some(restart)).await
                {
                    last_router_pid = health.pid;
                    apply_router_health(&mut *heartbeat_state.lock().await, Some(health));
                }
            }
        }
    });

    {
        let mut app = state.lock().await;
        app.port = port;
        app.workspace_worker = true;
        apply_router_health(&mut app, Some(health));
        app.router_client_guard = Some(client);
        app.router_client_heartbeat = Some(heartbeat);
        app.log(
            "INFO",
            format!(
                "Shared CatDesk router is ready; registered this process as a workspace worker on port {port}"
            ),
        );
    }
    drop(start_lock);
    Ok(())
}

fn apply_router_health(app: &mut AppState, health: Option<workspace_router::RouterHealth>) {
    if let Some(health) = health {
        app.tunnel_status = health.tunnel_status;
        app.public_url = health.public_url.filter(|_| app.tunnel_is_running());
        if app.tunnel_error != health.tunnel_error
            && let Some(error) = &health.tunnel_error
        {
            let level = if health.tunnel_status == Some(TunnelStatus::Retrying) {
                "WARN"
            } else {
                "ERROR"
            };
            app.log(level, format!("{} Tunnel: {error}", health.tunnel_provider.label()));
        }
        app.tunnel_error = health.tunnel_error;
    } else {
        app.tunnel_status = None;
        app.public_url = None;
        app.tunnel_error = None;
    }
}

struct RouterRestart {
    previous_pid: u32,
    trigger: String,
}

fn redact_router_credentials(detail: &str, secrets: &[&str]) -> String {
    let mut secrets = secrets.to_vec();
    secrets.sort_unstable_by_key(|secret| std::cmp::Reverse(secret.len()));
    let mut detail = detail.to_string();
    for secret in secrets.into_iter().filter(|secret| !secret.is_empty()) {
        detail = detail.replace(secret, "[redacted]");
    }
    detail
}

fn router_error_chain(error: &(dyn std::error::Error + 'static)) -> String {
    let mut detail = error.to_string();
    let mut source = error.source();
    while let Some(error) = source {
        detail.push_str(": ");
        detail.push_str(&error.to_string());
        source = error.source();
    }
    detail
}

fn append_router_event(event: &str, detail: &str) -> std::io::Result<()> {
    if let Ok(config) = load_app_config() {
        let secrets = [
            config.mcp_slug.as_deref(),
            config.ngrok_authtoken.as_deref(),
            config.cloudflare_tunnel_token.as_deref(),
        ];
        let secrets: Vec<_> = secrets.into_iter().flatten().collect();
        router_log::append(event, &redact_router_credentials(detail, &secrets))
    } else {
        router_log::append(event, detail)
    }
}

async fn record_router_event(event: &'static str, detail: String) {
    match tokio::task::spawn_blocking(move || append_router_event(event, &detail)).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => eprintln!("Could not write Router log: {error}"),
        Err(error) => eprintln!("Router log task failed: {error}"),
    }
}

fn launch_background_router(local_only: bool) -> std::io::Result<(
    u32,
    tokio::task::JoinHandle<std::io::Result<std::process::ExitStatus>>,
)> {
    let executable = std::env::current_exe()?;
    let mut command = tokio::process::Command::new(executable);
    command
        .arg("--background-router")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    if local_only {
        command.arg("--local-only");
    }
    #[cfg(windows)]
    command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    let mut child = command.spawn()?;
    let pid = child
        .id()
        .ok_or_else(|| std::io::Error::other("Router process did not expose a PID"))?;

    // The Router records errors itself and can outlive the starting Worker;
    // it must not depend on a stderr pipe whose reader lives in that Worker.
    // While this Worker is alive, collect the exit status and reap the child.
    let exit = tokio::spawn(async move {
        let result = child.wait().await;
        match &result {
            Ok(status) => {
                record_router_event("router-exited", format!("pid={pid} status={status}")).await;
            }
            Err(error) => {
                record_router_event("router-wait-failed", format!("pid={pid} error={error}")).await;
            }
        }
        result
    });
    Ok((pid, exit))
}

async fn ensure_background_router(
    mcp_slug: &str,
    provider: TunnelProvider,
    local_only: bool,
    restart: Option<RouterRestart>,
) -> std::io::Result<workspace_router::RouterHealth> {
    let check_mode = |health: workspace_router::RouterHealth| {
        if health.local_only != local_only {
            Err(std::io::Error::other(
                "Quit all CatDesk workspaces before switching between local-only and tunneled mode",
            ))
        } else if !local_only && health.tunnel_provider != provider {
            Err(std::io::Error::other(
                "Quit all CatDesk workspaces before switching tunnel providers",
            ))
        } else {
            Ok(health)
        }
    };

    // The caller holds the shared startup lock. Recheck before recording a
    // restart so a second Worker never logs the same replacement attempt.
    let first_probe_error = match workspace_router::router_health(mcp_slug).await {
        Ok(health) => return check_mode(health),
        Err(error) => error,
    };
    let (attempt_event, ready_event, failed_event, previous_pid, trigger) = match restart {
        Some(restart) => (
            "router-restart-attempt",
            "router-restart-ready",
            "router-restart-failed",
            format!(" old_pid={}", restart.previous_pid),
            restart.trigger,
        ),
        None => (
            "router-start-attempt",
            "router-start-ready",
            "router-start-failed",
            String::new(),
            first_probe_error.clone(),
        ),
    };
    let probe = if trigger == first_probe_error {
        String::new()
    } else {
        format!(" probe_error={first_probe_error:?}")
    };
    let worker_pid = std::process::id();
    let provider_name = if local_only { "local-only" } else { provider.label() };
    record_router_event(
        attempt_event,
        format!("worker_pid={worker_pid}{previous_pid} provider={provider_name} trigger={trigger:?}{probe}"),
    )
    .await;

    let (pid, exit) = match launch_background_router(local_only) {
        Ok(child) => child,
        Err(error) => {
            record_router_event(
                failed_event,
                format!("worker_pid={worker_pid}{previous_pid} error={error}"),
            )
            .await;
            return Err(error);
        }
    };
    let mut last_probe_error = first_probe_error;
    let result = async {
        for _ in 0..300 {
            match workspace_router::router_health(mcp_slug).await {
                Ok(health) => return check_mode(health),
                Err(error) => last_probe_error = error,
            }
            if exit.is_finished() {
                let status = exit.await.map_err(std::io::Error::other)??;
                return Err(std::io::Error::other(format!(
                    "CatDesk background router exited during startup ({status}); last probe: {last_probe_error}"
                )));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        Err(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            format!("timed out waiting for the CatDesk background router to start; last probe: {last_probe_error}"),
        ))
    }
    .await;

    match &result {
        Ok(health) => {
            record_router_event(
                ready_event,
                format!(
                    "worker_pid={worker_pid}{previous_pid} new_pid={} spawned_pid={pid}",
                    health.pid
                ),
            )
            .await;
        }
        Err(error) => {
            record_router_event(
                failed_event,
                format!("worker_pid={worker_pid}{previous_pid} spawned_pid={pid} error={error}"),
            )
            .await;
        }
    }
    result
}

async fn check_router_clients_for_shutdown() -> std::io::Result<bool> {
    tokio::task::spawn_blocking(workspace_router::has_live_router_clients)
        .await
        .map_err(std::io::Error::other)?
}

async fn run_background_router(local_only: bool) -> Result<(), Box<dyn std::error::Error>> {
    let workspace_root = std::env::current_dir()?.to_string_lossy().into_owned();
    let app = AppState::new(workspace_router::ROUTER_PORT, workspace_root)?;
    let state: SharedState = Arc::new(Mutex::new(app));
    {
        let mut app = state.lock().await;
        app.workspace_router = true;
        app.local_only = local_only;
        app.persist_state_with_log();
    }

    let (ui_events, _ui_event_rx) = unbounded_channel();
    let (mcp_path, command_jobs, provider) = {
        let app = state.lock().await;
        (app.mcp_path(), app.command_jobs.clone(), app.tunnel_provider)
    };
    let mut router = server::router(state.clone(), None, command_jobs, mcp_path, ui_events);
    let listener =
        tokio::net::TcpListener::bind(("127.0.0.1", workspace_router::ROUTER_PORT)).await?;

    {
        let mut app = state.lock().await;
        app.server_running = true;
        app.log("INFO", "Background workspace router started".into());
    }
    if !local_only {
        match provider {
            TunnelProvider::Ngrok => ngrok::start(state.clone())
                .await
                .map_err(|error| std::io::Error::other(format!(
                    "background router could not start ngrok: {error}"
                )))?,
            TunnelProvider::Cloudflare => {
                let probe = cloudflare::PublicProbe::new();
                router = server::with_cloudflare_probe(router, &probe);
                if let Err(error) = cloudflare::start(state.clone(), probe).await {
                    let pid = std::process::id();
                    record_router_event("router-tunnel-error", format!("pid={pid} error={error}"))
                        .await;
                    let mut app = state.lock().await;
                    app.tunnel_status = Some(TunnelStatus::Stopped);
                    app.tunnel_error = Some(error);
                }
            }
        }
    }

    // Keep the startup lock from the final no-client check until axum has
    // actually stopped accepting requests. A new workspace takes this lock
    // before registering, so it either prevents shutdown or waits to spawn a
    // replacement after this router is gone.
    let shutdown_lock = Arc::new(std::sync::Mutex::new(
        None::<workspace_router::RouterStartupLock>,
    ));
    let shutdown_lock_for_wait = shutdown_lock.clone();
    let state_for_shutdown = state.clone();
    let serve_result = axum::serve(listener, router)
        .with_graceful_shutdown(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(250)).await;
                if !local_only && provider == TunnelProvider::Ngrok {
                    let stopped = {
                        let app = state_for_shutdown.lock().await;
                        (app.ngrok_started_once && app.tunnel_status == Some(TunnelStatus::Stopped))
                            .then(|| app.tunnel_error.clone())
                    };
                    if let Some(error) = stopped {
                        let pid = std::process::id();
                        let detail = match error {
                            Some(error) => {
                                format!("pid={pid} reason=ngrok tunnel stopped error={error}")
                            }
                            None => format!("pid={pid} reason=ngrok tunnel stopped"),
                        };
                        record_router_event("router-stopping", detail).await;
                        break;
                    }
                }
                if !matches!(check_router_clients_for_shutdown().await, Ok(true)) {
                    let startup_lock =
                        tokio::task::spawn_blocking(workspace_router::acquire_router_start_lock)
                            .await
                            .ok()
                            .and_then(Result::ok);
                    let Some(startup_lock) = startup_lock else {
                        continue;
                    };
                    let reason = match check_router_clients_for_shutdown().await {
                        Ok(true) => continue,
                        Ok(false) => "no live workspaces".into(),
                        Err(error) => format!("workspace client check failed: {error}"),
                    };
                    *shutdown_lock_for_wait
                        .lock()
                        .expect("router shutdown lock poisoned") = Some(startup_lock);
                    let pid = std::process::id();
                    record_router_event("router-stopping", format!("pid={pid} reason={reason}"))
                        .await;
                    break;
                }
            }
        })
        .await;
    let tunnel = {
        let mut app = state.lock().await;
        app.server_running = false;
        app.tunnel_status = Some(TunnelStatus::Stopped);
        app.public_url = None;
        app.tunnel_task.take()
    };
    if let Some(tunnel) = tunnel {
        tunnel.stop().await;
    }
    shutdown_lock
        .lock()
        .expect("router shutdown lock poisoned")
        .take();
    serve_result?;
    Ok(())
}

// ── Phase 1: Mode selection ─────────────────────────────────

async fn run_app(
    terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>,
    state: SharedState,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut selection = None;
    loop {
        let language = state.lock().await.ui_language;
        let branch = selection.map(|(mode, started): (Mode, Instant)| (mode, started.elapsed()));
        terminal.draw(|f| draw_mode_select(f, language, branch))?;
        let poll = if branch.is_some_and(|(_, elapsed)| elapsed < STARTUP_BRANCH_DURATION) {
            Duration::from_millis(16)
        } else {
            UI_POLL_INTERVAL
        };

        if event::poll(poll)?
            && let Event::Key(key) = event::read()?
        {
            if key.kind != KeyEventKind::Press {
                continue;
            }
            match startup_choice(selection.map(|(mode, _)| mode), key.code) {
                StartupChoice::Select(mode) => selection = Some((mode, Instant::now())),
                StartupChoice::Back => selection = None,
                StartupChoice::Start(mode, tool_mode) => {
                    let mut app = state.lock().await;
                    app.mode = mode;
                    app.tool_mode = tool_mode;
                    app.log("INFO", format!("Mode: {}", mode.label()));
                    app.log("INFO", format!("Tool mode: {}", tool_mode.label()));
                    break;
                }
                StartupChoice::Quit => return Ok(()),
                StartupChoice::Settings => run_settings(terminal, state.clone()).await?,
                StartupChoice::Language => {
                    let mut app = state.lock().await;
                    app.ui_language = app.ui_language.toggled();
                    let language = app.ui_language.label();
                    app.log("INFO", format!("UI language: {language}"));
                    app.persist_state_with_log();
                }
                StartupChoice::Ignore => {}
            }
        }
    }

    if mode_is_browser_enabled(state.clone()).await {
        let continue_run = run_browser_select(terminal, state.clone()).await?;
        if !continue_run {
            return Ok(());
        }
    }

    let provider = load_app_config()?.tunnel_provider;
    state.lock().await.tunnel_provider = provider;
    match provider {
        TunnelProvider::Ngrok => {
            if !run_ngrok_auth_setup(terminal, state.clone()).await?
                || !run_ngrok_domain_setup(terminal, state.clone()).await?
            {
                return Ok(());
            }
        }
        TunnelProvider::Cloudflare => {
            if std::env::var("PORT").is_ok_and(|value| value.parse::<u16>().is_ok()) {
                return Err(std::io::Error::other(
                    "Cloudflare Tunnel uses the shared Router on port 3200; start CatDesk without PORT",
                ).into());
            }
        }
    }

    prepare_shared_workspace_router(state.clone()).await?;

    // Start services
    let (ui_event_tx, mut ui_event_rx) = unbounded_channel();
    let devtools_bridge =
        start_services(state.clone(), ui_event_tx, BrowserStartup::LaunchIfNeeded).await;

    run_chatgpt_connector_refresh_notice(terminal, state.clone(), &mut ui_event_rx).await?;

    // Phase 2: main TUI loop
    run_tui(terminal, state, devtools_bridge, ui_event_rx).await
}

async fn run_chatgpt_connector_refresh_notice(
    terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>,
    state: SharedState,
    ui_events: &mut UnboundedReceiver<ServerUiEvent>,
) -> Result<(), Box<dyn std::error::Error>> {
    if !state.lock().await.chatgpt_connector_refresh_required {
        return Ok(());
    }

    let mut toast: Option<(&str, (u16, u16), Instant)> = None;
    let mut mcp_url_revealed_until: Option<Instant> = None;
    loop {
        {
            let mut app = state.lock().await;
            drain_server_ui_events(&mut app, ui_events);
            app.prune_closed_flows();
        }
        if let Some((_, _, created_at)) = &toast {
            if created_at.elapsed().as_secs() >= 2 {
                toast = None;
            }
        }

        let (current_ui_language, mcp_url) = {
            let app = state.lock().await;
            (app.ui_language, app.public_mcp_url())
        };
        let reveal_remaining = mcp_url_revealed_until
            .and_then(|deadline| deadline.checked_duration_since(Instant::now()));
        if mcp_url_revealed_until.is_some() && reveal_remaining.is_none() {
            mcp_url_revealed_until = None;
        }
        let toast_ref = toast
            .as_ref()
            .filter(|(_, _, created_at)| created_at.elapsed().as_secs() < 2)
            .map(|(message, position, _)| (*message, *position));
        let mut mcp_url_click_area = Rect::default();
        terminal.draw(|f| {
            draw_mode_select(f, current_ui_language, None);
            mcp_url_click_area = chatgpt_connector_refresh_mcp_url_area(f.area());
            draw_chatgpt_connector_refresh_notice(
                f,
                current_ui_language,
                mcp_url.as_deref(),
                reveal_remaining,
            );
            if let Some((message, position)) = toast_ref {
                render_toast(f, TUI_PALETTE, message, position);
            }
        })?;

        if !event::poll(UI_POLL_INTERVAL)? {
            continue;
        }
        match event::read()? {
            Event::Key(key) => {
                if key.kind != KeyEventKind::Press {
                    continue;
                }
                match key.code {
                    KeyCode::Enter => {
                        if mcp_url.is_none() {
                            toast = Some((
                                current_ui_language.text("MCP URL not ready", "MCP URL 尚未就緒"),
                                (2, 2),
                                Instant::now(),
                            ));
                            continue;
                        }
                        let mut app = state.lock().await;
                        app.acknowledge_chatgpt_connector_refresh();
                        app.log("INFO", "ChatGPT connector refresh acknowledged".into());
                        app.persist_state_with_log();
                        return Ok(());
                    }
                    KeyCode::Esc => return Ok(()),
                    KeyCode::Char('s') => {
                        let message = if clipboard_copy(CHATGPT_PLUGIN_SETTINGS_URL) {
                            current_ui_language.text("Settings link copied", "設定連結已複製")
                        } else {
                            current_ui_language.text("Copy failed", "複製失敗")
                        };
                        toast = Some((message, (2, 2), Instant::now()));
                    }
                    _ => {}
                }
            }
            Event::Mouse(mouse)
                if matches!(mouse.kind, MouseEventKind::Up(MouseButton::Left))
                    && rect_contains(mcp_url_click_area, mouse.column, mouse.row) =>
            {
                let now = Instant::now();
                let revealed = mcp_url_revealed_until
                    .and_then(|deadline| deadline.checked_duration_since(now))
                    .is_some();
                let message = match mcp_url.as_deref() {
                    Some(url) if revealed && clipboard_copy(url) => {
                        current_ui_language.text("Copied!", "已複製！")
                    }
                    Some(_) if revealed => current_ui_language.text("Copy failed", "複製失敗"),
                    Some(_) => {
                        mcp_url_revealed_until = Some(now + MCP_URL_REVEAL_DURATION);
                        current_ui_language.text("URL revealed for 10s", "URL 顯示 10 秒")
                    }
                    None => current_ui_language.text("MCP URL not ready", "MCP URL 尚未就緒"),
                };
                toast = Some((message, (mouse.column, mouse.row), now));
            }
            _ => {}
        }
    }
}

fn chatgpt_connector_refresh_modal_area(frame_area: Rect) -> Rect {
    centered_rect(94, 24, frame_area)
}

fn chatgpt_connector_refresh_content_area(frame_area: Rect) -> Rect {
    let area = chatgpt_connector_refresh_modal_area(frame_area);
    Rect::new(
        area.x.saturating_add(1),
        area.y.saturating_add(1),
        area.width.saturating_sub(2),
        area.height.saturating_sub(2),
    )
    .inner(Margin {
        horizontal: 2,
        vertical: 0,
    })
}

fn chatgpt_connector_refresh_mcp_url_area(frame_area: Rect) -> Rect {
    let content = chatgpt_connector_refresh_content_area(frame_area);
    Rect::new(content.x, content.y.saturating_add(12), content.width, 1)
}

fn draw_chatgpt_connector_refresh_notice(
    f: &mut Frame,
    ui_language: UiLanguage,
    mcp_url: Option<&str>,
    mcp_url_reveal_remaining: Option<Duration>,
) {
    let palette = TUI_PALETTE;
    let modal_bg = Color::Rgb(34, 38, 47);
    let modal_fg = Color::Rgb(232, 236, 242);
    let area = chatgpt_connector_refresh_modal_area(f.area());
    f.render_widget(Clear, area);

    let block = Block::default()
        .title(ui_language.text(
            " CatDesk Connector Refresh Required ",
            " 需要重新整理 CatDesk Connector ",
        ))
        .borders(Borders::ALL)
        .border_type(palette.border_type)
        .border_style(Style::default().fg(palette.warning_fg))
        .style(Style::default().bg(modal_bg));
    let inner = chatgpt_connector_refresh_content_area(f.area());
    f.render_widget(block, area);

    let strong = Style::default()
        .fg(palette.title_fg)
        .bg(modal_bg)
        .add_modifier(Modifier::BOLD);
    let normal = Style::default().fg(modal_fg).bg(modal_bg);
    let muted = Style::default().fg(palette.muted_fg).bg(modal_bg);
    let key = Style::default()
        .fg(palette.key_fg)
        .bg(modal_bg)
        .add_modifier(Modifier::BOLD);
    let copyable = Style::default()
        .fg(palette.primary_fg)
        .bg(modal_bg)
        .add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
    let mcp_url_is_revealed = mcp_url.is_some() && mcp_url_reveal_remaining.is_some();
    let displayed_mcp_url = match (mcp_url, mcp_url_is_revealed) {
        (Some(url), true) => url.to_string(),
        (Some(_), false) => MCP_URL_MASK.to_string(),
        (None, _) => "--".to_string(),
    };
    let mcp_url_security_status = mcp_url_reveal_remaining.map(|remaining| {
        let seconds = mcp_url_reveal_seconds(remaining);
        if ui_language.is_traditional_chinese() {
            format!("[ 已顯示 {:>2}秒 ]", seconds)
        } else {
            format!("[ EXPOSED {:>2}s ]", seconds)
        }
    });

    let lines = vec![
        Line::from(Span::styled(
            ui_language.text(
                "The connector changed in this update. Please folow below step:",
                "此更新變更了 Connector。請依照以下步驟操作：",
            ),
            normal,
        )),
        Line::from(""),
        Line::from(Span::styled(
            ui_language.text("Remove CatDesk", "移除 CatDesk"),
            strong,
        )),
        Line::from(Span::styled(
            format!(
                "1. {} {CHATGPT_PLUGIN_SETTINGS_URL}",
                ui_language.text("Open", "開啟")
            ),
            normal,
        )),
        Line::from(Span::styled(
            ui_language.text("2. Find CatDesk and click it", "2. 找到 CatDesk 並點擊它"),
            normal,
        )),
        Line::from(Span::styled(
            ui_language.text(
                "3. Click the ... button on upper right corner",
                "3. 點擊右上角的 ... 按鈕",
            ),
            normal,
        )),
        Line::from(Span::styled(
            ui_language.text("4. Click delete", "4. 點擊 Delete"),
            normal,
        )),
        Line::from(""),
        Line::from(Span::styled(
            ui_language.text("Add CatDesk Again", "重新加入 CatDesk"),
            strong,
        )),
        Line::from(Span::styled(
            ui_language.text("5. Open connector settings:", "5. 開啟 Connector 設定："),
            normal,
        )),
        Line::from(Span::styled(
            format!("   {CHATGPT_CONNECTOR_SETTINGS_URL}"),
            muted,
        )),
        Line::from(Span::styled(
            ui_language.text("6. Click Create app", "6. 點擊 Create app"),
            normal,
        )),
        Line::from(vec![
            Span::styled(
                ui_language.text("7. Fill in the form: ", "7. 填寫表單："),
                normal,
            ),
            Span::styled(
                ui_language.text("(URL reveals before copy)", "（複製前會顯示 URL）"),
                muted,
            ),
        ]),
        Line::from(Span::styled(
            ui_language.text("   Name           │ CatDesk", "   名稱           │ CatDesk"),
            muted,
        )),
        {
            let mut spans = vec![
                Span::styled(
                    ui_language.text("   MCP Server URL │ ", "   MCP 伺服器 URL │ "),
                    muted,
                ),
                Span::styled(
                    displayed_mcp_url.clone(),
                    if mcp_url_is_revealed { copyable } else { muted },
                ),
            ];
            if mcp_url.is_some() {
                spans.push(Span::raw("  "));
                if mcp_url_reveal_remaining.is_none() {
                    spans.push(reveal_button_span(
                        ui_language.text("Click to reveal", "點擊顯示"),
                        &palette,
                        false,
                    ));
                } else {
                    let security_text = mcp_url_security_status.as_deref().unwrap_or_default();
                    let security_color = match mcp_url_reveal_remaining {
                        Some(remaining) if mcp_url_reveal_seconds(remaining) <= 3 => {
                            palette.danger_fg
                        }
                        Some(_) => palette.warning_fg,
                        None => palette.muted_fg,
                    };
                    spans.push(Span::styled(
                        security_text.to_string(),
                        Style::default()
                            .fg(security_color)
                            .bg(modal_bg)
                            .add_modifier(Modifier::BOLD),
                    ));
                    if let Some(remaining) = mcp_url_reveal_remaining {
                        let (remaining_bar, elapsed_bar) = mcp_url_reveal_bar_segments(remaining);
                        spans.push(Span::raw("  "));
                        spans.push(Span::styled(
                            remaining_bar,
                            Style::default()
                                .fg(security_color)
                                .bg(modal_bg)
                                .add_modifier(Modifier::BOLD),
                        ));
                        spans.push(Span::styled(
                            elapsed_bar,
                            Style::default().fg(palette.muted_fg).bg(modal_bg),
                        ));
                    }
                }
            }
            Line::from(spans)
        },
        Line::from(Span::styled(
            ui_language.text("   Authentication │ None", "   驗證方式       │ None"),
            muted,
        )),
        Line::from(Span::styled(
            ui_language.text(
                "8. Click I understand and want to continue",
                "8. 點擊 I understand and want to continue",
            ),
            normal,
        )),
        Line::from(Span::styled(
            ui_language.text("9. Click Create", "9. 點擊 Create"),
            normal,
        )),
        Line::from(""),
        Line::from(vec![
            Span::styled("[s]", key),
            Span::styled(
                ui_language.text(" Copy settings link   ", " 複製設定連結   "),
                muted,
            ),
            Span::styled(
                "[Enter]",
                Style::default().fg(palette.success_fg).bg(modal_bg),
            ),
            Span::styled(
                ui_language.text(" I've re-added CatDesk   ", " 我已重新加入 CatDesk   "),
                muted,
            ),
            Span::styled(
                "[Esc]",
                Style::default().fg(palette.warning_fg).bg(modal_bg),
            ),
            Span::styled(
                ui_language.text(" Remind me next launch", " 下次啟動再提醒我"),
                muted,
            ),
        ]),
    ];
    f.render_widget(
        Paragraph::new(lines)
            .style(Style::default().bg(modal_bg))
            .wrap(Wrap { trim: false }),
        inner,
    );
}

fn draw_tui_header(f: &mut Frame, area: Rect, palette: &Palette, title: &str) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(palette.border_type)
        .border_style(Style::default().fg(palette.border_fg));
    let inner = block.inner(area);
    f.render_widget(block, area);

    let version = format!("v{} ", env!("CARGO_PKG_VERSION"));
    let version_width = terminal_cell_width(&version) as u16;
    let columns = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Min(0), Constraint::Length(version_width)])
        .split(inner);
    let style = Style::default()
        .fg(palette.header_fg)
        .add_modifier(Modifier::BOLD);
    f.render_widget(
        Paragraph::new(format!("  {title}")).style(style),
        columns[0],
    );
    f.render_widget(
        Paragraph::new(version)
            .style(style)
            .alignment(Alignment::Right),
        columns[1],
    );
}

const STARTUP_BRANCH_DURATION: Duration = Duration::from_millis(200);

enum StartupChoice {
    Select(Mode),
    Back,
    Start(Mode, ToolMode),
    Quit,
    Settings,
    Language,
    Ignore,
}

fn startup_choice(selected: Option<Mode>, key: KeyCode) -> StartupChoice {
    match (selected, key) {
        (_, KeyCode::Char('q')) => StartupChoice::Quit,
        (_, KeyCode::Char('s')) => StartupChoice::Settings,
        (_, KeyCode::Char('l' | 'L')) => StartupChoice::Language,
        (None, KeyCode::Char('1')) => StartupChoice::Select(Mode::Computer),
        (None, KeyCode::Char('2')) => StartupChoice::Select(Mode::Browser),
        (None, KeyCode::Char('3')) => StartupChoice::Select(Mode::Both),
        (Some(mode), KeyCode::Char('1')) => StartupChoice::Start(mode, ToolMode::MultiTools),
        (Some(mode), KeyCode::Char('2')) => StartupChoice::Start(mode, ToolMode::ReadOnly),
        (Some(_), KeyCode::Esc) => StartupChoice::Back,
        _ => StartupChoice::Ignore,
    }
}

const STARTUP_WIDE_BODY_ROWS: u16 = 5;
const STARTUP_STACKED_BODY_ROWS: u16 = 6;
const STARTUP_BRANCH_LEFT: u16 = 6;
const STARTUP_BRANCH_GAP: u16 = 3;
const TUI_VERSION_LABEL: &str = concat!("CatDesk v", env!("CARGO_PKG_VERSION"));

fn draw_mode_select(
    f: &mut Frame,
    language: UiLanguage,
    selection: Option<(Mode, Duration)>,
) {
    let palette = TUI_PALETTE;
    let area = f.area();
    let modes = startup_mode_labels(language);
    let widest_mode = modes
        .iter()
        .map(|(_, label)| terminal_cell_width(label))
        .max()
        .unwrap_or(0);
    let permission_width = terminal_cell_width(startup_permission_labels(language)[0]);
    let side_by_side = usize::from(area.width.saturating_sub(2))
        >= usize::from(STARTUP_BRANCH_LEFT + STARTUP_BRANCH_GAP) + widest_mode + permission_width;
    let body_rows = if side_by_side {
        STARTUP_WIDE_BODY_ROWS
    } else {
        STARTUP_STACKED_BODY_ROWS
    };
    let block = Block::default()
        .title(Line::styled(
            language.text(" Select mode ", " 選擇模式 "),
            Style::default()
                .fg(palette.title_fg)
                .add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .border_type(palette.border_type)
        .border_style(Style::default().fg(palette.border_fg));
    let inner = block.inner(area);
    f.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }

    // Keep the choices near the top and the shared footer at the bottom.
    // A taller terminal adds space between them, not to the choices.
    let gap = u16::from(inner.height >= 5);
    let body = Rect {
        height: (inner.height - 1 - gap).min(body_rows),
        ..inner
    };
    if let Some((mode, elapsed)) = selection {
        draw_startup_permissions(f, body, language, mode, elapsed, side_by_side);
    } else {
        let rows = body.height.min(modes.len() as u16);
        if rows > 0 {
            let normal = Style::default().fg(palette.primary_fg);
            let lines: Vec<_> = modes
                .into_iter()
                .enumerate()
                .map(|(index, (_, label))| Line::styled(format!("  [{}] {label}", index + 1), normal))
                .collect();
            f.render_widget(
                Paragraph::new(lines),
                Rect::new(body.x, body.bottom() - rows, body.width, rows),
            );
        }
    }

    draw_startup_footer(
        f,
        Rect::new(inner.x, inner.bottom() - 1, inner.width, 1),
        &palette,
        language,
        selection.is_some(),
    );
}

fn startup_mode_labels(language: UiLanguage) -> [(Mode, &'static str); 3] {
    [
        (
            Mode::Computer,
            language.text("Control Computer", "控制電腦"),
        ),
        (
            Mode::Browser,
            language.text("Control Browser", "控制瀏覽器"),
        ),
        (Mode::Both, language.text("Both", "兩者皆用")),
    ]
}

fn startup_permission_labels(language: UiLanguage) -> [&'static str; 2] {
    [
        language.text("[1] Read & write", "[1] 讀寫"),
        language.text("[2] Read-only", "[2] 唯讀"),
    ]
}

fn draw_startup_footer(
    f: &mut Frame,
    area: Rect,
    palette: &Palette,
    language: UiLanguage,
    selecting_permissions: bool,
) {
    let shortcuts = [
        language.text(
            "[s] Settings   [l] Language: English   [q] Quit",
            "[s] 設定   [l] 語言：繁體中文   [q] 離開",
        ),
        language.text(
            "[Esc] Back  [s] Settings  [q] Quit",
            "[Esc] 返回  [s] 設定  [q] 離開",
        ),
    ];
    let compact = [
        language.text(
            "[s] Settings [l] Language [q] Quit",
            "[s] 設定 [l] 語言 [q] 離開",
        ),
        language.text(
            "[Esc] Back [s] Settings [q] Quit",
            "[Esc] 返回 [s] 設定 [q] 離開",
        ),
    ];
    let keys = ["[s] [l] [q]", "[Esc] [s] [q]"];
    let step = usize::from(selecting_permissions);
    let inset = if usize::from(area.width) >= terminal_cell_width(keys[1]) + 4 {
        2
    } else {
        0
    };
    let row = Rect::new(area.x + inset, area.y, area.width - 2 * inset, 1);
    let width = usize::from(row.width);
    let hints = [shortcuts[step], compact[step]]
        .into_iter()
        .find(|hints| terminal_cell_width(hints) <= width)
        .unwrap_or(keys[step]);
    let muted = Style::default().fg(palette.muted_fg);
    f.render_widget(Paragraph::new(Line::styled(hints, muted)), row);

    // Use the longer of both hint strings so the version never appears or
    // disappears as the user changes steps at the same terminal size.
    let widest_shortcuts = shortcuts
        .iter()
        .map(|hints| terminal_cell_width(hints))
        .max()
        .unwrap_or(0);
    draw_footer_version(f, row, palette, widest_shortcuts + 2);
}

fn draw_footer_version(f: &mut Frame, row: Rect, palette: &Palette, reserved_left: usize) {
    let width = terminal_cell_width(TUI_VERSION_LABEL);
    if usize::from(row.width) >= reserved_left + width {
        f.render_widget(
            Paragraph::new(Line::styled(
                TUI_VERSION_LABEL,
                Style::default().fg(palette.muted_fg),
            )),
            Rect::new(row.right() - width as u16, row.y, width as u16, 1),
        );
    }
}

fn draw_startup_permissions(
    f: &mut Frame,
    area: Rect,
    language: UiLanguage,
    mode: Mode,
    elapsed: Duration,
    side_by_side: bool,
) {
    if area.height == 0 {
        return;
    }

    let palette = TUI_PALETTE;
    let bright = Style::default()
        .fg(palette.primary_fg)
        .add_modifier(Modifier::BOLD);
    let quiet = Style::default().fg(palette.muted_fg);
    let modes = startup_mode_labels(language);
    let index = match mode {
        Mode::Computer => 0,
        Mode::Browser => 1,
        Mode::Both => 2,
    };
    let mode_label = modes[index].1;
    let index = index as u16;
    let labels = startup_permission_labels(language);
    let heading = language.text("Permissions", "權限");
    let mode_width = terminal_cell_width(mode_label) as u16;
    let marker_column = STARTUP_BRANCH_LEFT + mode_width + 1;
    let column = STARTUP_BRANCH_LEFT + mode_width + STARTUP_BRANCH_GAP;
    let full_width = terminal_cell_width(labels[0]) as u16;
    let progress = (elapsed.as_secs_f64() / STARTUP_BRANCH_DURATION.as_secs_f64()).clamp(0.0, 1.0);
    let reveal = (f64::from(full_width) * progress).floor() as u16;
    let compact = !side_by_side || area.height < 5;

    // End both permission choices at the same row, independently of which
    // mode is selected. The arrow stays beside that mode.
    let option_rows = area.height.min(labels.len() as u16);
    let options_y = area.bottom() - option_rows;
    let show_heading = !compact || area.height >= 6;
    let (left, first_y, options_x, mode_rows) = if compact {
        let mode_rows = match area.height - option_rows {
            0 => 0,
            1 | 2 => 1,
            _ => 3,
        };
        (
            area.x,
            options_y - mode_rows - u16::from(show_heading),
            area.x,
            mode_rows,
        )
    } else {
        (
            area.x + STARTUP_BRANCH_LEFT,
            options_y - 1 - index,
            area.x + column,
            3,
        )
    };
    let width = area.right() - left;
    if mode_rows == 1 {
        f.render_widget(
            Paragraph::new(Line::styled(mode_label, bright)),
            Rect::new(left, first_y, width, 1),
        );
    } else if mode_rows == 3 {
        for (row, (row_mode, label)) in modes.into_iter().enumerate() {
            let style = if mode == row_mode { bright } else { quiet };
            f.render_widget(
                Paragraph::new(Line::styled(label, style)),
                Rect::new(left, first_y + row as u16, width, 1),
            );
        }
    }
    if reveal > 0 && !compact {
        f.render_widget(
            Paragraph::new(Line::styled("›", quiet)),
            Rect::new(area.x + marker_column, first_y + index, 1, 1),
        );
    }

    // Narrow the viewport from its right edge. Text never changes its start
    // column; Paragraph clips at terminal-cell boundaries, including wide glyphs.
    let visible_width = reveal.min(area.right() - options_x);
    if visible_width != 0 {
        if show_heading {
            f.render_widget(
                Paragraph::new(Line::styled(heading, quiet)),
                Rect::new(options_x, options_y - 1, visible_width, 1),
            );
        }
        for (row, label) in labels.into_iter().take(option_rows as usize).enumerate() {
            f.render_widget(
                Paragraph::new(Line::styled(label, bright)),
                Rect::new(options_x, options_y + row as u16, visible_width, 1),
            );
        }
    }
}

async fn run_ngrok_auth_setup(
    terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>,
    state: SharedState,
) -> Result<bool, Box<dyn std::error::Error>> {
    if load_ngrok_authtoken()?.is_some() {
        return Ok(true);
    }

    let config_path = app_config_path()?;
    let config_path_text = config_path.to_string_lossy().into_owned();
    let mut input = String::new();
    let mut error_message: Option<String> = None;
    let mut toast: Option<(&str, (u16, u16), Instant)> = None;

    loop {
        if let Some((_, _, t)) = &toast {
            if t.elapsed().as_secs() >= 2 {
                toast = None;
            }
        }

        let (current_ui_language, current_mode, browsers, selected_browser) = {
            let app = state.lock().await;
            (
                app.ui_language,
                app.mode,
                app.detected_browsers.clone(),
                app.selected_browser.clone(),
            )
        };
        let supported_indices: Vec<usize> = browsers
            .iter()
            .enumerate()
            .filter(|(_, browser)| browser.mcp_supported)
            .map(|(idx, _)| idx)
            .collect();
        let selected_supported_idx =
            selected_supported_browser_idx(&browsers, selected_browser.as_ref());
        let toast_ref = toast
            .as_ref()
            .filter(|(_, _, t)| t.elapsed().as_secs() < 2)
            .map(|(m, pos, _)| (*m, *pos));
        let mut ngrok_setup_copy_area = Rect::default();
        terminal.draw(|f| {
            let anchor_area = if current_mode.browser_enabled() {
                Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([
                        Constraint::Length(3),
                        Constraint::Min(10),
                        Constraint::Length(3),
                    ])
                    .split(f.area())[1]
            } else {
                Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([
                        Constraint::Length(3),
                        Constraint::Length(17),
                        Constraint::Min(0),
                    ])
                    .split(f.area())[1]
            };
            ngrok_setup_copy_area = ngrok_auth_setup_copy_area(anchor_area);
            if current_mode.browser_enabled() {
                draw_browser_select(
                    f,
                    &browsers,
                    &supported_indices,
                    selected_supported_idx,
                    current_ui_language,
                );
            } else {
                draw_mode_select(f, current_ui_language, None);
            }
            draw_ngrok_auth_setup(
                f,
                current_ui_language,
                anchor_area,
                &config_path_text,
                &masked_secret_preview(&input),
                error_message.as_deref(),
            );
            if let Some((message, pos)) = toast_ref {
                render_toast(f, TUI_PALETTE, message, pos);
            }
        })?;

        if !event::poll(UI_POLL_INTERVAL)? {
            continue;
        }
        match event::read()? {
            Event::Key(key) => {
                if key.kind != KeyEventKind::Press {
                    continue;
                }
                match key.code {
                    code if text_input_key_is_cancel(code) => return Ok(false),
                    KeyCode::Enter => {
                        let token = normalize_ngrok_authtoken_input(&input);
                        if token.is_empty() {
                            error_message = Some(
                                current_ui_language
                                    .text(
                                        "NGROK_AUTHTOKEN cannot be empty",
                                        "NGROK_AUTHTOKEN 不可為空白",
                                    )
                                    .into(),
                            );
                            continue;
                        }
                        match save_ngrok_authtoken(&token) {
                            Ok(saved_path) => {
                                let mut app = state.lock().await;
                                app.log(
                                    "INFO",
                                    format!(
                                        "Saved ngrok authtoken to {}",
                                        saved_path.to_string_lossy()
                                    ),
                                );
                                return Ok(true);
                            }
                            Err(e) => {
                                error_message =
                                    Some(if current_ui_language.is_traditional_chinese() {
                                        format!("無法儲存 ~/.catdesk/config.toml：{e}")
                                    } else {
                                        format!("Failed to save ~/.catdesk/config.toml: {e}")
                                    });
                            }
                        }
                    }
                    KeyCode::Backspace => {
                        input.pop();
                        error_message = None;
                    }
                    KeyCode::Char(c) => {
                        if key_is_clipboard_paste(&key) {
                            if let Some(text) = clipboard_paste() {
                                input.push_str(&normalize_ngrok_authtoken_input(&text));
                                error_message = None;
                            }
                        } else {
                            input.push(c);
                            error_message = None;
                        }
                    }
                    KeyCode::Insert if key_is_clipboard_paste(&key) => {
                        if let Some(text) = clipboard_paste() {
                            input.push_str(&normalize_ngrok_authtoken_input(&text));
                            error_message = None;
                        }
                    }
                    _ => {}
                }
            }
            Event::Paste(text) => {
                input.push_str(&normalize_ngrok_authtoken_input(&text));
                error_message = None;
            }
            Event::Mouse(mouse) => {
                if matches!(mouse.kind, MouseEventKind::Up(MouseButton::Left))
                    && rect_contains(ngrok_setup_copy_area, mouse.column, mouse.row)
                {
                    let message = if clipboard_copy(NGROK_SETUP_URL) {
                        current_ui_language.text("Copied!", "已複製！")
                    } else {
                        current_ui_language.text("Copy failed", "複製失敗")
                    };
                    toast = Some((message, (mouse.column, mouse.row), Instant::now()));
                }
            }
            _ => {}
        }
    }
}

async fn run_ngrok_domain_setup(
    terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>,
    state: SharedState,
) -> Result<bool, Box<dyn std::error::Error>> {
    if load_ngrok_domain()?.is_some() {
        return Ok(true);
    }

    let mut input = String::new();
    let mut error_message: Option<String> = None;

    loop {
        let (current_ui_language, current_mode, browsers, selected_browser) = {
            let app = state.lock().await;
            (
                app.ui_language,
                app.mode,
                app.detected_browsers.clone(),
                app.selected_browser.clone(),
            )
        };
        let supported_indices: Vec<usize> = browsers
            .iter()
            .enumerate()
            .filter(|(_, browser)| browser.mcp_supported)
            .map(|(idx, _)| idx)
            .collect();
        let selected_supported_idx =
            selected_supported_browser_idx(&browsers, selected_browser.as_ref());
        terminal.draw(|f| {
            let anchor_area = if current_mode.browser_enabled() {
                Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([
                        Constraint::Length(3),
                        Constraint::Min(10),
                        Constraint::Length(3),
                    ])
                    .split(f.area())[1]
            } else {
                Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([
                        Constraint::Length(3),
                        Constraint::Length(17),
                        Constraint::Min(0),
                    ])
                    .split(f.area())[1]
            };
            if current_mode.browser_enabled() {
                draw_browser_select(
                    f,
                    &browsers,
                    &supported_indices,
                    selected_supported_idx,
                    current_ui_language,
                );
            } else {
                draw_mode_select(f, current_ui_language, None);
            }
            draw_ngrok_domain_setup(
                f,
                current_ui_language,
                anchor_area,
                &input,
                error_message.as_deref(),
            );
        })?;

        if !event::poll(UI_POLL_INTERVAL)? {
            continue;
        }
        match event::read()? {
            Event::Key(key) => {
                if key.kind != KeyEventKind::Press {
                    continue;
                }
                match key.code {
                    code if text_input_key_is_cancel(code) => return Ok(false),
                    KeyCode::Enter => {
                        let domain = normalize_ngrok_domain_input(&input);
                        if domain.is_empty() {
                            error_message = Some(
                                current_ui_language
                                    .text("ngrok domain cannot be empty", "ngrok 網域不可為空白")
                                    .into(),
                            );
                            continue;
                        }
                        match save_ngrok_domain(&domain) {
                            Ok(saved_path) => {
                                let mut app = state.lock().await;
                                app.ngrok_domain = Some(domain.clone());
                                app.log(
                                    "INFO",
                                    format!(
                                        "Saved ngrok domain to {}",
                                        saved_path.to_string_lossy()
                                    ),
                                );
                                return Ok(true);
                            }
                            Err(e) => {
                                error_message =
                                    Some(if current_ui_language.is_traditional_chinese() {
                                        format!("無法儲存 ~/.catdesk/config.toml：{e}")
                                    } else {
                                        format!("Failed to save ~/.catdesk/config.toml: {e}")
                                    });
                            }
                        }
                    }
                    KeyCode::Backspace => {
                        input.pop();
                        error_message = None;
                    }
                    KeyCode::Char(c) => {
                        if key_is_clipboard_paste(&key) {
                            if let Some(text) = clipboard_paste() {
                                input.push_str(&normalize_ngrok_domain_input(&text));
                                error_message = None;
                            }
                        } else {
                            input.push(c);
                            error_message = None;
                        }
                    }
                    KeyCode::Insert if key_is_clipboard_paste(&key) => {
                        if let Some(text) = clipboard_paste() {
                            input.push_str(&normalize_ngrok_domain_input(&text));
                            error_message = None;
                        }
                    }
                    _ => {}
                }
            }
            Event::Paste(text) => {
                input.push_str(&normalize_ngrok_domain_input(&text));
                error_message = None;
            }
            _ => {}
        }
    }
}

fn normalize_ngrok_domain_input(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Ok(url) = reqwest::Url::parse(trimmed) {
        if let Some(host) = url.host_str() {
            return host.to_string();
        }
    }
    trimmed.to_string()
}

fn draw_ngrok_domain_setup(
    f: &mut Frame,
    ui_language: UiLanguage,
    anchor_area: Rect,
    domain_value: &str,
    error_message: Option<&str>,
) {
    let palette = TUI_PALETTE;
    let modal_bg = Color::Rgb(34, 38, 47);
    let modal_fg = Color::Rgb(232, 236, 242);

    let modal_area = centered_rect(90, 12, anchor_area);
    f.render_widget(Clear, modal_area);
    let modal_block = Block::default()
        .title(ui_language.text(" ngrok domain ", " ngrok 網域 "))
        .borders(Borders::ALL)
        .border_type(palette.border_type)
        .border_style(Style::default().fg(palette.border_fg))
        .style(Style::default().bg(modal_bg));
    f.render_widget(modal_block, modal_area);

    let inner = Rect::new(
        modal_area.x.saturating_add(1),
        modal_area.y.saturating_add(1),
        modal_area.width.saturating_sub(2),
        modal_area.height.saturating_sub(2),
    );
    let content_area = inner.inner(Margin {
        horizontal: 2,
        vertical: 1,
    });

    let modal_chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(4),
            Constraint::Length(3),
            Constraint::Length(1),
        ])
        .split(content_area);

    let step_style = Style::default()
        .fg(palette.title_fg)
        .bg(modal_bg)
        .add_modifier(Modifier::BOLD);
    let body_lines = vec![
        Line::from(Span::styled(
            ui_language.text("ngrok domain setup", "ngrok 網域設定"),
            step_style,
        )),
        Line::from(""),
        Line::from(Span::styled(
            ui_language.text(
                "Enter your ngrok static domain (e.g. my-app.ngrok-free.dev)",
                "輸入你的 ngrok 固定網域（例如 my-app.ngrok-free.dev）",
            ),
            step_style,
        )),
    ];
    let body = Paragraph::new(body_lines)
        .style(Style::default().fg(modal_fg).bg(modal_bg))
        .wrap(Wrap { trim: false });
    f.render_widget(body, modal_chunks[0]);

    let input_line = if domain_value.is_empty() {
        "_".to_string()
    } else {
        domain_value.to_string()
    };
    let input_widget = Paragraph::new(format!("  {input_line}"))
        .style(Style::default().fg(palette.title_fg).bg(modal_bg))
        .block(
            Block::default()
                .title(" NGROK_DOMAIN ")
                .borders(Borders::ALL)
                .border_type(palette.border_type)
                .border_style(Style::default().fg(palette.border_fg))
                .style(Style::default().bg(modal_bg)),
        );
    f.render_widget(input_widget, modal_chunks[1]);

    let footer = if let Some(message) = error_message {
        Paragraph::new(Line::from(Span::styled(
            message.to_string(),
            Style::default().fg(palette.danger_fg).bg(modal_bg),
        )))
    } else {
        Paragraph::new(Line::from(Span::styled(
            ui_language.text(
                "[Enter] Save  [Esc] Quit  [Paste/Ctrl+V] Insert domain",
                "[Enter] 儲存  [Esc] 離開  [Paste/Ctrl+V] 貼上網域",
            ),
            Style::default().fg(palette.muted_fg).bg(modal_bg),
        )))
    };
    f.render_widget(footer, modal_chunks[2]);
}

fn masked_secret_preview(value: &str) -> String {
    if value.is_empty() {
        return String::new();
    }
    let chars: Vec<char> = value.chars().collect();
    let visible = chars.len().min(4);
    let masked_len = chars.len().saturating_sub(visible);
    let mut preview = "*".repeat(masked_len);
    preview.extend(chars[chars.len() - visible..].iter());
    preview
}

fn rect_contains(area: Rect, column: u16, row: u16) -> bool {
    column >= area.x
        && column < area.x.saturating_add(area.width)
        && row >= area.y
        && row < area.y.saturating_add(area.height)
}

fn ngrok_auth_setup_modal_area(anchor_area: Rect) -> Rect {
    centered_rect(90, 15, anchor_area)
}

fn ngrok_auth_setup_content_area(anchor_area: Rect) -> Rect {
    let modal_area = ngrok_auth_setup_modal_area(anchor_area);
    let inner = Rect::new(
        modal_area.x.saturating_add(1),
        modal_area.y.saturating_add(1),
        modal_area.width.saturating_sub(2),
        modal_area.height.saturating_sub(2),
    );
    inner.inner(Margin {
        horizontal: 2,
        vertical: 1,
    })
}

fn ngrok_auth_setup_copy_area(anchor_area: Rect) -> Rect {
    let content_area = ngrok_auth_setup_content_area(anchor_area);
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(7),
            Constraint::Length(3),
            Constraint::Length(1),
        ])
        .split(content_area);
    let body = chunks[0];
    if body.height <= 2 {
        return Rect::new(body.x, body.y, 0, 0);
    }
    Rect::new(body.x, body.y.saturating_add(2), body.width, 2)
}

fn draw_ngrok_auth_setup(
    f: &mut Frame,
    ui_language: UiLanguage,
    anchor_area: Rect,
    _config_path: &str,
    masked_value: &str,
    error_message: Option<&str>,
) {
    let palette = TUI_PALETTE;
    let modal_bg = Color::Rgb(34, 38, 47);
    let modal_fg = Color::Rgb(232, 236, 242);

    let modal_area = ngrok_auth_setup_modal_area(anchor_area);
    f.render_widget(Clear, modal_area);
    let modal_block = Block::default()
        .title(ui_language.text(" ngrok auth ", " ngrok 驗證 "))
        .borders(Borders::ALL)
        .border_type(palette.border_type)
        .border_style(Style::default().fg(palette.border_fg))
        .style(Style::default().bg(modal_bg));
    f.render_widget(modal_block, modal_area);
    let content_area = ngrok_auth_setup_content_area(anchor_area);

    let modal_chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(7),
            Constraint::Length(3),
            Constraint::Length(1),
        ])
        .split(content_area);

    let link_style = Style::default()
        .fg(palette.primary_fg)
        .bg(modal_bg)
        .add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
    let step_style = Style::default()
        .fg(palette.title_fg)
        .bg(modal_bg)
        .add_modifier(Modifier::BOLD);
    let body_lines = vec![
        Line::from(Span::styled(
            ui_language.text("ngrok setup required", "需要設定 ngrok"),
            step_style,
        )),
        Line::from(""),
        Line::from(vec![
            Span::styled(
                ui_language.text(
                    "1. Open in browser and get your authtoken",
                    "1. 在瀏覽器開啟頁面並取得 authtoken",
                ),
                step_style,
            ),
            Span::raw(" "),
            Span::styled(
                ui_language.text("(click to copy)", "（點擊複製）"),
                Style::default().fg(palette.secondary_fg).bg(modal_bg),
            ),
        ]),
        Line::from(vec![
            Span::raw("   "),
            Span::styled(NGROK_SETUP_URL, link_style),
        ]),
        Line::from(""),
        Line::from(Span::styled(
            ui_language.text(
                "2. Paste the token or ngrok config command below",
                "2. 在下方貼上 token 或 ngrok 設定指令",
            ),
            step_style,
        )),
    ];
    let body = Paragraph::new(body_lines)
        .style(Style::default().fg(modal_fg).bg(modal_bg))
        .wrap(Wrap { trim: false });
    f.render_widget(body, modal_chunks[0]);

    let input_line = if masked_value.is_empty() {
        "_".to_string()
    } else {
        masked_value.to_string()
    };
    let input = Paragraph::new(format!("  {input_line}"))
        .style(Style::default().fg(palette.title_fg).bg(modal_bg))
        .block(
            Block::default()
                .title(" NGROK_AUTHTOKEN ")
                .borders(Borders::ALL)
                .border_type(palette.border_type)
                .border_style(Style::default().fg(palette.border_fg))
                .style(Style::default().bg(modal_bg)),
        );
    f.render_widget(input, modal_chunks[1]);

    let footer = if let Some(message) = error_message {
        Paragraph::new(Line::from(Span::styled(
            message.to_string(),
            Style::default().fg(palette.danger_fg).bg(modal_bg),
        )))
    } else {
        Paragraph::new(Line::from(Span::styled(
            ui_language.text(
                "[Enter] Save  [Esc] Quit  [Paste/Ctrl+V] Insert token",
                "[Enter] 儲存  [Esc] 離開  [Paste/Ctrl+V] 貼上 token",
            ),
            Style::default().fg(palette.muted_fg).bg(modal_bg),
        )))
    };
    f.render_widget(footer, modal_chunks[2]);
}

fn render_toast(f: &mut Frame, palette: Palette, msg: &str, pos: (u16, u16)) {
    let area = f.area();
    let (col, row) = pos;
    let label = format!(" {msg} ");
    let w = u16::try_from(terminal_cell_width(&label))
        .unwrap_or(u16::MAX)
        .min(area.width);
    let x = col.saturating_add(1).min(area.width.saturating_sub(w));
    let y = if row > 0 { row - 1 } else { row + 1 }.min(area.height.saturating_sub(1));
    let toast_area = Rect::new(x, y, w, 1);
    let toast_widget = Paragraph::new(label).style(
        Style::default()
            .bg(palette.toast_bg)
            .fg(palette.toast_fg)
            .add_modifier(Modifier::BOLD),
    );
    f.render_widget(toast_widget, toast_area);
}

#[cfg(test)]
mod tests {
    use super::state::{AppState, ToolMode, UiLanguage};
    use super::{
        LogView, TUI_PALETTE, UsageAnimationState, draw_chatgpt_connector_refresh_notice, draw_mode_select,
        draw_settings, draw_tui_header, draw_ui, export_logs_to_dir, key_is_clipboard_paste,
        localize_log_message, mask_mcp_path_in_log, normalize_ngrok_authtoken_input,
        pad_right_to_cell_width, parse_terminal_profile_choice, terminal_cell_width,
        text_input_key_is_cancel, trim_line, wrap_log_message,
    };
    use crate::tunnel::{TunnelProvider, TunnelStatus};
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use ratatui::{Terminal, backend::TestBackend, layout::Rect};
    use std::collections::HashMap;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn terminal_buffer_text(terminal: &Terminal<TestBackend>) -> String {
        let buffer = terminal.backend().buffer();
        let area = buffer.area;
        (0..area.height)
            .map(|row| {
                let mut text = String::new();
                let mut column = 0;
                while column < area.width {
                    let symbol = buffer[(column, row)].symbol();
                    text.push_str(symbol);
                    // A real terminal uses the next cell for the wide glyph.
                    column += super::terminal_cell_width(symbol).max(1) as u16;
                }
                text
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn mode_select_renders_english_and_traditional_chinese() {

        let mut english = Terminal::new(TestBackend::new(100, 24)).expect("create terminal");
        english
            .draw(|frame| draw_mode_select(frame, UiLanguage::English, None))
            .expect("draw english mode selection");
        let english_text = terminal_buffer_text(&english);
        assert!(english_text.lines().next().unwrap().contains("Select mode"));
        assert!(english_text.contains("Control Computer"));
        assert!(english_text.contains("Language: English"));
        assert!(!english_text.contains("Turns ChatGPT"));
        assert_eq!(english_text.matches("CatDesk").count(), 1);

        let mut chinese = Terminal::new(TestBackend::new(100, 24)).expect("create terminal");
        chinese
            .draw(|frame| draw_mode_select(frame, UiLanguage::TraditionalChinese, None))
            .expect("draw traditional chinese mode selection");
        let chinese_text = terminal_buffer_text(&chinese);
        let chinese_compact = chinese_text.replace(' ', "");
        assert!(chinese_compact.lines().next().unwrap().contains("選擇模式"));
        assert!(chinese_compact.contains("控制電腦"));
        assert!(!chinese_text.contains("讓 ChatGPT Web"));
        assert_eq!(chinese_text.matches("CatDesk").count(), 1);
        assert!(chinese_compact.contains("控制瀏覽器"));
        assert!(chinese_compact.contains("語言：繁體中文"));
        assert!(chinese_compact.contains("離開"));
    }

    #[test]
    fn startup_permission_branch_is_explicit_and_animates() {
        use super::{Mode, STARTUP_BRANCH_DURATION, StartupChoice, startup_choice};
        use crossterm::event::KeyCode;
        assert!(matches!(
            startup_choice(None, KeyCode::Char('2')),
            StartupChoice::Select(Mode::Browser)
        ));
        assert!(matches!(
            startup_choice(None, KeyCode::Enter),
            StartupChoice::Ignore
        ));
        assert!(matches!(
            startup_choice(Some(Mode::Browser), KeyCode::Char('1')),
            StartupChoice::Start(Mode::Browser, ToolMode::MultiTools)
        ));
        assert!(matches!(
            startup_choice(Some(Mode::Both), KeyCode::Char('2')),
            StartupChoice::Start(Mode::Both, ToolMode::ReadOnly)
        ));
        assert!(matches!(
            startup_choice(Some(Mode::Browser), KeyCode::Esc),
            StartupChoice::Back
        ));

        let mut terminal = Terminal::new(TestBackend::new(80, 18)).unwrap();
        terminal
            .draw(|frame| {
                draw_mode_select(
                    frame,
                    UiLanguage::TraditionalChinese,
                    Some((Mode::Browser, STARTUP_BRANCH_DURATION * 5 / 8)),
                )
            })
            .unwrap();
        let intermediate = terminal_buffer_text(&terminal).replace(' ', "");
        assert!(intermediate.contains("控制瀏覽器"));
        assert!(intermediate.contains("權限"));
        assert!(intermediate.contains("[1]"));
        assert!(!intermediate.contains("[1]讀"));
        assert!(!intermediate.contains("[2]唯"));
        terminal
            .draw(|frame| {
                draw_mode_select(
                    frame,
                    UiLanguage::TraditionalChinese,
                    Some((Mode::Browser, STARTUP_BRANCH_DURATION)),
                )
            })
            .unwrap();
        let complete = terminal_buffer_text(&terminal).replace(' ', "");
        assert!(complete.contains("[1]讀寫"), "{complete}");
        assert!(complete.contains("[2]唯讀"), "{complete}");
        assert!(complete.contains("控制瀏覽器›權限"));
        assert!(
            !complete
                .chars()
                .any(|ch| ('\u{2800}'..='\u{28ff}').contains(&ch))
        );
        // Ignore the top and bottom borders; there is no interior box or branch.
        let rendered = terminal_buffer_text(&terminal);
        let inner_rows = usize::from(terminal.backend().buffer().area.height - 2);
        assert!(rendered.lines().skip(1).take(inner_rows).all(|line| {
            !line
                .trim_matches(['│', '┃', '║'])
                .contains(['─', '│', '┌', '└', '┤'])
        }));
        assert!(!complete.contains("[2]控制瀏覽器"));
    }

    #[test]
    fn permission_branch_keeps_the_selected_row_in_place() {
        let mut terminal = Terminal::new(TestBackend::new(80, 18)).unwrap();
        let mut row = None;
        let mut first_prefix = 0;
        for elapsed in [
            std::time::Duration::ZERO,
            super::STARTUP_BRANCH_DURATION / 4,
            super::STARTUP_BRANCH_DURATION / 2,
            super::STARTUP_BRANCH_DURATION,
        ] {
            terminal
                .draw(|frame| {
                    draw_mode_select(
                        frame,
                        UiLanguage::English,
                        Some((super::Mode::Computer, elapsed)),
                    )
                })
                .unwrap();
            let screen = terminal_buffer_text(&terminal);
            let rows: Vec<_> = screen.lines().collect();
            let current_row = rows
                .iter()
                .position(|line| line.contains("Control Computer"))
                .unwrap();
            assert_eq!(*row.get_or_insert(current_row), current_row);
            for (offset, label) in ["Control Computer", "Control Browser", "Both"]
                .into_iter()
                .enumerate()
            {
                let line = rows[current_row + offset];
                assert_eq!(
                    super::terminal_cell_width(&line[..line.find(label).unwrap()]),
                    7
                );
            }
            for line in &rows[current_row..=current_row + 2] {
                assert!(line.chars().skip(1).take(6).all(|cell| cell == ' '));
            }
            let buffer = terminal.backend().buffer();
            assert!(
                buffer[(7, current_row as u16)]
                    .modifier
                    .contains(super::Modifier::BOLD)
            );
            for offset in [1, 2] {
                let cell = &buffer[(7, current_row as u16 + offset)];
                assert_eq!(cell.fg, TUI_PALETTE.muted_fg);
                assert!(!cell.modifier.contains(super::Modifier::BOLD));
            }
            if !elapsed.is_zero() {
                let heading = rows[current_row];
                let column = super::terminal_cell_width(&heading[..heading.find('P').unwrap()]);
                let first = rows[current_row + 1];
                let second = rows[current_row + 2];
                let first_start = first.find("[1]").unwrap();
                let second_start = second.find("[2]").unwrap();
                assert_eq!(super::terminal_cell_width(&first[..first_start]), column);
                assert_eq!(super::terminal_cell_width(&second[..second_start]), column);
                let visible = first[first_start..]
                    .trim_end_matches(['│', '┃', '║'])
                    .trim_end();
                assert!(visible.len() > first_prefix);
                assert!("[1] Read & write".starts_with(visible));
                first_prefix = visible.len();
            }
        }
        assert_eq!(first_prefix, "[1] Read & write".len());
    }

    #[test]
    fn startup_frame_fills_the_terminal_and_version_stays_in_place() {
        use super::{Mode, STARTUP_BRANCH_DURATION};
        let version = format!("CatDesk v{}", env!("CARGO_PKG_VERSION"));
        for (width, height) in [(80, 6), (80, 24), (80, 42)] {
            let bottom = height - 1;
            let footer_y = bottom - 1;
            let version_x = width - 3 - terminal_cell_width(&version) as u16;
            for language in [UiLanguage::English, UiLanguage::TraditionalChinese] {
                let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                terminal
                    .draw(|frame| draw_mode_select(frame, language, None))
                    .unwrap();
                let initial = terminal.backend().buffer().clone();
                let text = terminal_buffer_text(&terminal);
                let rows: Vec<_> = text.lines().collect();
                assert!(rows[0].contains(language.text("Select mode", "選擇模式")));
                assert_ne!(initial[(0, bottom)].symbol(), " ");
                assert_ne!(initial[(width - 1, bottom)].symbol(), " ");
                let footer = rows[usize::from(footer_y)];
                let x = footer.find(&version).unwrap();
                assert_eq!(terminal_cell_width(&footer[..x]), usize::from(version_x));
                assert!(footer.contains("[s]"));
                let version_cell = &initial[(version_x, footer_y)];
                assert_eq!(version_cell.fg, TUI_PALETTE.muted_fg);
                assert!(!version_cell.modifier.contains(super::Modifier::BOLD));

                for mode in [Mode::Computer, Mode::Browser, Mode::Both] {
                    for elapsed in [
                        std::time::Duration::ZERO,
                        STARTUP_BRANCH_DURATION / 2,
                        STARTUP_BRANCH_DURATION,
                    ] {
                        terminal
                            .draw(|frame| {
                                draw_mode_select(frame, language, Some((mode, elapsed)))
                            })
                            .unwrap();
                        let selected = terminal.backend().buffer();
                        for y in 0..=bottom {
                            for x in 0..width {
                                if y == 0 || y == bottom || x == 0 || x == width - 1 {
                                    assert_eq!(initial[(x, y)], selected[(x, y)], "frame at {x}, {y}");
                                }
                            }
                        }
                        for x in version_x..width - 1 {
                            assert_eq!(initial[(x, footer_y)], selected[(x, footer_y)]);
                        }
                        let text = terminal_buffer_text(&terminal);
                        let footer = text.lines().nth(usize::from(footer_y)).unwrap();
                        assert!(footer.contains("[Esc]"));
                        assert_eq!(text.matches(&version).count(), 1);
                    }
                }
            }
        }
    }

    #[test]
    fn startup_narrow_footer_prioritizes_shortcuts_over_the_version() {
        use super::{Mode, STARTUP_BRANCH_DURATION};
        for language in [UiLanguage::English, UiLanguage::TraditionalChinese] {
            for (width, height) in [(40, 12), (24, 8), (20, 6)] {
                let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                let mut footer_y = None;
                for mode in [None, Some(Mode::Computer), Some(Mode::Browser), Some(Mode::Both)] {
                    let selection = mode.map(|mode| (mode, STARTUP_BRANCH_DURATION));
                    terminal
                        .draw(|frame| draw_mode_select(frame, language, selection))
                        .unwrap();
                    let screen = terminal_buffer_text(&terminal);
                    assert!(!screen.contains("CatDesk v"), "{screen}");
                    let (y, footer) = screen
                        .lines()
                        .enumerate()
                        .find(|(_, line)| line.contains("[s]") && line.contains("[q]"))
                        .unwrap_or_else(|| panic!("{screen}"));
                    assert_eq!(*footer_y.get_or_insert(y), y, "{screen}");
                    if mode.is_some() {
                        assert!(footer.contains("[Esc]"), "{screen}");
                        assert!(screen.contains(language.text("[2] Read-only", "[2] 唯讀")));
                    } else {
                        assert!(footer.contains("[l]"), "{screen}");
                        assert!(screen.contains(language.text("[3] Both", "[3] 兩者皆用")));
                    }
                }
            }
        }
    }

    #[test]
    fn startup_choices_stay_near_the_top_at_different_heights() {
        use super::{Mode, STARTUP_BRANCH_DURATION};
        let mut option_y = None;
        for height in [9, 24, 42] {
            let mut terminal = Terminal::new(TestBackend::new(80, height)).unwrap();
            for mode in [None, Some(Mode::Computer), Some(Mode::Browser), Some(Mode::Both)] {
                let selection = mode.map(|mode| (mode, STARTUP_BRANCH_DURATION));
                terminal
                    .draw(|frame| draw_mode_select(frame, UiLanguage::English, selection))
                    .unwrap();
                let screen = terminal_buffer_text(&terminal);
                let lines: Vec<_> = screen.lines().collect();
                let last_option = if mode.is_some() { "[2] Read-only" } else { "[3] Both" };
                let option_row = lines.iter().position(|line| line.contains(last_option)).unwrap();
                assert_eq!(*option_y.get_or_insert(option_row), option_row, "{screen}");
                let shortcut_row = usize::from(height - 2);
                assert!(lines[shortcut_row].contains("[s] Settings"), "{screen}");
                let gap = &lines[option_row + 1..shortcut_row];
                assert_eq!(gap.len(), usize::from(height - 8), "{screen}");
                assert!(
                    gap.iter().all(|line| line.chars().all(|ch| {
                        ch.is_whitespace() || matches!(ch, '│' | '┃' | '║')
                    })),
                    "{screen}"
                );
            }
        }
    }

    #[test]
    fn cloudflare_prompts_keep_completed_steps_and_append_the_next_step() {
        use super::CloudflareSetupPage::{Hostname, Token};

        for (width, height) in [(44, 24), (100, 30)] {
            for language in [UiLanguage::English, UiLanguage::TraditionalChinese] {
                for keep_saved_token in [false, true] {
                    let masked = super::prompt_value("private-test-token", true);
                    let host_label = language.text("Public hostname", "公開網域");
                    let hostname = "catdesk.example.com";
                    let copied = language.text(" (copied)", "（已複製）");
                    let token_submit = language.text("Press Enter to continue.", "按 Enter 繼續。");
                    let render = |page, scroll| {
                        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                        let mut layout = (Rect::default(), 0);
                        terminal
                            .draw(|frame| {
                                layout = super::draw_cloudflare_setup_prompt(
                                    frame, language, &masked, hostname, page, keep_saved_token,
                                    Some(copied), None, scroll,
                                );
                            })
                            .unwrap();
                        let screen = terminal_buffer_text(&terminal);
                        let (link, scroll_limit) = layout;
                        let buffer = terminal.backend().buffer();
                        let field_x = link.x + 3;
                        assert_eq!(buffer[(link.x, link.y)].symbol(), "1", "{screen}");
                        let rows = screen.lines().collect::<Vec<_>>();
                        let url_row = rows.iter().position(|line| line.contains("https://dash.cloudflare.com"))
                            .expect("visible Cloudflare URL") as u16;
                        assert!(url_row < link.bottom(), "{screen}");
                        for row in url_row..link.bottom() {
                            assert!(
                                (link.x..field_x).all(|x| buffer[(x, row)].symbol() == " "),
                                "{screen}"
                            );
                            assert!(!buffer[(field_x, row)].symbol().trim().is_empty(), "{screen}");
                        }
                        let url = rows[usize::from(url_row)..usize::from(link.bottom())]
                            .iter()
                            .map(|row| row.replace(['│', ' '], ""))
                            .collect::<String>();
                        assert!(url.contains(super::CLOUDFLARE_SETUP_URL), "{screen}");
                        assert!(!screen.contains("private-test-token"), "{screen}");
                        assert!(!screen.contains("Ctrl+C"), "{screen}");
                        (screen, link, scroll_limit)
                    };
                    let (first, first_link, first_scroll) = render(Token, 0);
                    let first_rows = first.lines().collect::<Vec<_>>();
                    let locate = |rows: &[&str], label: &str| {
                        rows.iter().position(|line| line.contains(label))
                            .unwrap_or_else(|| panic!("missing {label:?}:\n{}", rows.join("\n")))
                    };
                    let field_row = |rows: &[&str], label: &str| {
                        rows.iter().position(|line| line.contains('┌') && line.contains(label))
                            .unwrap_or_else(|| panic!("missing field {label:?}:\n{}", rows.join("\n")))
                    };
                    let step_one = language.text("1. Open Tunnels in the Cloudflare", "1. 開啟 Cloudflare 後台");
                    let step_two = locate(&first_rows, "2. Create Tunnel");
                    assert!(locate(&first_rows, step_one) < step_two, "{first}");
                    assert!(locate(&first_rows, language.text("dashboard", "後台")) < step_two, "{first}");
                    let token_y = field_row(&first_rows, "Tunnel token");
                    let enter_y = locate(&first_rows, token_submit);
                    let host_y = field_row(&first_rows, host_label);
                    let copy = language.text("Copy the command", "複製含有 token");
                    let copy_prefix = first_rows[locate(&first_rows, copy)].split_once(copy).unwrap().0;
                    assert_eq!(terminal_cell_width(copy_prefix), usize::from(first_link.x + 3), "{first}");
                    assert!(step_two < token_y, "{first}");
                    assert_eq!(enter_y, token_y + 3, "{first}");
                    assert_eq!(host_y, enter_y + 1, "{first}");
                    assert_eq!(first_scroll, 0);
                    assert!(first_rows[token_y + 1].contains('>'), "{first}");
                    assert!(!first_rows[host_y + 1].contains('>'), "{first}");
                    assert!(!first.contains("Add route"), "{first}");
                    assert_eq!(first.contains(language.text("Leave blank", "留空就保留原本")), keep_saved_token);

                    for connecting in [true, false] {
                        if !connecting && !keep_saved_token {
                            continue;
                        }
                        let page = Hostname { connecting };
                        let (after, after_link, limit) = render(page, 0);
                        let rows = after.lines().collect::<Vec<_>>();
                        let next_host_y = field_row(&rows, host_label);
                        assert_eq!(after_link, first_link, "{after}");
                        assert_eq!(&rows[..=token_y], &first_rows[..=token_y], "{after}");
                        assert_eq!(rows[enter_y], first_rows[enter_y], "{after}");
                        assert!(rows[token_y + 1].contains(masked.as_ref()), "{after}");
                        assert!(!rows[token_y + 1].contains('>'), "{after}");
                        assert!(rows[next_host_y + 1].contains('>'), "{after}");
                        assert!(rows[next_host_y + 1].contains(hostname), "{after}");
                        assert!(after.contains(language.text("[Enter] Save", "[Enter] 儲存")), "{after}");
                        let host_step = if connecting {
                            language.text("4. Paste the Full hostname", "4. 把 Full hostname")
                        } else {
                            language.text("3. Confirm or edit", "3. 確認或修改")
                        };
                        assert!(locate(&rows, host_step) < next_host_y, "{after}");
                        assert!(locate(&rows, language.text("Enter to save", "按 Enter 儲存")) > next_host_y, "{after}");

                        if connecting {
                            let step_three = language.text("3. Once connected", "3. 等後台顯示已連線");
                            assert!(enter_y < locate(&rows, step_three), "{after}");
                            assert!(locate(&rows, step_three) < locate(&rows, host_step), "{after}");
                            let mut route_screens = after.clone();
                            for offset in 1..=limit {
                                let (scrolled, _, _) = render(page, offset);
                                let scrolled_rows = scrolled.lines().collect::<Vec<_>>();
                                assert_eq!(field_row(&scrolled_rows, host_label), next_host_y, "{scrolled}");
                                assert_eq!(locate(&scrolled_rows, step_three), locate(&rows, step_three), "{scrolled}");
                                route_screens.push_str(&scrolled);
                            }
                            for detail in [
                                language.text("Click the name of the tunnel", "點剛建立的 Tunnel 名稱"),
                                "Routes", "Published application", "Subdomain", "Domain",
                                "Path", "http://127.0.0.1:3200", "Add route",
                                language.text("No trailing /", "網址末尾不加 /"),
                            ] {
                                assert!(route_screens.contains(detail), "{detail}:\n{route_screens}");
                            }
                            if limit > 0 {
                                assert!(after.contains("↑/↓"), "{after}");
                            }
                        } else {
                            assert_eq!(limit, 0);
                            assert!(!after.contains("Add route"), "{after}");
                            assert!(!after.contains("Continue."), "{after}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn settings_show_the_selected_tunnel_without_exposing_the_token() {
        let mut terminal = Terminal::new(TestBackend::new(100, 55)).unwrap();
        terminal.draw(|frame| {
            draw_settings(
                frame,
                super::ShowDetailMode::Expanded,
                super::WidgetCornerStyle::Rounded,
                UiLanguage::English,
                false,
                false,
                false,
                "test-slug",
                None,
                TunnelProvider::Cloudflare,
                None,
                &super::UsageTotals::default(),
                super::ShowDetailMode::all().len() + super::WidgetCornerStyle::all().len() + 6,
                false,
                false,
            )
        }).unwrap();
        let text = terminal_buffer_text(&terminal);
        assert!(text.contains("Tunnel provider  [Cloudflare]"), "{text}");
        assert_eq!(super::prompt_value("test-cloudflare-token", true), "*********************");
    }

    #[test]
    fn settings_starts_at_widget_options_without_appearance_choices() {
        let mut terminal = Terminal::new(TestBackend::new(140, 50)).expect("create terminal");
        for language in [UiLanguage::English, UiLanguage::TraditionalChinese] {
            terminal
                .draw(|frame| {
                    draw_settings(
                        frame,
                        super::ShowDetailMode::Expanded,
                        super::WidgetCornerStyle::Rounded,
                        language,
                        false,
                        false,
                        false,
                        "test-slug",
                        None,
                        TunnelProvider::Ngrok,
                        None,
                        &super::UsageTotals::default(),
                        0,
                        false,
                        false,
                    )
                })
                .expect("draw settings");

            let text = terminal_buffer_text(&terminal);
            assert!(text.contains(language.text("Choose a widget detail mode", "選擇 Widget 詳細程度")));
            assert!(text.contains(language.text("Choose a widget corner style", "選擇 Widget 邊角樣式")));
            assert!(text.contains(language.text("> [1] Disable", "> [1] 停用")), "{text}");
            assert!(text.contains(language.text("[2] Expanded  [current]", "[2] 展開  [目前]")), "{text}");
            assert!(!text.contains(language.text("Choose a theme", "選擇主題")), "{text}");
        }
    }

    #[test]
    fn flow_telemetry_renders_request_meta() {
        let palette = TUI_PALETTE;
        let usage = super::state::UsageSummary::for_call(
            super::token_pricing::rate_for_model("gpt-6.2-astra"),
            22,
            217,
        );
        let line = super::flow_telemetry_line(
            Some(&usage),
            22,
            Some(10_000),
            91_600,
            &palette,
        );
        let text = line
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect::<String>();
        assert!(text.contains("⟨Req 22 · 81.6 s⟩"));
        assert!(text.contains("$0.002616"), "{text}");
        assert!(!text.contains("≈$"), "{text}");
    }

    #[test]
    fn flow_telemetry_does_not_shift_when_values_gain_digits() {
        let palette = TUI_PALETTE;
        let rate = super::token_pricing::rate_for_model("gpt-6.2-astra");
        let before = super::state::UsageSummary::for_call(rate, 9, 99);
        let after = super::state::UsageSummary::for_call(rate, 10, 100);

        let line_text = |usage: &super::state::UsageSummary, requests, now_millis| {
            super::center_dashboard_detail(
                super::flow_telemetry_line(Some(usage), requests, Some(10_000), now_millis, &palette),
                34,
                80,
            )
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect::<String>()
        };

        let before_text = line_text(&before, 9, 19_900);
        let after_text = line_text(&after, 10, 20_000);
        assert_eq!(
            before_text.chars().take_while(|ch| *ch == ' ').count(),
            after_text.chars().take_while(|ch| *ch == ' ').count()
        );
        assert_eq!(
            super::terminal_cell_width(&before_text),
            super::terminal_cell_width(&after_text)
        );
    }

    #[test]
    fn dashboard_tool_line_uses_the_graph_width_without_moving_the_router_anchor() {
        let text = "tools/call:a_long_tool_name_that_could_not_fit_the_old_dashboard_cap";
        assert!(super::terminal_cell_width(text) > super::FLOW_ROW_CELLS);
        let columns = 4..78;
        let line = super::dashboard_tool_line(text, super::Style::default(), 39, &columns);
        let line_text = line.to_string();
        assert!(line.width() <= columns.end);
        assert!(line_text.contains(text), "{line_text}");
        let center = dashboard_test_text_center_twice(&line_text, text);
        assert!(center.abs_diff(2 * 39) <= 1, "{line_text}");

        let narrow = super::dashboard_tool_line(text, super::Style::default(), 15, &(4..29));
        assert_eq!(narrow.width(), 29);
        assert!(narrow.to_string().trim_end().ends_with("..."));
    }

    #[test]
    fn usage_line_columns_do_not_shift_when_values_gain_digits() {
        let palette = TUI_PALETTE;
        let before = super::UsageAnimationFrame {
            usage: super::state::UsageTotals {
                tool_input_tokens: 9,
                tool_output_tokens: 99,
                total_tokens: 108,
                tool_call_count: 9,
            },
            cost_usd: 0.001,
            has_priced_tokens: true,
            has_unpriced_tokens: false,
        };
        let after = super::UsageAnimationFrame {
            usage: super::state::UsageTotals {
                tool_input_tokens: 10,
                tool_output_tokens: 100,
                total_tokens: 110,
                tool_call_count: 10,
            },
            cost_usd: 0.01,
            has_priced_tokens: true,
            has_unpriced_tokens: false,
        };

        let line_text = |frame: &super::UsageAnimationFrame| {
            super::usage_line(
                frame,
                ratatui::text::Span::raw("Session "),
                &palette,
                &super::USAGE_VALUE_WIDTHS,
                UiLanguage::English,
            )
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect::<String>()
        };

        let before_text = line_text(&before);
        let after_text = line_text(&after);
        for marker in ['↑', 'Σ', 'ƒ', '$'] {
            assert_eq!(
                before_text.find(marker),
                after_text.find(marker),
                "{marker} column shifted"
            );
        }
        assert_eq!(
            super::terminal_cell_width(&before_text),
            super::terminal_cell_width(&after_text)
        );
    }

    #[test]
    fn token_status_distinguishes_unpriced_usage_and_mixed_totals() {
        let render = |summary: &super::UsageSummary| {
            let mut row = super::UsageAnimationRow::default();
            let frame = row.update(summary, std::time::Instant::now());
            super::usage_line(
                &frame,
                ratatui::text::Span::raw("Session "),
                &TUI_PALETTE,
                &super::USAGE_VALUE_WIDTHS,
                UiLanguage::TraditionalChinese,
            )
            .to_string()
        };

        let mut summary = super::UsageSummary::for_call(None, 100, 20);
        let unpriced = render(&summary);
        assert!(unpriced.contains("未估價"), "{unpriced}");
        assert!(!unpriced.contains('$'), "{unpriced}");

        let priced = super::UsageSummary::for_call(
            super::token_pricing::rate_for_model("gpt-6.2-astra"),
            100,
            20,
        );
        summary.totals.merge(&priced.totals);
        summary.estimate.merge(priced.estimate);
        let mixed = render(&summary);
        assert!(mixed.contains("$0.00416"), "{mixed}");
        assert!(!mixed.contains("≈$"), "{mixed}");
        assert!(mixed.contains("+ 未估價"), "{mixed}");
    }

    #[test]
    fn reveal_button_uses_compact_normal_and_hover_styles() {
        let palette = TUI_PALETTE;

        let normal = super::reveal_button_span("Click to reveal", &palette, false);
        assert_eq!(normal.content.as_ref(), " Click to reveal ");
        assert_eq!(normal.style.fg, Some(palette.primary_fg));
        assert_eq!(normal.style.bg, Some(palette.muted_fg));

        let hovered = super::reveal_button_span("Click to reveal", &palette, true);
        assert_eq!(hovered.content.as_ref(), " Click to reveal ");
        assert_eq!(hovered.style.fg, Some(palette.toast_fg));
        assert_eq!(hovered.style.bg, Some(palette.toast_bg));
        assert!(
            hovered
                .style
                .add_modifier
                .contains(ratatui::style::Modifier::BOLD)
        );
    }

    #[test]
    fn reveal_button_hover_detects_only_button_cells() {
        let line = "  MCP Server URL  ▓▓▓▓  Click to reveal  ";
        let lines = vec![line.to_string()];
        let label_start = super::terminal_cell_width("  MCP Server URL  ▓▓▓▓  ");
        assert!(super::reveal_button_hovered(
            &lines,
            label_start as u16,
            0,
            UiLanguage::English,
        ));
        assert!(!super::reveal_button_hovered(
            &lines,
            0,
            0,
            UiLanguage::English,
        ));
    }

    #[test]
    fn formats_last_tool_call_elapsed() {
        assert_eq!(super::format_last_tool_call_elapsed(None, 12_300), "--");
        assert_eq!(
            super::format_last_tool_call_elapsed(Some(10_000), 22_300),
            "12.3 s"
        );
        assert_eq!(
            super::format_last_tool_call_elapsed(Some(1_000), 100_000),
            "99.0 s"
        );
        assert_eq!(
            super::format_last_tool_call_elapsed(Some(1_000), 100_001),
            "99+ s"
        );
    }

    #[test]
    fn dashboard_layout_dividers_match_borders_until_hovered_or_dragged() {
        use super::{DashboardEditor, DashboardView, MouseButton, MouseEvent, MouseEventKind};
        use crate::dashboard_layout::{DashboardLayout, DashboardPreference, SplitAxis};
        use ratatui::style::Color;

        fn colors(
            view: &DashboardView, editor: &DashboardEditor, cells: &[(u16, u16)],
        ) -> Vec<Option<Color>> {
            let mut terminal = Terminal::new(TestBackend::new(122, 42)).unwrap();
            terminal.draw(|frame| {
                super::draw_layout_editor_handles(
                    frame, view, editor, UiLanguage::English, std::time::Instant::now(),
                );
            }).unwrap();
            let buffer = terminal.backend().buffer();
            cells.iter().map(|&cell| buffer[cell].style().fg).collect()
        }
        let area = Rect::new(0, 0, 122, 39);
        let mouse = |kind, point: (u16, u16)| MouseEvent {
            kind, column: point.0, row: point.1, modifiers: KeyModifiers::NONE,
        };
        let idle = Some(super::TUI_PALETTE.border_fg);
        let active = Some(super::TUI_PALETTE.selection_fg);

        let mut editor = DashboardEditor::default();
        let mut view = DashboardView::place(area, true, None, Some(&editor));
        view.set_classic_handles(Rect::new(0, 0, 80, 24), Rect::new(0, 24, 122, 15), Some(12));
        view.set_attached_mascot_handle(Rect::new(80, 0, 42, 24), 122);
        let classic = view.classic.as_ref().unwrap().divider;
        let attached = view.attached_divider.as_ref().unwrap().area;
        let a = (attached.x, attached.y + 2);
        let b = (classic.x + 5, classic.y);
        assert_eq!(colors(&view, &editor, &[a,b]), [idle, idle]);
        editor.mouse(&view, mouse(MouseEventKind::Moved, a));
        assert_eq!(colors(&view, &editor, &[a,b]), [active, idle]);
        editor.mouse(&view, mouse(MouseEventKind::Down(MouseButton::Left), a));
        editor.mouse(&view, mouse(MouseEventKind::Drag(MouseButton::Left), b));
        assert_eq!(colors(&view, &editor, &[a,b]), [active, idle]);

        let mut editor = DashboardEditor {
            draft: Some(DashboardPreference::Tiled(DashboardLayout::default())),
            ..DashboardEditor::default()
        };
        let view = DashboardView::place(area, true, None, Some(&editor));
        let dividers = &view.tiled.as_ref().unwrap().1.dividers;
        let old = dividers.iter().find(|d| d.axis == SplitAxis::Horizontal).unwrap();
        let a = (old.area.x, old.area.y + 2);
        let other = dividers.iter().find(|d| !d.same_split(old)).unwrap();
        let b = (other.area.x + 5, other.area.y);
        assert_eq!(colors(&view, &editor, &[a,b]), [idle, idle]);
        editor.mouse(&view, mouse(MouseEventKind::Down(MouseButton::Left), a));
        editor.mouse(&view, mouse(MouseEventKind::Drag(MouseButton::Left), (a.0 + 6, a.1)));
        let moved = DashboardView::place(area, true, None, Some(&editor));
        let new = moved.tiled.as_ref().unwrap().1.dividers.iter().find(|d| d.same_split(old)).unwrap();
        assert_ne!(new.area.x, old.area.x);
        assert_eq!(colors(&moved, &editor, &[(new.area.x, a.1), b]), [active, idle]);
    }

    #[test]
    fn dashboard_layout_title_frames_pulse_only_until_the_first_title_drag() {
        use super::{DashboardEditor, DashboardView, MouseButton, MouseEvent, MouseEventKind};
        use crate::dashboard_layout::{DashboardLayout, DashboardPreference, Panel};
        use std::time::{Duration, Instant};

        fn sample(
            editor: &DashboardEditor, view: &DashboardView, now: Instant, panel: Rect,
        ) -> (String, ratatui::style::Style, ratatui::style::Style) {
            let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
            terminal.draw(|frame| {
                super::draw_layout_editor_handles(frame, view, editor, UiLanguage::English, now);
            }).unwrap();
            let buffer = terminal.backend().buffer();
            (
                terminal_buffer_text(&terminal),
                buffer[(panel.x + 1, panel.y)].style(),
                buffer[(panel.x + 3, panel.y)].style(),
            )
        }

        let now = Instant::now();
        let next_phase = now + Duration::from_millis(super::LAYOUT_HANDLE_PULSE_MS as u64);
        let mut editor = DashboardEditor {
            draft: Some(DashboardPreference::Tiled(DashboardLayout::default())),
            title_hint_started_at: Some(now),
            ..DashboardEditor::default()
        };
        let view = DashboardView::place(Rect::new(0, 0, 100, 30), true, None, Some(&editor));
        let log = view.panel(Panel::Logs).unwrap();
        let (bright, bright_border, bright_text) = sample(&editor, &view, now, log);
        let (dim, steady_border, steady_text) = sample(&editor, &view, next_phase, log);
        for title in ["[ Status ]", "[ Router ]", "[ Logs ]"] {
            assert!(bright.contains(title), "{bright}");
            assert!(dim.contains(title), "{dim}");
        }
        assert_eq!(bright, dim, "the titles never disappear");
        assert_ne!(bright_border, steady_border);
        assert_eq!(bright_text, steady_text);

        let mouse = |kind, column, row| MouseEvent {
            kind, column, row, modifiers: KeyModifiers::NONE,
        };
        let before = MouseEventKind::Down(MouseButton::Left);
        let movement = MouseEventKind::Drag(MouseButton::Left);
        let after = MouseEventKind::Up(MouseButton::Left);
        let divider = view.tiled.as_ref().unwrap().1.dividers[0].area;
        assert!(!editor.mouse(&view, mouse(before, divider.x, divider.y)));
        assert!(!editor.mouse(&view, mouse(movement, divider.x, divider.y - 1)));
        assert!(!editor.mouse(&view, mouse(after, divider.x, divider.y - 1)));
        assert!(editor.title_hint_started_at.is_some(), "resizing is not a title drag");

        assert!(!editor.mouse(&view, mouse(before, log.x + 2, log.y)));
        assert!(editor.title_hint_started_at.is_some(), "a click is not a drag");
        assert!(editor.mouse(&view, mouse(movement, log.x + 3, log.y)));
        editor.mouse(&view, mouse(after, log.x + 3, log.y));
        assert!(editor.title_hint_started_at.is_none());
        assert_eq!(sample(&editor, &view, now, log).1, steady_border);
        assert_eq!(sample(&editor, &view, next_phase, log).1, steady_border);
    }

    #[test]
    fn dashboard_layout_editor_docks_resizes_and_keeps_a_draft() {
        use super::{DashboardEditor, DashboardView, MouseButton, MouseEvent, MouseEventKind};
        use crate::dashboard_layout::{Panel, SplitAxis};
        let area = Rect::new(0, 0, 122, 39);
        let mut editor = DashboardEditor::default();
        let mouse = |kind, column, row| MouseEvent { kind, column, row, modifiers: KeyModifiers::NONE };

        let mut original = DashboardView::place(area, true, None, Some(&editor));
        original.set_classic_handles(
            Rect::new(0, 0, 122, 24), Rect::new(0, 24, 122, 15), Some(12),
        );
        assert!(original.tiled.is_none());
        let geometry = original.editable_geometry().unwrap();
        let log = geometry.panel(Panel::Logs).unwrap();
        let status = geometry.panel(Panel::Status).unwrap();
        let title = (log.x + 3, log.y);
        let dock = (status.right() - 1, status.y + status.height / 2);
        editor.mouse(&original, mouse(MouseEventKind::Down(MouseButton::Left), title.0, title.1));
        editor.mouse(&original, mouse(MouseEventKind::Drag(MouseButton::Left), dock.0, dock.1));
        assert!(editor.draft.is_none(), "moving is only committed on release");
        editor.mouse(&original, mouse(MouseEventKind::Up(MouseButton::Left), dock.0, dock.1));

        let moved = DashboardView::place(area, true, None, Some(&editor));
        let status = moved.panel(Panel::Status).unwrap();
        let logs = moved.panel(Panel::Logs).unwrap();
        assert_eq!(status.y, logs.y);
        assert!(status.right() < logs.x);

        let moved_layout = editor.draft.clone().unwrap();
        let divider = moved.tiled.as_ref().unwrap().1.dividers.iter()
            .find(|divider| divider.axis == SplitAxis::Horizontal).unwrap().area;
        let delta = 7;
        editor.mouse(&moved, mouse(MouseEventKind::Down(MouseButton::Left), divider.x, divider.y + 2));
        editor.mouse(&moved, mouse(MouseEventKind::Drag(MouseButton::Left), divider.x + delta, divider.y + 2));
        let resized = DashboardView::place(area, true, None, Some(&editor));
        assert_eq!(resized.panel(Panel::Status).unwrap().width, status.width + delta);

        editor.cancel_drag();
        assert_eq!(editor.draft, Some(moved_layout));
        editor.mouse(&moved, mouse(MouseEventKind::Down(MouseButton::Left), divider.x, divider.y + 2));
        editor.mouse(&moved, mouse(MouseEventKind::Up(MouseButton::Left), divider.x + delta, divider.y + 2));
        let resized = DashboardView::place(area, true, None, Some(&editor));
        assert_eq!(resized.panel(Panel::Status).unwrap().width, status.width + delta);
        assert_eq!(original.editable_geometry().unwrap().panel(Panel::Logs), Some(log));
    }

    #[test]
    fn dashboard_layout_renders_saved_panels_and_falls_back_when_small() {
        use super::{DashboardEditor, DashboardPresentation, DashboardView};
        use crate::dashboard_layout::{DashboardLayout, DashboardPreference, Dock, Panel};
        let workspace = std::env::temp_dir().join(format!("catdesk-layout-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&workspace).unwrap();
        let mut app = AppState::new_for_test(
            3200, workspace.to_string_lossy().into_owned(), workspace.join("config.toml")
        ).unwrap();
        app.is_returning_user = true;
        app.workspace_worker = true;
        app.ui_language = UiLanguage::English;
        app.log("INFO", "Fixture log".into());

        let mut saved = DashboardLayout::default();
        assert!(saved.dock(Panel::Logs, Panel::Router, Dock::Center));
        let saved = DashboardPreference::Tiled(saved);
        let original = saved.clone();
        let render = |width, height, saved, editor| {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            let mut logs = None;
            let mut view = DashboardView::default();
            terminal.draw(|frame| {
                draw_ui(
                    frame, &app, 0, true, &mut logs, None, None, false, &HashMap::new(),
                    &mut UsageAnimationState::default(),
                    Some(DashboardPresentation { saved, editor, view: &mut view }),
                );
            }).unwrap();
            (terminal_buffer_text(&terminal), view, logs.unwrap())
        };
        let (full, view, log_view) = render(122, 42, Some(&saved), None);
        let status = view.panel(Panel::Status).unwrap();
        let logs = view.panel(Panel::Logs).unwrap();
        let router = view.panel(Panel::Router).unwrap();
        assert_eq!(status.y, logs.y, "{full}");
        assert_eq!(log_view.area, logs);
        assert!(log_view.log_id_at(logs.x + 1, logs.y + 1).is_some());
        assert!(log_view.log_id_at(status.x + 1, logs.y + 1).is_none());
        assert!(router.y > status.y, "{full}");
        assert!(full.contains("Fixture log") && full.contains("Router"), "{full}");
        assert!(full.lines().nth(40).unwrap().contains("[l]"), "{full}");

        let (classic_before, normal_view, normal_logs) = render(122, 42, None, None);
        let open_editor = DashboardEditor::default();
        let (classic_edit, classic_view, classic_logs) = render(122, 42, None, Some(&open_editor));
        assert!(classic_view.tiled.is_none(), "{classic_edit}");
        assert_eq!(normal_view.status, classic_view.status);
        assert_eq!(normal_logs.area, classic_logs.area);
        let classic = classic_view.classic.as_ref().unwrap();
        let router_grip = classic.geometry.panel(Panel::Router).unwrap();
        let status_frame = classic.geometry.panel(Panel::Status).unwrap();
        let mascot_grip = classic_view.editable_geometry().unwrap().panel(Panel::Mascot).unwrap();
        assert!(classic_view.panel(Panel::Mascot).is_none(), "entering edit must not move Binagotchy");
        let width = usize::from(status_frame.right());
        for (area, title) in [
            (status_frame, "[ Status ]"),
            (router_grip, "[ Router ]"),
            (classic_logs.area, "[ Logs ]"),
            (mascot_grip, "[ Binagotchy ]"),
        ] {
            let title_row = classic_edit.lines().nth(usize::from(area.y)).unwrap();
            assert_eq!(
                title_row.find(title).map(|byte| terminal_cell_width(&title_row[..byte])),
                Some(usize::from(area.x + 1)),
                "{classic_edit}",
            );
        }
        for (row, (before, edited)) in classic_before.lines().zip(classic_edit.lines()).enumerate() {
            if row >= usize::from(classic_view.body.bottom())
                || [status_frame.y, router_grip.y, classic_logs.area.y].contains(&(row as u16))
            {
                continue;
            }
            // The mascot can animate, but neither panel nor graph may move on entry.
            let width = if row < usize::from(classic_logs.area.y) { width } else { 122 };
            assert_eq!(
                before.chars().take(width).collect::<String>(),
                edited.chars().take(width).collect::<String>(),
                "row {row}:\n{classic_before}\n{classic_edit}",
            );
        }
        let mouse = |kind, row| super::MouseEvent {
            kind, column: classic.divider.x + 5, row, modifiers: KeyModifiers::NONE,
        };
        let mut classic_editor = DashboardEditor::default();
        classic_editor.mouse(&classic_view, mouse(super::MouseEventKind::Down(super::MouseButton::Left), classic.divider.y));
        classic_editor.mouse(&classic_view, mouse(super::MouseEventKind::Up(super::MouseButton::Left), classic.divider.y - 4));
        assert!(matches!(classic_editor.draft, Some(DashboardPreference::Classic { .. })));
        let (_, resized_view, resized_logs) = render(122, 42, None, Some(&classic_editor));
        assert!(resized_view.tiled.is_none());
        assert_eq!(resized_logs.area.y + 4, normal_logs.area.y);
        assert_eq!(
            render(122, 42, classic_editor.draft.as_ref(), None).2.area,
            resized_logs.area
        );

        let mut mascot_editor = DashboardEditor::default();
        let move_mascot = |kind, column, row| super::MouseEvent {
            kind, column, row, modifiers: KeyModifiers::NONE,
        };
        mascot_editor.mouse(
            &classic_view,
            move_mascot(super::MouseEventKind::Down(super::MouseButton::Left), mascot_grip.x + 2, mascot_grip.y),
        );
        assert!(matches!(mascot_editor.drag, Some(super::DashboardDrag::Move(Panel::Mascot))));
        let target = classic_logs.area;
        mascot_editor.mouse(
            &classic_view,
            move_mascot(super::MouseEventKind::Up(super::MouseButton::Left),
                target.x + target.width / 2, target.y + target.height / 2),
        );
        assert!(matches!(mascot_editor.draft, Some(DashboardPreference::Tiled(_))));
        let (relocated, panes, _) = render(122, 42, None, Some(&mascot_editor));
        assert!(panes.panel(Panel::Mascot).unwrap().y > mascot_grip.y, "{relocated}");
        assert_eq!(relocated.matches("[ Binagotchy ]").count(), 1, "{relocated}");

        let editor = DashboardEditor { draft: Some(saved.clone()), ..DashboardEditor::default() };
        let (edited, edited_view, _) = render(122, 42, Some(&saved), Some(&editor));
        assert!(edited.contains("Edit layout") && edited.contains("[r] Reset"), "{edited}");
        assert_eq!(edited_view.panel(Panel::Logs), Some(logs));
        let (fallback, view, _) = render(45, 22, Some(&saved), Some(&editor));
        assert!(view.tiled.is_none(), "{fallback}");
        assert!(fallback.contains("Enlarge the terminal"), "{fallback}");
        assert_eq!(saved, original);
        assert_eq!(render(122, 42, Some(&saved), None).1.panel(Panel::Logs), Some(logs));

        std::fs::remove_dir_all(workspace).unwrap();
    }

    #[test]
    fn dashboard_layout_resizes_attached_mascot_and_hides_panels_without_deleting_logs() {
        use super::{
            DashboardEditor, DashboardPresentation, DashboardView, LogView, MouseButton,
            MouseEvent, MouseEventKind,
        };
        use crate::dashboard_layout::{DashboardPreference, Panel};

        fn render(app: &AppState, editor: &DashboardEditor) -> (String, DashboardView, Option<LogView>) {
            let mut terminal = Terminal::new(TestBackend::new(122, 42)).unwrap();
            let mut logs = None;
            let mut view = DashboardView::default();
            terminal.draw(|frame| {
                draw_ui(
                    frame, app, 0, true, &mut logs, None, None, false, &HashMap::new(),
                    &mut UsageAnimationState::default(),
                    Some(DashboardPresentation { saved: None, editor: Some(editor), view: &mut view }),
                );
            }).unwrap();
            (terminal_buffer_text(&terminal), view, logs)
        }
        let workspace = std::env::temp_dir().join(format!("catdesk-panel-controls-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&workspace).unwrap();
        let mut app = AppState::new_for_test(
            3200, workspace.to_string_lossy().into_owned(), workspace.join("config.toml")
        ).unwrap();
        app.ui_language = UiLanguage::English;
        app.is_returning_user = true;
        app.log("INFO", "Keep this log while its panel is hidden".into());

        let mut editor = DashboardEditor::default();
        let (before, frame, log_view) = render(&app, &editor);
        let original_logs = log_view.unwrap().area;
        let divider = frame.attached_divider.as_ref().unwrap();
        let original_width = divider.mascot_width;
        let x = divider.area.x + 1;
        let y = divider.area.y + 2;
        let event = |kind, column, row| MouseEvent { kind, column, row, modifiers: KeyModifiers::NONE };
        let down = MouseEventKind::Down(MouseButton::Left);
        let up = MouseEventKind::Up(MouseButton::Left);
        let drag = MouseEventKind::Drag(MouseButton::Left);
        editor.mouse(&frame, event(down, x, y));
        editor.mouse(&frame, event(drag, x - 9, y));
        editor.mouse(&frame, event(up, x - 9, y));
        assert!(matches!(editor.draft, Some(DashboardPreference::Classic { status_ratio: None, .. })));

        let (resized, frame, log_view) = render(&app, &editor);
        assert!(frame.tiled.is_none(), "{resized}");
        assert_eq!(frame.attached_divider.as_ref().unwrap().mascot_width, original_width + 9);
        assert_eq!(original_logs, log_view.unwrap().area);
        assert!(before.contains("[ Binagotchy ]") && resized.contains("[ Binagotchy ]"));

        let close = frame.close_area(Panel::Mascot).unwrap();
        editor.mouse(&frame, event(down, close.x + 1, close.y));
        editor.mouse(&frame, event(up, close.x + 1, close.y));
        let (no_mascot, frame, _) = render(&app, &editor);
        assert!(!no_mascot.contains("Binagotchy"), "{no_mascot}");
        assert_eq!(editor.hidden_panels(), vec![Panel::Mascot]);
        editor.add_panel_menu = true;
        let (add, _, _) = render(&app, &editor);
        assert!(add.contains("Add panel") && add.contains("[1] Binagotchy"), "{add}");
        assert!(editor.restore_panel(&frame, Panel::Mascot));
        editor.add_panel_menu = false;
        let (_, frame, _) = render(&app, &editor);
        assert_eq!(frame.attached_divider.as_ref().unwrap().mascot_width, original_width + 9);

        let close = frame.close_area(Panel::Logs).unwrap();
        editor.mouse(&frame, event(down, close.x + 1, close.y));
        editor.mouse(&frame, event(up, close.x + 1, close.y));
        let (no_logs, frame, log_view) = render(&app, &editor);
        assert!(!no_logs.contains("Keep this log"), "{no_logs}");
        assert!(log_view.is_none());
        assert!(app.logs.iter().any(|log| log.message.contains("Keep this log")));
        assert_eq!(editor.hidden_panels(), vec![Panel::Logs]);
        assert!(editor.restore_panel(&frame, Panel::Logs));
        let (restored, _, log_view) = render(&app, &editor);
        assert!(log_view.is_some() && restored.contains("Keep this log"), "{restored}");
        std::fs::remove_dir_all(workspace).unwrap();
    }

    #[test]
    fn main_dashboard_renders_traditional_chinese() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let workspace = std::env::temp_dir().join(format!("catdesk-main-zh-{unique}"));
        std::fs::create_dir_all(&workspace).expect("create workspace");
        let config_path = workspace.join("config.toml");
        let mut app =
            AppState::new_for_test(3200, workspace.to_string_lossy().into_owned(), config_path)
                .expect("create app");
        app.ui_language = UiLanguage::TraditionalChinese;
        app.log("WARN", "No local browser found in PATH".into());
        app.log("INFO", "MCP Server started on port 3200".into());

        let mut terminal = Terminal::new(TestBackend::new(180, 44)).expect("create terminal");
        let mut log_view = None;
        let revealed_logs = HashMap::new();
        let mut usage_animation = UsageAnimationState::default();
        terminal
            .draw(|frame| {
                draw_ui(
                    frame,
                    &app,
                    0,
                    true,
                    &mut log_view,
                    None,
                    None,
                    false,
                    &revealed_logs,
                    &mut usage_animation,
                    None,
                )
            })
            .expect("draw main dashboard");

        let text = terminal_buffer_text(&terminal).replace(' ', "");
        assert!(!text.contains("讓ChatGPTWeb變成程式代理"));
        assert!(!text.contains("遠端已連線"));
        for expected in [
            "狀態",
            "模式",
            "工具模式",
            "伺服器",
            "工作區",
            "本次工作階段",
            "累計",
            "瀏覽器○--",
            "等待連線",
            "你的電腦",
            "Req",
            "按鍵",
            "離開",
            "捲動",
            "最新",
            "匯出紀錄",
            "紀錄",
            "在PATH中找不到本機瀏覽器",
            "MCP伺服器已啟動，連接埠3200",
        ] {
            assert!(
                text.contains(expected),
                "missing translated text: {expected}"
            );
        }

        let _ = std::fs::remove_dir_all(workspace);
    }

    #[test]
    fn mcp_url_dashboard_keeps_keys_and_a_stable_bottom_version() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let workspace = std::env::temp_dir().join(format!("catdesk-dashboard-footer-{unique}"));
        std::fs::create_dir_all(&workspace).unwrap();
        let mut app = AppState::new_for_test(
            3200,
            workspace.to_string_lossy().into_owned(),
            workspace.join("config.toml"),
        )
        .unwrap();
        app.server_running = true;
        app.tunnel_status = Some(TunnelStatus::Running);
        app.public_url = Some("https://catdesk.invalid".into());
        app.mcp_slug = "demo".into();
        app.log("INFO", "MCP Server started on port 3200".into());
        let url = app.public_mcp_url().unwrap();
        let version = format!("CatDesk v{}", env!("CARGO_PKG_VERSION"));
        let revealed_logs = HashMap::new();
        let mut usage_animation = UsageAnimationState::default();
        let mut log_view = None;

        for language in [UiLanguage::English, UiLanguage::TraditionalChinese] {
            app.ui_language = language;
            for (width, height, wide) in [(110, 40, true), (44, 32, false)] {
                let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                for (connected, returning) in [(false, true), (true, true), (false, false)] {
                    if !wide && !returning {
                        continue;
                    }
                    app.remote_connected = connected;
                    app.is_returning_user = returning;
                    for reveal in [None, Some(std::time::Duration::from_secs(6))] {
                        terminal
                            .draw(|frame| {
                                draw_ui(
                                    frame,
                                    &app,
                                    0,
                                    true,
                                    &mut log_view,
                                    None,
                                    reveal,
                                    false,
                                    &revealed_logs,
                                    &mut usage_animation,
                                    None,
                                )
                            })
                            .unwrap();
                        let screen = terminal_buffer_text(&terminal);
                        let lines: Vec<_> = screen.lines().collect();
                        let top = if returning {
                            language.text("Status", "狀態")
                        } else {
                            language.text("What to do next?", "接下來怎麼做？")
                        };
                        assert!(lines[0].contains(top), "{screen}");
                        assert!(!screen.contains("Turns ChatGPT"), "{screen}");
                        assert!(!screen.contains("讓 ChatGPT Web"), "{screen}");
                        assert!(screen.contains(language.text("MCP Server URL", "MCP 伺服器 URL")));
                        if reveal.is_some() {
                            assert!(screen.contains(&url), "{screen}");
                            assert!(!screen.contains(super::MCP_URL_MASK), "{screen}");
                        } else {
                            assert!(screen.contains(super::MCP_URL_MASK), "{screen}");
                            // The hint can wrap onto a second line in a narrow terminal.
                            let button = language.text("Click to reveal", "點擊顯示");
                            let compact: String = screen
                                .chars()
                                .filter(|c| !c.is_whitespace() && !matches!(c, '│' | '┃' | '║'))
                                .collect();
                            assert!(compact.contains(&button.replace(' ', "")), "{screen}");
                            assert!(!screen.contains(&url), "{screen}");
                        }

                        let footer_row = height - 2;
                        let footer = lines[usize::from(footer_row)];
                        for label in ["[q]", "[Up/Down/Wheel]", "[End]", "[e]"] {
                            assert!(footer.contains(label), "{screen}");
                        }
                        assert_eq!(log_view.as_ref().unwrap().area.bottom(), height - 3);
                        if wide {
                            for description in [
                                language.text("Quit", "離開"),
                                language.text("Scroll", "捲動"),
                                language.text("Latest", "最新"),
                                language.text("Export logs", "匯出紀錄"),
                            ] {
                                assert!(footer.contains(description), "{screen}");
                            }
                            let x = terminal_cell_width(&footer[..footer.find(&version).unwrap()]);
                            assert_eq!(x + terminal_cell_width(&version), usize::from(width - 3));
                            assert_eq!(screen.matches(&version).count(), 1);
                            let cell = &terminal.backend().buffer()[(x as u16, footer_row)];
                            assert_eq!(cell.fg, TUI_PALETTE.muted_fg);
                            assert!(!cell.modifier.contains(super::Modifier::BOLD));
                        } else {
                            assert!(!screen.contains(&version), "{screen}");
                        }
                    }
                }
            }
        }
        std::fs::remove_dir_all(workspace).unwrap();
    }

    #[test]
    fn dashboard_highlights_only_the_running_mode_and_permissions() {
        use super::Mode;
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let workspace = std::env::temp_dir().join(format!("catdesk-dashboard-choices-{unique}"));
        std::fs::create_dir_all(&workspace).unwrap();
        let mut app = AppState::new_for_test(
            3200,
            workspace.to_string_lossy().into_owned(),
            workspace.join("config.toml"),
        )
        .unwrap();
        app.server_running = true;
        app.tunnel_status = Some(TunnelStatus::Running);
        app.is_returning_user = true;
        app.public_url = Some("https://catdesk.invalid".into());
        app.mcp_slug = "demo".into();
        let url = app.public_mcp_url().unwrap();
        let palette = TUI_PALETTE;
        let revealed_logs = HashMap::new();
        let mut usage_animation = UsageAnimationState::default();
        let mut log_view = None;

        for (language, width, modes, permissions) in [
            (
                UiLanguage::English,
                80,
                ["Control Computer", "Control Browser", "Both"],
                ["Read & write", "Read-only"],
            ),
            (
                UiLanguage::English,
                44,
                ["Computer", "Browser", "Both"],
                ["Read & write", "Read-only"],
            ),
            (
                UiLanguage::TraditionalChinese,
                80,
                ["控制電腦", "控制瀏覽器", "兩者皆用"],
                ["讀寫", "唯讀"],
            ),
            (
                UiLanguage::TraditionalChinese,
                44,
                ["電腦", "瀏覽器", "兩者"],
                ["讀寫", "唯讀"],
            ),
        ] {
            let mut terminal = Terminal::new(TestBackend::new(width, 24)).unwrap();
            app.ui_language = language;
            for (mode_index, mode) in [Mode::Computer, Mode::Browser, Mode::Both]
                .into_iter()
                .enumerate()
            {
                app.mode = mode;
                for (permission_index, permission) in [ToolMode::MultiTools, ToolMode::ReadOnly]
                    .into_iter()
                    .enumerate()
                {
                    app.tool_mode = permission;
                    terminal
                        .draw(|frame| {
                            draw_ui(
                                frame,
                                &app,
                                0,
                                true,
                                &mut log_view,
                                None,
                                Some(std::time::Duration::from_secs(6)),
                                false,
                                &revealed_logs,
                                &mut usage_animation,
                                None,
                            )
                        })
                        .unwrap();
                    let screen = terminal_buffer_text(&terminal);
                    let rows: Vec<_> = screen.lines().collect();
                    assert!(screen.contains(&url), "{screen}");
                    for key in ["[q]", "[Up/Down/Wheel]", "[End]", "[e]"] {
                        assert!(rows[22].contains(key), "{screen}");
                    }

                    for (row, title, choices, selected_index) in [
                        (2, language.text("Mode", "模式"), modes.as_slice(), mode_index),
                        (
                            3,
                            language.text("Tool mode", "工具模式"),
                            permissions.as_slice(),
                            permission_index,
                        ),
                    ] {
                        let line = rows[row];
                        assert!(line.contains(title), "{line}");
                        assert!(line.contains(&choices.join("  ")), "{line}");
                        assert!(!line.contains(['[', '(', ')', ']']), "{line}");
                        for (index, label) in choices.iter().enumerate() {
                            let start = line.find(label).unwrap();
                            let column = terminal_cell_width(&line[..start]) as u16;
                            let style = &terminal.backend().buffer()[(column, row as u16)];
                            let selected = index == selected_index;
                            let fg = if selected { palette.primary_fg } else { palette.muted_fg };
                            assert_eq!(style.fg, fg, "{line}: {label}");
                            assert!(
                                !style.modifier.contains(super::Modifier::BOLD),
                                "{line}: {label}"
                            );
                        }
                    }
                }
            }
        }
        std::fs::remove_dir_all(workspace).unwrap();
    }

    #[test]
    fn dashboard_combines_browser_detection_selection_and_bridge_status_on_one_row() {
        use super::browser::DetectedBrowser;
        use super::{Mode, Modifier};

        let workspace = std::env::temp_dir().join(format!("catdesk-browsers-row-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&workspace).unwrap();
        let mut app =
            AppState::new_for_test(3201, "/tmp/Project".into(), workspace.join("config.toml")).unwrap();
        app.ui_language = UiLanguage::English;
        let browser = |name: &str, supported: bool, target: Option<&str>| DetectedBrowser {
            name: name.into(),
            binary: name.to_ascii_lowercase(),
            path: format!("/usr/bin/{}", name.to_ascii_lowercase()),
            remote_debugging: supported,
            remote_debug_hint: String::new(),
            mcp_supported: supported,
            support_note: String::new(),
            remote_debug_active: target.is_some(),
            remote_debug_target: target.map(str::to_owned),
            remote_debug_pid: None,
        };
        let selected = browser("Brave", true, Some("127.0.0.1:9223"));
        app.selected_browser = Some(selected.clone());
        app.detected_browsers = vec![
            browser("Chrome", true, Some("127.0.0.1:9222")),
            browser("Firefox", false, None),
            selected,
        ];
        let palette = TUI_PALETTE;
        let mut terminal = Terminal::new(TestBackend::new(110, 34)).unwrap();
        for (mode, running, dot, status_color) in [
            (Mode::Both, true, "●", super::Color::Rgb(115, 165, 135)),
            (Mode::Computer, false, "○", palette.muted_fg),
            (Mode::Browser, false, "○", super::Color::Rgb(188, 141, 94)),
        ] {
            app.mode = mode;
            app.devtools_running = running;
            terminal
                .draw(|frame| {
                    draw_ui(
                        frame,
                        &app,
                        0,
                        true,
                        &mut None,
                        None,
                        None,
                        false,
                        &HashMap::new(),
                        &mut UsageAnimationState::default(),
                        None,
                    )
                })
                .unwrap();
            let screen = terminal_buffer_text(&terminal);
            let (y, row) = screen.lines().enumerate().find(|(_, row)| row.contains("Browsers")).unwrap();
            assert!(row.contains(&format!("{dot} Brave (127.0.0.1:9223)  Chrome  Firefox")), "{row}");
            for obsolete in [
                "DevTools", "Local browsers", "Remote dbg support", "Remote dbg active",
                "Selected browser", "Selected target", "127.0.0.1:9222",
            ] {
                assert!(!screen.contains(obsolete), "{screen}");
            }
            for (label, color, dim) in [
                (dot, status_color, false),
                ("Brave", palette.primary_fg, false),
                ("Chrome", palette.muted_fg, false),
                ("Firefox", palette.muted_fg, true),
            ] {
                let x = terminal_cell_width(&row[..row.find(label).unwrap()]);
                let cell = &terminal.backend().buffer()[(x as u16, y as u16)];
                assert_eq!(cell.fg, color, "{row}");
                assert_eq!(cell.modifier.contains(Modifier::DIM), dim, "{row}");
            }
        }

        let compact = super::status_browsers_line(&app, &palette, 38, super::Style::default());
        let text: String = compact.spans.iter().map(|span| span.content.as_ref()).collect();
        assert!(compact.width() <= 38, "{text}");
        assert!(text.contains("○ Brave (127.0.0.1:9223) +2"), "{text}");
        std::fs::remove_dir_all(workspace).unwrap();
    }

    #[test]
    fn dashboard_keeps_router_geometry_when_a_workspace_binds_a_session() {
        use super::workspace_router::DashboardRouting;
        let workspace = std::env::temp_dir().join(format!(
            "catdesk-topology-test-{}",
            uuid::Uuid::new_v4(),
        ));
        std::fs::create_dir_all(&workspace).unwrap();
        let local_workspace = "/tmp/current/CatDesk";
        let mut app =
            AppState::new_for_test(3201, local_workspace.into(), workspace.join("config.toml"))
                .unwrap();
        app.server_running = true;
        app.tunnel_status = Some(TunnelStatus::Running);
        app.is_returning_user = true;
        app.mcp_slug = "local-demo".into();
        let own_base = "https://catdesk.invalid";
        let peer_paths = [
            "/tmp/fake-peer-account/fake-peer-token/Docs",
            "/tmp/fake-peer-account/fake-peer-session/We\x1b\u{202e}b",
        ];
        let palette = TUI_PALETTE;
        let render = |terminal: &mut Terminal<TestBackend>, app: &AppState, reveal: bool| {
            let mut log_view = None;
            let mut usage_animation = UsageAnimationState::default();
            terminal
                .draw(|frame| {
                    draw_ui(
                        frame,
                        app,
                        0,
                        true,
                        &mut log_view,
                        None,
                        reveal.then(|| std::time::Duration::from_secs(6)),
                        false,
                        &HashMap::new(),
                        &mut usage_animation,
                        None,
                    )
                })
                .unwrap();
            terminal_buffer_text(terminal)
        };

        let assert_idle_ports = |terminal: &Terminal<TestBackend>, screen: &str| {
            let rows: Vec<_> = screen.lines().collect();
            let top = rows
                .iter()
                .position(|row| row.contains("╭────────╮"))
                .unwrap_or_else(|| panic!("missing Router while idle:\n{screen}"));
            let router_x = terminal_cell_width(&rows[top][..rows[top].find('╭').unwrap()]);
            for (offset, name, stroke, left_port) in
                [(1, "CatDesk", '━', '┥'), (2, "Docs", '─', '┤'), (3, "Web", '─', '┤')]
            {
                let row = rows[top + offset];
                assert!(row.contains(name), "{screen}");
                let port = row.find(left_port).unwrap();
                assert!(row[..port].ends_with(stroke), "{screen}");
                assert_eq!(router_x, terminal_cell_width(&row[..port]), "{screen}");
                assert!(!row[port..].contains(['├', '┝']), "{screen}");
                let buffer = terminal.backend().buffer();
                let y = (top + offset) as u16;
                assert_eq!(buffer[(router_x as u16, y)].fg, palette.border_fg, "{screen}");
                assert_eq!(
                    buffer[(router_x as u16 - 1, y)].fg,
                    super::DASHBOARD_WAITING_RAIL_COLOR,
                    "{screen}"
                );
            }
            assert!(rows[top + 4].contains("╰────────╯"), "{screen}");
            (top, router_x)
        };
        let health_colors = |terminal: &Terminal<TestBackend>, screen: &str| {
            let (y, row) = screen
                .lines()
                .enumerate()
                .find(|(_, row)| {
                    let scoped = row.trim_matches(['│', '┃', '║']);
                    (scoped.contains("╭────────╮") && scoped.contains("MCP") && scoped.contains("ngrok"))
                        || scoped.split_whitespace().take(2).eq(["MCP", "ngrok"])
                })
                .unwrap_or_else(|| panic!("missing link labels:\n{screen}"));
            ["MCP", "ngrok"].map(|name| {
                let x = terminal_cell_width(&row[..row.find(name).unwrap()]);
                terminal.backend().buffer()[(x as u16, y as u16)].fg
            })
        };
        for language in [UiLanguage::English, UiLanguage::TraditionalChinese] {
            app.ui_language = language;
            let peers_label = language.text("Other workers", "其他工作區");
            let remote_label = language.text("Remote connected", "遠端已連線");
            for (width, height) in [(80, 24), (44, 24), (266, 53)] {
                let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                app.workspace_worker = true;
                app.dashboard_routing = Some(DashboardRouting::for_test(&peer_paths));
                app.server_running = true;
                app.tunnel_status = Some(TunnelStatus::Running);
                app.public_url = Some(own_base.to_owned());
                let url = app.public_mcp_url().unwrap();
                let screen = render(&mut terminal, &app, false);
                let rows: Vec<_> = screen.lines().collect();
                assert!(screen.contains(super::MCP_URL_MASK), "{screen}");
                assert!(!screen.contains(&url));
                let (top, router_x) = assert_idle_ports(&terminal, &screen);
                assert!(!screen.contains(peers_label), "{screen}");
                assert!(!screen.contains(remote_label), "{screen}");
                assert!(!screen.contains(['✅', '❌']), "{screen}");
                if width >= 80 {
                    assert_eq!(health_colors(&terminal, &screen), [palette.success_fg; 2]);
                }
                for hidden in ["fake-peer-account", "fake-peer-token", "fake-peer-session"] {
                    assert!(!screen.contains(hidden), "{screen}");
                }
                assert!(!screen.contains('\x1b'));
                for key in ["[q]", "[Up/Down/Wheel]", "[End]", "[e]"] {
                    assert!(rows[usize::from(height - 2)].contains(key), "{screen}");
                }

                let revealed = render(&mut terminal, &app, true);
                assert!(revealed.contains(&url), "{revealed}");
                assert_idle_ports(&terminal, &revealed);
                assert!(!revealed.contains(['✅', '❌']), "{revealed}");

                app.dashboard_routing.as_mut().unwrap().workspaces[0]
                    .sessions
                    .push(dashboard_test_session("Hn4Q8rA"));
                app.remote_connected = true;
                let connected = render(&mut terminal, &app, false);
                assert!(!connected.contains(remote_label), "{connected}");
                let connected_rows: Vec<_> = connected.lines().collect();
                let status_width = if width >= 120 {
                    width - super::TUI_MASCOT_BLOCK_WIDTH
                } else {
                    width
                };
                for offset in [0, 1, 3, 4] {
                    // The adjacent mascot animates independently of the Status panel.
                    let status_row = |row| super::trim_line(row, usize::from(status_width));
                    assert_eq!(
                        status_row(rows[top + offset]),
                        status_row(connected_rows[top + offset]),
                        "{connected}"
                    );
                }
                let connected_port = connected_rows[top + 2].find('┤').unwrap();
                assert_eq!(
                    terminal_cell_width(&connected_rows[top + 2][..connected_port]),
                    router_x,
                    "{connected}"
                );
                assert!(connected_rows[top + 2].contains("Docs"), "{connected}");
                let (left, right) = dashboard_test_session_spans(connected_rows[top + 2]);
                assert!(left > 0 && left == right, "{connected}");
                assert!(connected_rows[top + 2].contains("├─"), "{connected}");
                assert!(connected_rows[top + 2].contains("Hn4Q8rA"), "{connected}");
                if width == 80 && language == UiLanguage::English {
                    println!(
                        "80x24 waiting then connected\n{}\n\n{}",
                        rows[top..=top + 4].join("\n"),
                        connected_rows[top..=top + 4].join("\n")
                    );
                }
                app.remote_connected = false;
            }

            let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
            app.workspace_worker = true;
            app.dashboard_routing = None;
            app.tunnel_status = None;
            app.server_running = false;
            app.public_url = None;
            let single = render(&mut terminal, &app, false);
            assert!(!single.contains(['✅', '❌']), "{single}");
            assert_eq!(health_colors(&terminal, &single), [palette.danger_fg, palette.muted_fg]);
            assert!(
                single.lines().any(|row| row.contains("CatDesk") && row.contains("━┥ Router │")),
                "{single}"
            );

            app.dashboard_routing = Some(DashboardRouting::for_test(&[
                "/tmp/Docs", "/tmp/A", "/tmp/B", "/tmp/C", "/tmp/D",
            ]));
            app.server_running = true;
            app.tunnel_status = Some(TunnelStatus::Stopped);
            let summarized = render(&mut terminal, &app, false);
            let rows: Vec<_> = summarized.lines().collect();
            let top = rows.iter().position(|row| row.contains("╭────────╮")).unwrap();
            assert!(rows[top + 2].contains("Docs") && rows[top + 2].contains("─┤"), "{summarized}");
            assert!(rows[top + 3].contains('A') && rows[top + 3].contains("─┤"), "{summarized}");
            assert!(rows[top + 4].contains("╰────────╯"), "{summarized}");
            assert!(rows[top + 5].contains("+3"), "{summarized}");
            assert!(!summarized.contains(['✅', '❌']), "{summarized}");
            assert_eq!(health_colors(&terminal, &summarized), [palette.success_fg, palette.danger_fg]);

            app.workspace_worker = false;
            app.tunnel_status = Some(TunnelStatus::Running);
            let standalone = render(&mut terminal, &app, false);
            assert!(!standalone.contains("Router"));
            assert!(!standalone.contains(peers_label));
            assert!(!standalone.contains("Docs"));
            assert!(!standalone.contains(['✅', '❌']), "{standalone}");
            assert_eq!(health_colors(&terminal, &standalone), [palette.success_fg; 2]);
            assert!(standalone.contains("ChatGPT Web"));
        }
        std::fs::remove_dir_all(workspace).unwrap();
    }

    fn dashboard_test_session(label: &str) -> super::workspace_router::DashboardSession {
        super::workspace_router::DashboardSession {
            key: super::workspace_router::dashboard_session_key(label),
            label: label.into(),
            instruction: None,
        }
    }

    fn dashboard_test_instruction(
        model_name: &str,
        environment: super::instruction_model::Environment,
    ) -> super::workspace_router::DashboardInstruction {
        super::workspace_router::DashboardInstruction {
            model_name: model_name.into(),
            environment,
        }
    }

    #[test]
    fn dashboard_connects_colored_routes_to_aligned_ports_on_one_router() {
        use super::instruction_model::Environment;
        use super::state::{FlowDirection, ServerUiEvent};
        use super::workspace_router::{
            DashboardRouting, DashboardWorkspace, dashboard_session_key,
        };
        use std::collections::HashSet;

        let workspace = std::env::temp_dir().join(format!(
            "catdesk-session-ports-{}",
            uuid::Uuid::new_v4(),
        ));
        std::fs::create_dir_all(&workspace).unwrap();
        let mut app =
            AppState::new_for_test(3201, "/tmp/current/w1".into(), workspace.join("config.toml"))
                .unwrap();
        app.workspace_worker = true;
        app.server_running = true;
        app.tunnel_status = Some(TunnelStatus::Running);
        app.is_returning_user = true;
        app.public_url = Some("https://catdesk.invalid".into());
        app.dashboard_routing = Some(DashboardRouting {
            workspaces: vec![
                DashboardWorkspace {
                    name: Some("w1".into()),
                    local: true,
                    sessions: vec![dashboard_test_session("Hn4Q8rA"), dashboard_test_session("Hn4Q8rB")],
                },
                DashboardWorkspace {
                    name: Some("CatDesk".into()),
                    local: false,
                    sessions: vec![dashboard_test_session("7Mcf3D")],
                },
                DashboardWorkspace {
                    name: Some("w2".into()),
                    local: false,
                    sessions: Vec::new(),
                },
            ],
        });
        let workspaces = &mut app.dashboard_routing.as_mut().unwrap().workspaces;
        workspaces[0].sessions[0].instruction =
            Some(dashboard_test_instruction("GPT-6.2 Astra", Environment::Dot));
        workspaces[0].sessions[1].instruction =
            Some(dashboard_test_instruction("Unknown", Environment::Chat));
        workspaces[1].sessions[0].instruction =
            Some(dashboard_test_instruction("vendor/model-123", Environment::Work));
        app.apply_server_ui_event(ServerUiEvent::RecordFlow {
            flow_id: "session-activity-test".into(),
            dashboard_session: Some(dashboard_session_key("Hn4Q8rB")),
            events: vec!["tools/call:read".into()],
            direction: FlowDirection::Forward,
            turn_usage: None,
        });
        let motion = app.flows[0].anim_queue.front_mut().unwrap();
        motion.start_cells = super::FLOW_ROW_CELLS;
        motion.end_cells = super::FLOW_ROW_CELLS;
        motion.ends_ms = motion.started_ms + 30_000;

        let palette = TUI_PALETTE;
        for language in [UiLanguage::English, UiLanguage::TraditionalChinese] {
            app.ui_language = language;
            for (width, height) in [(44, 24), (80, 24), (266, 53)] {
                let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                terminal
                    .draw(|frame| {
                        draw_ui(
                            frame,
                            &app,
                            0,
                            true,
                            &mut None,
                            None,
                            None,
                            false,
                            &HashMap::new(),
                            &mut UsageAnimationState::default(),
                            None,
                        );
                    })
                    .unwrap();
                let screen = terminal_buffer_text(&terminal);
                let rows: Vec<_> = screen.lines().collect();
                let (y, header) = rows
                    .iter()
                    .enumerate()
                    .find(|(_, row)| row.contains("╭────────╮"))
                    .unwrap_or_else(|| panic!("missing route header:\n{screen}"));
                let (workspace_title, mcp, ngrok) = if width >= 80 {
                    (language.text("Workspace", "工作區"), "MCP", "ngrok")
                } else {
                    (language.text("WS", "工作區"), "M", "ng")
                };
                let remote = "ChatGPT";
                assert!(!header.contains("ChatGPT Web"), "{screen}");
                let router_start = header.find("╭────────╮").unwrap();
                let router_x = terminal_cell_width(&header[..router_start]);
                let router_end = router_x + terminal_cell_width("╭────────╮") - 1;
                assert!(
                    header[..router_start]
                        .trim_start_matches(['│', '┃', '║'])
                        .split_whitespace()
                        .eq([workspace_title, mcp]),
                    "{screen}"
                );
                let right_header = &header[router_start + "╭────────╮".len()..];
                assert!(right_header.trim_start().starts_with(ngrok), "{screen}");
                let remote_x = terminal_cell_width(&header[..header.rfind(remote).unwrap()]);
                let buffer = terminal.backend().buffer();
                for label in [mcp, ngrok] {
                    let x = terminal_cell_width(&header[..header.rfind(label).unwrap()]);
                    let caption = &buffer[(x as u16, y as u16)];
                    assert!(caption.modifier.contains(super::Modifier::DIM), "{screen}");
                }
                assert!(
                    !buffer[(remote_x as u16, y as u16)]
                        .modifier
                        .contains(super::Modifier::DIM),
                    "{screen}"
                );
                assert_eq!(
                    terminal_cell_width(&rows[y + 5][..rows[y + 5].find("╰────────╯").unwrap()]),
                    router_x,
                    "{screen}"
                );
                assert!(rows[y + 2].contains("┥ Router ┝"), "{screen}");
                assert_eq!(screen.matches("Router").count(), 1, "{screen}");
                assert!(rows[y + 1].contains("│ ━"), "{screen}");
                assert!(!rows[y + 2].contains("w1"), "{screen}");
                let workspace_center = dashboard_test_text_center_twice(header, workspace_title);
                for (offset, name) in [(1, "w1"), (3, "CatDesk"), (4, "w2")] {
                    let name_center = dashboard_test_text_center_twice(rows[y + offset], name);
                    assert!(name_center.abs_diff(workspace_center) <= 1, "{screen}");
                }
                assert!(!rows[y..=y + 5].iter().any(|row| row.contains(['╱', '╲'])), "{screen}");

                let mut colors = HashSet::new();
                for (row, prefix, active, local) in [
                    (y + 1, "Hn4Q8rA", false, true),
                    (y + 2, "Hn4Q8rB", true, true),
                    (y + 3, "7Mcf3D", false, false),
                ] {
                    let (stroke, left_joint, right_joint) = if local {
                        ('━', '┥', '┝')
                    } else {
                        ('─', '┤', '├')
                    };
                    let lane = rows[row];
                    let left_port = lane.find(left_joint).unwrap();
                    let right_port = left_port + lane[left_port..].find(right_joint).unwrap();
                    let left_rail = &lane[..left_port];
                    assert!(left_rail.ends_with(stroke), "{screen}");
                    assert!(!left_rail.contains(['┬', '├', '╰', '╱', '╲', '\\', '/']), "{screen}");
                    assert!(lane[right_port..].starts_with(&format!("{right_joint}{stroke}")), "{screen}");
                    let (left, right) = dashboard_test_session_spans(lane);
                    assert_eq!(left, right, "{lane}");
                    assert_eq!(terminal_cell_width(&lane[..left_port]), router_x, "{screen}");
                    assert_eq!(terminal_cell_width(&lane[..right_port]), router_end, "{screen}");
                    let session_x = terminal_cell_width(&lane[..lane.find(prefix).unwrap()]);
                    let session_center = 2 * session_x + terminal_cell_width(prefix);
                    let remote_center = 2 * remote_x + terminal_cell_width(remote);
                    assert!(session_center.abs_diff(remote_center) <= 1, "{screen}");
                    let buffer = terminal.backend().buffer();
                    let rail_color = super::dashboard_session_color(dashboard_session_key(prefix));
                    assert!(colors.insert(rail_color), "{screen}");
                    let color = if active {
                        let glow = super::dashboard_glow_style(rail_color).fg.unwrap();
                        assert_ne!(glow, rail_color, "{screen}");
                        glow
                    } else {
                        rail_color
                    };
                    for x in (router_x - left..router_x).chain(router_end + 1..=router_end + right) {
                        let cell = &buffer[(x as u16, row as u16)];
                        assert_eq!(cell.fg, color, "{screen}");
                        assert_eq!(cell.modifier.contains(super::Modifier::BOLD), active, "{screen}");
                    }
                    for x in [router_x, router_end] {
                        let cell = &buffer[(x as u16, row as u16)];
                        assert_eq!(cell.fg, palette.border_fg, "{screen}");
                        assert!(!cell.modifier.contains(super::Modifier::BOLD), "{screen}");
                    }
                    assert_eq!(buffer[(session_x as u16, row as u16)].fg, palette.primary_fg, "{screen}");
                }
                for (offset, label, environment) in [
                    (1, "Hn4Q8rA (GPT-6.2 Astra · Dot)", "Dot"),
                    (2, "Hn4Q8rB (Unknown · Chat)", "Chat"),
                    (3, "7Mcf3D (vendor/model-123 · Work)", "Work"),
                ] {
                    let row = rows[y + offset];
                    if width >= 80 {
                        let start = row
                            .find(label)
                            .unwrap_or_else(|| panic!("{label}: {screen}"));
                        let open_paren = start + label.find('(').unwrap();
                        let environment_position = start + label.rfind(environment).unwrap();
                        for position in [open_paren, environment_position] {
                            let x = terminal_cell_width(&row[..position]) as u16;
                            let cell = &buffer[(x, (y + offset) as u16)];
                            assert_eq!(cell.fg, palette.muted_fg);
                            assert!(!cell.modifier.contains(super::Modifier::BOLD), "{screen}");
                        }
                    } else {
                        assert!(!row.contains('('), "{screen}");
                    }
                }
                let idle = rows[y + 4];
                assert!(idle.contains("w2") && idle.contains("─┤        │"), "{screen}");
                let buffer = terminal.backend().buffer();
                assert_eq!(buffer[(router_x as u16, (y + 4) as u16)].fg, palette.border_fg);
                assert_eq!(
                    buffer[((router_x - 1) as u16, (y + 4) as u16)].fg,
                    super::DASHBOARD_WAITING_RAIL_COLOR
                );
                assert!(!screen.contains("v1/"), "{screen}");
                if language == UiLanguage::English && width == 80 {
                    println!("80x24 session switchboard\n{}", rows[y..=y + 5].join("\n"));
                }
            }
        }
        std::fs::remove_dir_all(workspace).unwrap();
    }

    #[test]
    fn dashboard_glow_sweeps_both_rails_in_the_event_direction() {
        use super::{Color, DashboardMotion, FlowDirection, Style};

        let base = Color::Rgb(86, 111, 134);
        let glow = super::dashboard_glow_style(base);
        let lit = glow.fg.unwrap();
        let Color::Rgb(r, g, b) = lit else {
            panic!("the glow should be RGB");
        };
        assert!(r > 86 && g > 111 && b > 134);

        let paint = |direction, lit_cells: usize| {
            let motion = Some(DashboardMotion {
                direction,
                lit: lit_cells,
                session: None,
            });
            [0, 4].into_iter()
                .flat_map(|start| {
                    super::dashboard_link_stroke(
                        motion, 8, start, 4, "━", Style::default().fg(base), glow,
                    )
                })
                .flat_map(|span| vec![span.style.fg.unwrap(); span.width()])
                .collect::<Vec<_>>()
        };
        let quarter = super::FLOW_ROW_CELLS / 4;
        assert_eq!(
            paint(FlowDirection::Forward, quarter),
            [lit, lit, base, base, base, base, base, base],
        );
        assert_eq!(
            paint(FlowDirection::Forward, 3 * quarter),
            [lit, lit, lit, lit, lit, lit, base, base],
        );
        assert_eq!(
            paint(FlowDirection::Backward, quarter),
            [base, base, base, base, base, base, lit, lit],
        );
        assert_eq!(
            paint(FlowDirection::Backward, 3 * quarter),
            [base, base, lit, lit, lit, lit, lit, lit],
        );
        assert_eq!(paint(FlowDirection::Forward, 0), [base; 8]);
    }

    #[test]
    fn dashboard_route_colors_stay_subdued_and_distinct_as_sessions_grow() {
        let sessions: Vec<_> = (0..32)
            .map(|index| dashboard_test_session(&format!("session-{index}")))
            .collect();
        let unique: std::collections::HashSet<_> = sessions
            .iter()
            .map(|session| super::dashboard_session_color(session.key))
            .collect();
        assert_eq!(unique.len(), sessions.len());
        for color in unique {
            let super::Color::Rgb(r, g, b) = color else {
                panic!("unexpected route color: {color:?}");
            };
            assert!([r, g, b].into_iter().all(|channel| (80..=150).contains(&channel)));
        }
    }

    #[test]
    fn dashboard_route_color_survives_rebinding_and_a_new_neighbor() {
        use super::workspace_router::{DashboardRouting, DashboardSession};

        let workspace = std::env::temp_dir().join(format!(
            "catdesk-route-identity-{}",
            uuid::Uuid::new_v4(),
        ));
        std::fs::create_dir_all(&workspace).unwrap();
        let app =
            AppState::new_for_test(3201, "/tmp/Local".into(), workspace.join("config.toml")).unwrap();
        let palette = TUI_PALETTE;
        let mut dashboard = DashboardRouting::for_test(&["/tmp/Local", "/tmp/Other"]);
        dashboard.workspaces[0].local = true;
        dashboard.workspaces[0].sessions.push(DashboardSession {
            key: [4; 32],
            label: "Original".into(),
            instruction: None,
        });

        let paint = |routing: &DashboardRouting, label: &str| {
            let lines = super::dashboard_routed_lanes(
                &app, &palette, Rect::new(0, 0, 74, 14), Some(routing), None,
            ).lines;
            let lane = lines
                .iter()
                .find(|line| line.spans.iter().any(|span| span.content == label))
                .unwrap();
            lane.spans.iter()
                .filter(|span| span.content.starts_with(['─', '━']))
                .map(|span| span.style.fg.unwrap())
                .collect::<Vec<_>>()
        };

        let original = paint(&dashboard, "Original");
        assert_eq!(original.len(), 2);
        assert_eq!(original[0], original[1]);

        // This digest sorted first and used the same starting slot in the old
        // snapshot palette, which used to change the original session's color.
        let mut neighbor = [4; 32];
        neighbor[1] = 0;
        neighbor[2] = 18;
        neighbor[3] = 19;
        let rebound = dashboard.workspaces[0].sessions.pop().unwrap();
        dashboard.workspaces[1].sessions.push(rebound);
        dashboard.workspaces[0].sessions.push(DashboardSession {
            key: neighbor,
            label: "Neighbor".into(),
            instruction: None,
        });
        assert_eq!(paint(&dashboard, "Original"), original);
        assert_ne!(paint(&dashboard, "Neighbor"), original);
        std::fs::remove_dir_all(workspace).unwrap();
    }

    fn dashboard_test_text_center_twice(row: &str, label: &str) -> usize {
        let start = row.find(label).unwrap_or_else(|| panic!("missing {label} in {row}"));
        2 * terminal_cell_width(&row[..start]) + terminal_cell_width(label)
    }

    fn dashboard_test_session_spans(lane: &str) -> (usize, usize) {
        let (left, router) = lane.split_once(['┤', '┥']).unwrap();
        let (_, right) = router.split_once(['├', '┝']).unwrap();
        let is_stroke = |cell: &char| matches!(cell, '─' | '━');
        (
            left.chars().rev().take_while(is_stroke).count(),
            right.chars().take_while(is_stroke).count(),
        )
    }

    #[test]
    fn dashboard_route_spans_stay_symmetric_with_even_workspace_counts() {
        use super::workspace_router::{DashboardRouting, DashboardWorkspace};
        let local = std::env::temp_dir().join(format!("catdesk-symmetric-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&local).unwrap();
        let app = AppState::new_for_test(3201, "/tmp/w1".into(), local.join("config.toml")).unwrap();
        let palette = TUI_PALETTE;

        for count in [2, 4] {
            let dashboard = DashboardRouting {
                workspaces: ["w1", "CatDesk", "W", "Playground"][..count]
                    .iter()
                    .enumerate()
                    .map(|(index, name)| DashboardWorkspace {
                        name: Some((*name).into()),
                        local: index == 0,
                        sessions: if index % 2 == 1 {
                            vec![dashboard_test_session(&format!("Even0{index}"))]
                        } else {
                            Vec::new()
                        },
                    })
                    .collect(),
            };
            for width in [38, 74, 260] {
                let lines = super::dashboard_routed_lanes(
                    &app, &palette, Rect::new(0, 0, width, 18), Some(&dashboard), None,
                ).lines;
                let lanes: Vec<String> = lines.iter()
                    .map(|line| line.spans.iter().map(|s| s.content.as_ref()).collect())
                    .filter(|line: &String| line.contains("Even0"))
                    .collect();
                assert_eq!(lanes.len(), count / 2, "{lanes:?}");
                for lane in lanes {
                    let (left, right) = dashboard_test_session_spans(&lane);
                    assert!(left > 0 && left == right, "{width} columns: {lane}");
                }
            }
        }
        std::fs::remove_dir_all(local).unwrap();
    }

    #[test]
    fn dashboard_workspace_group_keeps_every_session_route_straight() {
        use super::workspace_router::{DashboardRouting, DashboardWorkspace};
        let local = std::env::temp_dir().join(format!("catdesk-route-group-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&local).unwrap();
        let app = AppState::new_for_test(3201, "/tmp/w1".into(), local.join("config.toml")).unwrap();
        let ids = ["Hn4Q8rA", "Hn4Q8rB", "Hn4Q8rC"];

        for session_count in [2, 3] {
            let dashboard = DashboardRouting {
                workspaces: vec![
                    DashboardWorkspace {
                        name: Some("w1".into()),
                        local: true,
                        sessions: ids[..session_count].iter().map(|id| dashboard_test_session(id)).collect(),
                    },
                    DashboardWorkspace {
                        name: Some("CatDesk".into()),
                        local: false,
                        sessions: vec![dashboard_test_session("7Mcf3D")],
                    },
                ],
            };
            for width in [38, 74, 260] {
                let lines = super::dashboard_routed_lanes(
                    &app,
                    &TUI_PALETTE,
                    Rect::new(0, 0, width, 14),
                    Some(&dashboard),
                    None,
                ).lines;
                let text: Vec<String> = lines.iter()
                    .map(|line| line.spans.iter().map(|span| span.content.as_ref()).collect())
                    .collect();
                let cell = |row: &str, glyph: char| {
                    terminal_cell_width(&row[..row.find(glyph).unwrap()])
                };
                let router_x = cell(&text[1], '╭');
                let solo_row = &text[2 + session_count];
                let rails = dashboard_test_session_spans(solo_row);
                assert!(rails.0 > 0 && rails.0 == rails.1, "{text:?}");
                assert!(solo_row.starts_with(' ') && solo_row.contains("CatDesk"), "{text:?}");
                for (index, id) in ids[..session_count].iter().enumerate() {
                    let row = &text[2 + index];
                    assert!(row.starts_with(' ') && row.contains(id), "{text:?}");
                    assert_eq!(row.contains("w1"), index == 0, "{text:?}");
                    let rail = row.find('━').unwrap();
                    let port = row.find('┥').unwrap();
                    assert!(row[..rail].ends_with(" │ "), "{text:?}");
                    assert!(row[rail..port].chars().all(|glyph| glyph == '━'), "{text:?}");
                    assert_eq!(cell(row, '┥'), router_x, "{text:?}");
                    assert_eq!(dashboard_test_session_spans(row), rails, "{text:?}");
                }
                assert_eq!(cell(&text[3 + session_count], '╰'), router_x, "{text:?}");
            }
        }
        std::fs::remove_dir_all(local).unwrap();
    }

    #[test]
    fn dashboard_session_lanes_do_not_retruncate_disambiguated_ids() {
        use super::workspace_router::{DashboardRouting, DashboardWorkspace};
        let local = std::env::temp_dir().join(format!("catdesk-dense-lanes-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&local).unwrap();
        let app = AppState::new_for_test(3201, "/tmp/w1".into(), local.join("config.toml")).unwrap();
        let dashboard = DashboardRouting {
            workspaces: vec![DashboardWorkspace {
                name: Some("w1".into()),
                local: true,
                sessions: ["abcdef1234567890A", "abcdef1234567890B"]
                    .into_iter().map(dashboard_test_session).collect(),
            }],
        };
        let lines = super::dashboard_routed_lanes(
            &app,
            &TUI_PALETTE,
            Rect::new(0, 0, 28, 12),
            Some(&dashboard),
            None,
        ).lines;
        let text: String = lines
            .iter()
            .flat_map(|line| &line.spans)
            .map(|span| span.content.as_ref())
            .collect();
        assert!(!text.contains("abcdef"), "{text}");
        assert!(text.contains("+2"), "{text}");

        let wide: Vec<String> = super::dashboard_routed_lanes(
            &app, &TUI_PALETTE, Rect::new(0, 0, 260, 14), Some(&dashboard), None,
        ).lines
        .iter()
        .map(|line| line.spans.iter().map(|span| span.content.as_ref()).collect())
        .collect();
        let remote_center = dashboard_test_text_center_twice(&wide[1], "ChatGPT");
        for (index, label) in ["abcdef1234567890A", "abcdef1234567890B"].into_iter().enumerate() {
            let id_center = dashboard_test_text_center_twice(&wide[2 + index], label);
            assert!(id_center.abs_diff(remote_center) <= 1, "{wide:?}");
        }
        std::fs::remove_dir_all(local).unwrap();
    }

    #[test]
    fn dashboard_shortens_the_model_before_environment_without_moving_the_route() {
        use super::instruction_model::Environment;
        use super::workspace_router::DashboardRouting;
        let root = std::env::temp_dir().join(format!("catdesk-route-model-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let name = "WorkspaceWithAReallyLongNameThatWouldOtherwiseFillTheAvailableRoom";
        let app = AppState::new_for_test(3201, format!("/tmp/{name}"), root.join("config.toml"))
            .unwrap();
        let mut dashboard = DashboardRouting::for_test(&[&app.workspace_root]);
        dashboard.workspaces[0].local = true;
        dashboard.workspaces[0].sessions.push(dashboard_test_session("91d3a7"));

        let render = |snapshot: &DashboardRouting, width| {
            let topology = super::dashboard_routed_lanes(
                &app,
                &TUI_PALETTE,
                Rect::new(0, 0, width, 24),
                Some(snapshot),
                None,
            );
            let rows: Vec<String> = topology.lines.iter().map(|line| line.to_string()).collect();
            (topology.center_x, rows)
        };
        for (width, suffix) in [
            (40, ""),
            (50, " (Dot)"),
            (54, " (Dot)"),
            (55, " (Dot)"),
            (64, " (GPT-6... · Dot)"),
            (80, " (GPT-6.2 Astra · Dot)"),
        ] {
            dashboard.workspaces[0].sessions[0].instruction = None;
            let (before_x, before) = render(&dashboard, width);
            dashboard.workspaces[0].sessions[0].instruction =
                Some(dashboard_test_instruction("GPT-6.2 Astra", Environment::Dot));
            let (after_x, after) = render(&dashboard, width);
            assert_eq!(before_x, after_x);
            assert_eq!(before[1], after[1]);
            assert_eq!(after[2], format!("{}{suffix}", before[2]), "{width} columns");
            assert!(terminal_cell_width(&after[2]) <= usize::from(width), "{after:?}");
            let (left, right) = dashboard_test_session_spans(&after[2]);
            assert!(left > 0 && left == right, "{after:?}");
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn dashboard_keeps_the_latest_tool_visible_above_logs_with_multiple_workspaces() {
        use super::workspace_router::DashboardRouting;

        let workspace = std::env::temp_dir().join(format!(
            "catdesk-dashboard-tool-{}",
            uuid::Uuid::new_v4(),
        ));
        std::fs::create_dir_all(&workspace).unwrap();
        let mut app =
            AppState::new_for_test(3201, "/tmp/Project".into(), workspace.join("config.toml")).unwrap();
        app.ui_language = UiLanguage::English;
        app.workspace_worker = true;
        app.is_returning_user = true;
        app.server_running = true;
        app.remote_connected = true;
        app.public_url = Some("https://catdesk.invalid".into());
        let mut routing = DashboardRouting::for_test(&["/tmp/Docs", "/tmp/Playground"]);
        routing.workspaces[0].sessions.push(dashboard_test_session("SessionA"));
        routing.workspaces[1].sessions.push(dashboard_test_session("SessionB"));
        app.dashboard_routing = Some(routing);
        app.record_flow("earlier", &["tools/call:read".into()], super::FlowDirection::Forward);
        app.record_flow("latest", &["tools/call:run_command".into()], super::FlowDirection::Forward);
        app.log("INFO", "log stays visible".into());

        for (width, height, logs_height) in [(44, 24, 3), (80, 24, 3), (110, 34, 3), (266, 53, 22)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            let mut log_view = None;
            terminal
                .draw(|frame| {
                    draw_ui(
                        frame,
                        &app,
                        0,
                        true,
                        &mut log_view,
                        None,
                        None,
                        false,
                        &HashMap::new(),
                        &mut UsageAnimationState::default(),
                        None,
                    );
                })
                .unwrap();
            let screen = terminal_buffer_text(&terminal);
            let rows: Vec<_> = screen.lines().collect();
            let router_bottom = rows.iter().position(|row| row.contains("╰────────╯")).unwrap();
            let logs_top = rows.iter().position(|row| row.contains(" Logs ")).unwrap();
            assert_eq!(log_view.unwrap().area.height, logs_height, "{screen}");
            let request_rows = &rows[router_bottom + 1..logs_top];
            let router_center = dashboard_test_text_center_twice(rows[router_bottom], "╰────────╯");
            let action_row = request_rows.iter().find(|row| row.contains("run_command")).unwrap();
            let action_center = dashboard_test_text_center_twice(action_row, "run_command");
            assert!(action_center.abs_diff(router_center) <= 1, "{screen}");
            if width >= 110 {
                let usage_row = request_rows.iter().find(|row| row.contains("⟨Req")).unwrap();
                let start = usage_row.find('↓').unwrap();
                let end = usage_row.find('⟩').unwrap() + '⟩'.len_utf8();
                let usage_center = dashboard_test_text_center_twice(usage_row, &usage_row[start..end]);
                assert!(usage_center.abs_diff(router_center) <= 1, "{screen}");
            }
            assert!(screen.contains("SessionA") && screen.contains("SessionB"), "{screen}");
            assert!(screen.contains("log stays visible"), "{screen}");
        }
        std::fs::remove_dir_all(workspace).unwrap();
    }

    #[test]
    fn dashboard_draws_one_topology_when_activity_starts_and_ends() {
        use super::FlowDirection;
        use super::workspace_router::DashboardRouting;

        let workspace = std::env::temp_dir().join(format!(
            "catdesk-topology-transition-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&workspace).unwrap();
        let mut app = AppState::new_for_test(3201, "/tmp/Project".into(), workspace.join("config.toml"))
            .unwrap();
        app.server_running = true;
        app.tunnel_status = Some(TunnelStatus::Running);
        app.public_url = Some("https://catdesk.invalid".into());
        app.is_returning_user = true;
        let peers = ["/test/private-account/Docs", "/test/private-token/Playground"];
        let render = |terminal: &mut Terminal<TestBackend>,
                      app: &AppState,
                      animated: bool,
                      bootstrapping: bool| {
            terminal
                .draw(|frame| {
                    draw_ui(
                        frame,
                        app,
                        0,
                        true,
                        &mut None,
                        None,
                        None,
                        false,
                        &HashMap::new(),
                        &mut UsageAnimationState::default(),
                        None,
                    )
                })
                .unwrap();
            let screen = terminal_buffer_text(terminal);
            let local = app.ui_language.text("Your computer", "你的電腦");
            let short = app.ui_language.text("Computer", "電腦");
            let full_width = terminal.backend().buffer().area.width >= 80;
            if full_width && !app.workspace_worker {
                assert_eq!(screen.matches(local).count(), 1, "{screen}");
            }
            assert!(!screen.contains("private-account") && !screen.contains("private-token"));
            let lines: Vec<_> = screen.lines().collect();
            assert_eq!(screen.contains("Router"), app.workspace_worker, "{screen}");
            assert!(lines[lines.len() - 2].contains("[e]"), "{screen}");
            assert!(lines[lines.len() - 2].contains("[q]"), "{screen}");
            if !bootstrapping {
                assert!(screen.contains(super::MCP_URL_MASK), "{screen}");
            }
            if app.workspace_worker {
                assert_eq!(screen.matches("╭────────╮").count(), 1, "{screen}");
                assert_eq!(screen.matches("╰────────╯").count(), 1, "{screen}");
                assert!(
                    lines.iter().any(|row| row.contains("Project") && row.contains("━┥")),
                    "{screen}"
                );
                assert!(!screen.contains("├─") && !screen.contains("┝━"), "{screen}");
                return screen;
            }
            assert_eq!(
                screen.matches("ChatGPT Web").count() + screen.matches("─ Web").count(),
                1,
                "{screen}"
            );

            let (y, route) = lines.iter().enumerate().find(|(_, row)| {
                row.contains("ChatGPT Web") || row.contains("─ Web")
            }).unwrap();
            let remote_label = if route.contains("ChatGPT Web") { "ChatGPT Web" } else { "Web" };
            let without_border = |row: &str| {
                row.trim_matches(['│', '┃', '║']).trim().to_owned()
            };
            assert!(without_border(lines[y - 2]).is_empty(), "{screen}");
            let header = without_border(lines[y - 1]);
            let labels: Vec<_> = header.split_whitespace().collect();
            assert_eq!(labels.len(), 2, "{screen}");
            assert_eq!(labels[0], "MCP", "{screen}");
            assert!(["ngrok", "ng"].contains(&labels[1]), "{screen}");
            let line = without_border(route);
            let nodes: Vec<_> = line.split('─').map(str::trim).filter(|s| !s.is_empty()).collect();
            assert!(nodes[0] == local || (!full_width && nodes[0] == short), "{screen}");
            assert_eq!(nodes, [nodes[0], remote_label], "{screen}");
            let dash = route[..route.find(remote_label).unwrap()].rfind('─').unwrap();
            let x = terminal_cell_width(&route[..dash]) as u16;
            let cell = &terminal.backend().buffer()[(x, y as u16)];
            let waiting = super::DASHBOARD_WAITING_RAIL_COLOR;
            let expected = if animated {
                super::dashboard_glow_style(waiting).fg.unwrap()
            } else {
                waiting
            };
            assert_eq!(cell.fg, expected, "{screen}");
            assert_eq!(cell.modifier.contains(super::Modifier::BOLD), animated, "{screen}");
            screen
        };
        let set_motion = |app: &mut AppState, event: &str| {
            app.record_flow("sample-flow", &[event.to_owned()], FlowDirection::Backward);
            // Stay mid-motion across the draw without relying on wall-clock timing.
            let segment = app.flows[0].anim_queue.front_mut().unwrap();
            segment.start_cells = 12;
            segment.end_cells = 12;
            segment.ends_ms = segment.started_ms + 5_000;
        };

        for language in [UiLanguage::English, UiLanguage::TraditionalChinese] {
            app.ui_language = language;
            for (width, height) in [(80, 24), (80, 44), (110, 44), (44, 24)] {
                for (worker, peer_paths) in [
                    (false, &peers[..0]),
                    (true, &peers[..0]),
                    (true, &peers[..]),
                ] {
                    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                    app.workspace_worker = worker;
                    app.dashboard_routing = worker.then(|| DashboardRouting::for_test(peer_paths));
                    app.flows.clear();
                    app.remote_connected = false;
                    let idle = render(&mut terminal, &app, false, false);

                    set_motion(&mut app, "tools/call:preview_read");
                    let active = render(&mut terminal, &app, true, false);
                    if width == 110 && !worker {
                        assert!(active.contains("preview_read"), "{active}");
                    }
                    if width == 80 && height == 24 && peer_paths.len() == 2 {
                        for (phase, screen) in [("idle", idle), ("active", active)] {
                            let rows: Vec<_> = screen.lines().collect();
                            let top = rows.iter().position(|row| row.contains("╭────────╮")).unwrap();
                            let bottom = rows.iter().position(|row| row.contains("╰────────╯")).unwrap();
                            println!(
                                "80x24 {} {phase}\n{}",
                                language.label(),
                                rows[top..=bottom].join("\n")
                            );
                        }
                    }

                    app.flows.clear();
                    app.remote_connected = false;
                    let settled = render(&mut terminal, &app, false, false);
                    assert!(!settled.contains("preview_read"), "{settled}");

                    if width == 80 && height == 24 {
                        set_motion(&mut app, "server/discover");
                        let bootstrap = render(&mut terminal, &app, true, true);
                        assert!(
                            bootstrap.lines().next().unwrap().contains(
                                language.text("MCP bootstrap", "MCP 初始化")
                            ),
                            "{bootstrap}"
                        );
                        assert!(bootstrap.contains(language.text("Phase", "階段")), "{bootstrap}");
                    }
                }
            }
        }

        std::fs::remove_dir_all(workspace).unwrap();
    }

    #[test]
    fn parses_terminal_profile_choice() {
        assert_eq!(parse_terminal_profile_choice(""), Some(true));
        assert_eq!(parse_terminal_profile_choice(" y "), Some(true));
        assert_eq!(parse_terminal_profile_choice("YES"), Some(true));
        assert_eq!(parse_terminal_profile_choice("n"), Some(false));
        assert_eq!(parse_terminal_profile_choice(" No "), Some(false));
        assert_eq!(parse_terminal_profile_choice("maybe"), None);
    }

    #[test]
    fn normalizes_plain_ngrok_token() {
        assert_eq!(
            normalize_ngrok_authtoken_input("  test-token-123  "),
            "test-token-123"
        );
    }

    #[test]
    fn extracts_token_from_ngrok_command() {
        assert_eq!(
            normalize_ngrok_authtoken_input("ngrok config add-authtoken test-token-123"),
            "test-token-123"
        );
    }

    #[test]
    fn detects_ctrl_v_as_clipboard_paste() {
        assert!(key_is_clipboard_paste(&KeyEvent::new(
            KeyCode::Char('v'),
            KeyModifiers::CONTROL
        )));
    }

    #[test]
    fn detects_shift_insert_as_clipboard_paste() {
        assert!(key_is_clipboard_paste(&KeyEvent::new(
            KeyCode::Insert,
            KeyModifiers::SHIFT
        )));
    }

    #[test]
    fn q_does_not_cancel_text_input() {
        assert!(!text_input_key_is_cancel(KeyCode::Char('q')));
        assert!(!text_input_key_is_cancel(KeyCode::Char('Q')));
        assert!(text_input_key_is_cancel(KeyCode::Esc));
    }

    #[test]
    fn masks_slug_in_post_mcp_logs_until_revealed() {
        let message = "POST /secret-slug/mcp flow=stateless [tools/list(id=1)]";
        assert_eq!(
            mask_mcp_path_in_log(message, false),
            "POST /▓▓▓▓▓▓▓▓/mcp flow=stateless [tools/list(id=1)]"
        );
        assert_eq!(mask_mcp_path_in_log(message, true), message);

        let directional = "→ POST /secret-slug/mcp tools/list id=1";
        assert_eq!(
            mask_mcp_path_in_log(directional, false),
            "→ POST /▓▓▓▓▓▓▓▓/mcp tools/list id=1"
        );
    }

    #[test]
    fn leaves_non_mcp_post_logs_unchanged() {
        let message = "POST /layout/show-detail ok";
        assert_eq!(mask_mcp_path_in_log(message, false), message);
    }

    #[test]
    fn log_view_maps_wrapped_rows_back_to_the_same_log_id() {
        let view = LogView {
            max_scroll: 5,
            effective_scroll: 2,
            area: Rect::new(10, 20, 80, 5),
            visible_log_ids: vec![41, 41, 42],
        };

        assert_eq!(view.log_id_at(11, 21), Some(41));
        assert_eq!(view.log_id_at(11, 22), Some(41));
        assert_eq!(view.log_id_at(11, 23), Some(42));
        assert_eq!(view.log_id_at(11, 20), None);
        assert_eq!(view.log_id_at(10, 21), None);
    }

    #[test]
    fn long_log_messages_wrap_without_losing_text() {
        let lines = wrap_log_message("alpha beta gamma delta", 10);
        assert_eq!(lines, vec!["alpha beta", "gamma", "delta"]);
        assert_eq!(lines.join(" "), "alpha beta gamma delta");

        let hard_wrapped = wrap_log_message("abcdefghijkl", 5);
        assert_eq!(hard_wrapped, vec!["abcde", "fghij", "kl"]);

        let cjk_wrapped = wrap_log_message("中文測試", 6);
        assert_eq!(cjk_wrapped, vec!["中文測", "試"]);
        assert!(
            cjk_wrapped
                .iter()
                .all(|line| terminal_cell_width(line) <= 6)
        );
    }

    #[test]
    fn display_width_helpers_use_terminal_cells_for_cjk_text() {
        assert_eq!(terminal_cell_width("abc"), 3);
        assert_eq!(terminal_cell_width("繁中"), 4);
        assert_eq!(terminal_cell_width(" 已複製！ "), 10);

        let padded = pad_right_to_cell_width("繁中", 6);
        assert_eq!(terminal_cell_width(&padded), 6);
        assert_eq!(padded, "繁中  ");

        let trimmed = trim_line("繁體中文測試", 7);
        assert_eq!(trimmed, "繁體...");
        assert_eq!(terminal_cell_width(&trimmed), 7);
    }

    #[test]
    fn traditional_chinese_runtime_logs_translate_operator_facing_messages() {
        let zh = UiLanguage::TraditionalChinese;
        for (english, expected) in [
            ("Mode: Both", "模式：兩者"),
            ("Tool mode: Read-only", "工具模式：唯讀"),
            ("Widget detail mode: Expanded", "Widget 詳細模式：展開"),
            (
                "Set CatDesk as co-author: enabled",
                "將 CatDesk 設為共同作者：已啟用",
            ),
            (
                "Saved ngrok domain to /tmp/config.toml",
                "已儲存 ngrok 網域至 /tmp/config.toml",
            ),
            ("Local browsers: Google Chrome", "本機瀏覽器：Google Chrome"),
            (
                "Using browser: Google Chrome (/Applications/Google Chrome.app) -> launch new browser instance",
                "使用瀏覽器：Google Chrome (/Applications/Google Chrome.app) -> 啟動新的瀏覽器執行個體",
            ),
            (
                "Failed to launch Google Chrome with remote debugging: denied",
                "無法以遠端除錯模式啟動 Google Chrome：denied",
            ),
            ("ngrok tunnel exited", "ngrok 隧道已結束"),
            (
                "← JSON-RPC parse error bytes=12 message=bad",
                "← JSON-RPC 解析錯誤 bytes=12 message=bad",
            ),
        ] {
            assert_eq!(localize_log_message(english, zh), expected, "{english}");
        }

        assert_eq!(
            localize_log_message("Mode: Both", UiLanguage::English),
            "Mode: Both"
        );
    }

    #[test]
    fn dashboard_shows_ngrok_startup_status() {
        let workspace = std::env::temp_dir().join(format!("catdesk-ngrok-status-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&workspace).unwrap();
        let mut app = AppState::new_for_test(
            3201, workspace.to_string_lossy().into_owned(), workspace.join("config.toml"),
        ).unwrap();
        app.is_returning_user = true;
        app.workspace_worker = true;
        app.server_running = true;
        app.ui_language = UiLanguage::English;
        let mut terminal = Terminal::new(TestBackend::new(160, 42)).unwrap();
        for (status, label) in [
            (TunnelStatus::Starting, "Connecting to ngrok"),
            (TunnelStatus::Retrying, "Retrying ngrok"),
            (TunnelStatus::Stopped, "ngrok stopped"),
        ] {
            app.tunnel_status = Some(status);
            terminal.draw(|frame| {
                draw_ui(
                    frame, &app, 0, true, &mut None, None, None, false, &HashMap::new(),
                    &mut UsageAnimationState::default(), None,
                );
            }).unwrap();
            let screen = terminal_buffer_text(&terminal);
            assert!(screen.contains(label), "{screen}");
        }
        std::fs::remove_dir_all(workspace).unwrap();
    }

    #[test]
    fn dashboard_log_rows_follow_their_session_colors() {
        use super::{ServerUiEvent, workspace_router};

        let workspace = std::env::temp_dir().join(format!("catdesk-log-colors-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&workspace).unwrap();
        let mut app = AppState::new_for_test(
            3201, workspace.to_string_lossy().into_owned(), workspace.join("config.toml"),
        ).unwrap();
        app.is_returning_user = true;
        app.workspace_worker = true;
        app.ui_language = UiLanguage::English;
        let first = workspace_router::dashboard_session_key("log-session-a");
        let second = workspace_router::dashboard_session_key("log-session-b");
        for (session, level, message) in [
            (first, "INFO", "first session log ".repeat(10)),
            (second, "ERROR", "second session log".to_owned()),
        ] {
            app.apply_server_ui_event(ServerUiEvent::Log {
                level,
                message,
                dashboard_session: Some(session),
            });
        }
        app.log("WARN", "system log".to_owned());

        let mut terminal = Terminal::new(TestBackend::new(120, 42)).unwrap();
        let mut log_view = None;
        terminal.draw(|frame| {
            draw_ui(
                frame, &app, 0, true, &mut log_view, None, None, false, &HashMap::new(),
                &mut UsageAnimationState::default(), None,
            );
        }).unwrap();
        let log_view = log_view.unwrap();
        let buffer = terminal.backend().buffer();
        for (index, session) in [first, second].into_iter().enumerate() {
            let id = app.logs[index].id;
            let color = super::dashboard_session_color(session);
            let mut rows = 0;
            for (row, _) in log_view.visible_log_ids.iter().enumerate().filter(|(_, log_id)| **log_id == id) {
                rows += 1;
                let y = log_view.area.y + 1 + row as u16;
                for x in log_view.area.x + 1..log_view.area.right() - 1 {
                    let cell = &buffer[(x, y)];
                    if cell.symbol() != " " {
                        assert_eq!(cell.fg, color, "session {index} log row {row}");
                    }
                }
            }
            assert!(rows >= if index == 0 { 2 } else { 1 });
        }
        let row = log_view.visible_log_ids.iter().position(|id| *id == app.logs[2].id).unwrap();
        let x = log_view.area.x + 1;
        let y = log_view.area.y + 1 + row as u16;
        assert_eq!(buffer[(x + 1, y)].fg, TUI_PALETTE.muted_fg);
        assert_eq!(buffer[(x + 10, y)].fg, TUI_PALETTE.warning_fg);
        assert_eq!(buffer[(x + 16, y)].fg, TUI_PALETTE.primary_fg);
        std::fs::remove_dir_all(workspace).unwrap();
    }

    #[test]
    fn router_log_error_redaction_preserves_nonsecret_diagnostics() {
        let detail = "Connection refused for /secret-slug/mcp; token=long-secret-token";
        let masked =
            super::redact_router_credentials(detail, &["secret", "secret-slug", "long-secret-token"]);
        assert_eq!(
            masked,
            "Connection refused for /[redacted]/mcp; token=[redacted]"
        );
    }

    #[test]
    fn exported_log_filename_includes_utc_offset() {
        let utc = time::OffsetDateTime::from_unix_timestamp(0).expect("unix epoch");
        assert_eq!(
            super::format_log_export_filename(utc).expect("format UTC filename"),
            "catdesk-19700101-000000-000Z.log"
        );

        let seoul = utc.to_offset(time::UtcOffset::from_hms(9, 0, 0).expect("UTC+09"));
        assert_eq!(
            super::format_log_export_filename(seoul).expect("format local filename"),
            "catdesk-19700101-090000-000+0900.log"
        );
    }

    #[test]
    fn exported_logs_are_plain_text_and_mask_secrets() {
        let root = std::env::temp_dir().join(format!(
            "catdesk-log-export-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let logs = vec![super::state::LogEntry {
            id: 1,
            time: "12:34:56".into(),
            level: "INFO",
            message: "MCP Server URL: https://example.ngrok.app/secret/mcp".into(),
            dashboard_session: None,
        }];

        let path = export_logs_to_dir(&logs, &root).expect("export logs");
        let text = std::fs::read_to_string(&path).expect("read exported logs");
        assert!(text.contains("12:34:56 INFO"));
        assert!(text.contains(super::MCP_URL_MASK));
        assert!(!text.contains("https://example.ngrok.app/secret/mcp"));

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn connector_refresh_notice_explains_remove_and_readd_flow() {
        let backend = TestBackend::new(100, 24);
        let mut terminal = Terminal::new(backend).expect("create test terminal");

        terminal
            .draw(|frame| {
                draw_chatgpt_connector_refresh_notice(
                    frame,
                    UiLanguage::English,
                    Some("https://example.ngrok.app/secret/mcp"),
                    None,
                )
            })
            .expect("draw connector refresh notice");

        let buffer = terminal.backend().buffer();
        let text = (0..24)
            .map(|row| {
                (0..100)
                    .map(|column| buffer[(column, row)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");

        assert!(text.contains("CatDesk Connector Refresh Required"));
        assert!(text.contains("The connector changed in this update. Please folow below step:"));
        assert!(text.contains("https://chatgpt.com/#settings/Plugins"));
        assert!(text.contains("2. Find CatDesk and click it"));
        assert!(text.contains("3. Click the ... button on upper right corner"));
        assert!(text.contains("4. Click delete"));
        assert!(text.contains("5. Open connector settings:"));
        assert!(text.contains("6. Click Create app"));
        assert!(text.contains("7. Fill in the form:"));
        assert!(text.contains("8. Click I understand and want to continue"));
        assert!(text.contains("9. Click Create"));
        assert!(text.contains(super::MCP_URL_MASK));
        assert!(text.contains("Click to reveal"));
        assert!(!text.contains("https://example.ngrok.app/secret/mcp"));
        assert!(!text.contains("[c]"));
        assert!(text.contains("I've re-added CatDesk"));
        assert!(text.contains("Remind me next launch"));
    }

    #[test]
    fn connector_refresh_notice_renders_traditional_chinese() {
        let mut terminal = Terminal::new(TestBackend::new(120, 28)).expect("create terminal");

        terminal
            .draw(|frame| {
                draw_chatgpt_connector_refresh_notice(
                    frame,
                    UiLanguage::TraditionalChinese,
                    Some("https://example.ngrok.app/secret/mcp"),
                    None,
                )
            })
            .expect("draw chinese connector refresh notice");

        let text = terminal_buffer_text(&terminal).replace(' ', "");
        for expected in [
            "需要重新整理CatDeskConnector",
            "此更新變更了Connector",
            "移除CatDesk",
            "找到CatDesk並點擊它",
            "重新加入CatDesk",
            "開啟Connector設定",
            "填寫表單",
            "名稱│CatDesk",
            "MCP伺服器URL",
            "點擊顯示",
            "複製設定連結",
            "我已重新加入CatDesk",
            "下次啟動再提醒我",
        ] {
            assert!(
                text.contains(expected),
                "missing translated text: {expected}"
            );
        }
    }

    #[test]
    fn connector_refresh_notice_reveals_mcp_url_with_same_security_ui() {
        let backend = TestBackend::new(100, 24);
        let mut terminal = Terminal::new(backend).expect("create test terminal");
        let url = "https://example.ngrok.app/secret/mcp";

        terminal
            .draw(|frame| {
                draw_chatgpt_connector_refresh_notice(
                    frame,
                    UiLanguage::English,
                    Some(url),
                    Some(std::time::Duration::from_secs(10)),
                )
            })
            .expect("draw revealed connector refresh notice");

        let buffer = terminal.backend().buffer();
        let text = (0..24)
            .map(|row| {
                (0..100)
                    .map(|column| buffer[(column, row)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");

        assert!(text.contains(url));
        assert!(text.contains("[ EXPOSED 10s ]"));
        assert!(!text.contains("Click to reveal"));
    }

    #[test]
    fn bootstrap_phase_lines_follow_widget_detail_mode() {
        let palette = TUI_PALETTE;
        let status_style = ratatui::style::Style::default();

        let disabled = super::flow_phase_lines(
            None,
            super::ShowDetailMode::Disable,
            &palette,
            status_style,
            UiLanguage::English,
            0,
        );
        let expanded = super::flow_phase_lines(
            None,
            super::ShowDetailMode::Expanded,
            &palette,
            status_style,
            UiLanguage::English,
            0,
        );
        let collapsed = super::flow_phase_lines(
            None,
            super::ShowDetailMode::Collapsed,
            &palette,
            status_style,
            UiLanguage::English,
            0,
        );

        assert_eq!(disabled.len(), 1);
        assert_eq!(expanded.len(), 2);
        assert_eq!(collapsed.len(), 2);
    }

    #[test]
    fn bootstrap_phase_lines_render_traditional_chinese() {
        let palette = TUI_PALETTE;
        let lines = super::flow_phase_lines(
            None,
            super::ShowDetailMode::Expanded,
            &palette,
            ratatui::style::Style::default(),
            UiLanguage::TraditionalChinese,
            0,
        );
        let text = lines
            .iter()
            .flat_map(|line| line.spans.iter())
            .map(|span| span.content.as_ref())
            .collect::<String>()
            .replace(' ', "");
        assert!(text.contains("階段1連線中"));
        assert!(text.contains("階段2載入Widget"));
    }

    #[test]
    fn tui_header_places_package_version_at_top_right() {
        let backend = TestBackend::new(60, 3);
        let mut terminal = Terminal::new(backend).expect("create test terminal");
        let palette = TUI_PALETTE;

        terminal
            .draw(|frame| draw_tui_header(frame, frame.area(), &palette, "CatDesk"))
            .expect("draw header");

        let buffer = terminal.backend().buffer();
        let row = (0..60)
            .map(|column| buffer[(column, 1)].symbol())
            .collect::<String>();
        let version = format!("v{}", env!("CARGO_PKG_VERSION"));

        assert!(row.contains("CatDesk"));
        assert!(row.ends_with(&format!("{version} │")));
    }
}

fn centered_rect(percent_x: u16, height: u16, area: Rect) -> Rect {
    let width = area
        .width
        .saturating_mul(percent_x)
        .saturating_div(100)
        .max(44);
    let width = width.min(area.width.saturating_sub(2).max(1));
    let popup_height = height.min(area.height.saturating_sub(2).max(1));
    let x = area.x + area.width.saturating_sub(width) / 2;
    let y = area.y + area.height.saturating_sub(popup_height) / 2;
    Rect::new(x, y, width, popup_height)
}

fn draw_workspace_selection_modal(
    f: &mut Frame,
    app: &AppState,
    pending: &workspace_router::PendingSessionSelection,
    selected: usize,
) {
    let palette = TUI_PALETTE;
    let modal_bg = Color::Rgb(34, 38, 47);
    let modal_fg = Color::Rgb(232, 236, 242);
    let height = (pending.workspaces.len() as u16 + 7).clamp(9, 22);
    let area = centered_rect(88, height, f.area());
    f.render_widget(Clear, area);
    f.render_widget(
        Block::default()
            .title(
                app.ui_language
                    .text(" Choose workspace for ChatGPT ", " 選擇 ChatGPT Workspace "),
            )
            .borders(Borders::ALL)
            .border_type(palette.border_type)
            .border_style(Style::default().fg(palette.border_fg))
            .style(Style::default().bg(modal_bg)),
        area,
    );

    let inner = area.inner(Margin {
        horizontal: 2,
        vertical: 1,
    });
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(2),
            Constraint::Min(1),
            Constraint::Length(1),
        ])
        .split(inner);

    let message = Paragraph::new(app.ui_language.text(
        "Multiple CatDesk workspaces are running. Choose where this new ChatGPT session should run.",
        "目前有多個 CatDesk Workspace。請選擇這個新 ChatGPT Session 要使用哪一個。",
    ))
    .style(Style::default().fg(modal_fg).bg(modal_bg))
    .wrap(Wrap { trim: true });
    f.render_widget(message, chunks[0]);

    let items = pending
        .workspaces
        .iter()
        .map(|workspace| ListItem::new(workspace.clone()))
        .collect::<Vec<_>>();
    let list = List::new(items)
        .style(Style::default().fg(modal_fg).bg(modal_bg))
        .highlight_symbol("› ")
        .highlight_style(
            Style::default()
                .fg(palette.selection_fg)
                .bg(palette.selection_bg)
                .add_modifier(Modifier::BOLD),
        );
    let mut list_state = ratatui::widgets::ListState::default();
    if !pending.workspaces.is_empty() {
        list_state.select(Some(selected.min(pending.workspaces.len() - 1)));
    }
    f.render_stateful_widget(list, chunks[1], &mut list_state);

    let footer = Paragraph::new(app.ui_language.text(
        "[↑/↓] Select  [Enter] Bind  [q] Quit CatDesk",
        "[↑/↓] 選擇  [Enter] 綁定  [q] 離開 CatDesk",
    ))
    .style(Style::default().fg(palette.muted_fg).bg(modal_bg));
    f.render_widget(footer, chunks[2]);
}

#[derive(Clone, Copy)]
enum CloudflareSetupPage {
    Token,
    Hostname { connecting: bool },
}

struct CloudflareGuide<'a> {
    language: UiLanguage,
    page: CloudflareSetupPage,
    keep_saved_token: bool,
    copy_feedback: &'a mut Option<&'static str>,
    inactive_value: &'a str,
    connection: Option<&'a mut cloudflare::SetupConnection>,
}

fn wrapped_prompt_rows(paragraph: &Paragraph<'_>, max_area: Rect) -> u16 {
    // Measure with the same renderer used on screen, including wide characters
    // and word wraps, without changing the visible buffer.
    let area = Rect::new(0, 0, max_area.width.max(1), max_area.height);
    let mut buffer = ratatui::buffer::Buffer::empty(area);
    ratatui::widgets::Widget::render(paragraph.clone(), area, &mut buffer);
    buffer
        .content()
        .chunks_exact(usize::from(area.width))
        .rposition(|row| row.iter().any(|cell| !cell.symbol().trim().is_empty()))
        .map_or(0, |last| (last + 1) as u16)
}

fn draw_cloudflare_setup_prompt(
    f: &mut Frame,
    language: UiLanguage,
    token_preview: &str,
    hostname: &str,
    page: CloudflareSetupPage,
    keep_saved_token: bool,
    copy_feedback: Option<&str>,
    input_error: Option<&str>,
    route_scroll: u16,
) -> (Rect, u16) {
    let palette = TUI_PALETTE;
    let entering_token = matches!(page, CloudflareSetupPage::Token);
    let adding_route = matches!(page, CloudflareSetupPage::Hostname { connecting: true });
    let terminal = f.area();
    // Reserve the same top anchor in both stages. The border grows only
    // when the additional steps appear, not before.
    let max_height = terminal.height.min(30);
    let max_area = Rect {
        y: terminal.y + (terminal.height - max_height) / 2,
        height: max_height,
        ..centered_rect(94, max_height, terminal)
    };
    let block = Block::bordered()
        .title(language.text(" Cloudflare Tunnel setup ", " Cloudflare Tunnel 設定 "))
        .border_type(palette.border_type)
        .border_style(Style::default().fg(palette.border_fg));
    let margin = Margin { horizontal: 1, vertical: 0 };
    let step_body = |area: Rect| {
        let indent = 3.min(area.width.saturating_sub(1));
        Rect::new(area.x + indent, area.y, area.width - indent, area.height)
    };
    let max_body = step_body(block.inner(max_area).inner(margin));

    let link = Paragraph::new(vec![
        Line::from(vec![
            Span::styled(
                language.text(
                    "Open Tunnels in the Cloudflare dashboard",
                    "開啟 Cloudflare 後台的 Tunnels 頁面",
                ),
                Style::default().fg(palette.title_fg),
            ),
            Span::styled(
                copy_feedback.unwrap_or(language.text(" (click to copy)", "（點擊複製）")),
                Style::default().fg(palette.secondary_fg),
            ),
        ]),
        Line::styled(
            CLOUDFLARE_SETUP_URL,
            Style::default()
                .fg(palette.primary_fg)
                .add_modifier(Modifier::UNDERLINED),
        ),
    ])
    .wrap(Wrap { trim: false });

    let mut token_steps = vec![
        Line::from("Create Tunnel → Install and Run"),
        Line::from(language.text(
            "Copy the command with the token.",
            "複製含有 token 的指令。",
        )),
        Line::from(language.text(
            "Paste into Tunnel token. Do not run it.",
            "貼進 Tunnel token 欄位，不用執行。",
        )),
    ];
    if keep_saved_token {
        token_steps.push(Line::from(language.text(
            "Leave blank to keep your token.",
            "留空就保留原本的 token。",
        )));
    }
    let token_color = if entering_token { palette.primary_fg } else { palette.muted_fg };
    let token_guide = Paragraph::new(token_steps)
        .style(Style::default().fg(token_color))
        .wrap(Wrap { trim: false });
    let token_submit = Paragraph::new(language.text("Press Enter to continue.", "按 Enter 繼續。"))
        .style(Style::default().fg(token_color))
        .wrap(Wrap { trim: false });

    let route_start = Paragraph::new(if adding_route {
        language.text(
            "Once connected, click Continue.",
            "等後台顯示已連線，再按 Continue。",
        )
    } else {
        ""
    })
    .style(Style::default().fg(palette.primary_fg))
    .wrap(Wrap { trim: false });
    let route_guide = Paragraph::new(if adding_route {
        vec![
            Line::from(language.text(
                "Click the name of the tunnel you just created → select the Routes tab.",
                "點剛建立的 Tunnel 名稱，再選 Routes 頁籤。",
            )),
            Line::from("Add route → Published application"),
            Line::from(language.text(
                "Subdomain: e.g. catdesk",
                "Subdomain 建議填 catdesk。",
            )),
            Line::from(language.text(
                "Domain: yours. Path: blank.",
                "Domain 選你的網域，Path 留空。",
            )),
            Line::styled(
                "Service URL: http://127.0.0.1:3200",
                Style::default().fg(palette.secondary_fg),
            ),
            Line::from(language.text(
                "No trailing /. Click Add route.",
                "網址末尾不加 /，再按 Add route。",
            )),
        ]
    } else {
        Vec::new()
    })
    .style(Style::default().fg(palette.primary_fg))
    .wrap(Wrap { trim: false });
    let host_guide = Paragraph::new(match page {
        CloudflareSetupPage::Token => "",
        CloudflareSetupPage::Hostname { connecting: true } => language.text(
            "Paste the Full hostname below.",
            "把 Full hostname 填進公開網域。",
        ),
        CloudflareSetupPage::Hostname { connecting: false } => language.text(
            "Confirm or edit the saved hostname.",
            "確認或修改原本的公開網域。",
        ),
    })
    .style(Style::default().fg(palette.primary_fg))
    .wrap(Wrap { trim: false });
    let host_submit = Paragraph::new(if entering_token {
        ""
    } else {
        language.text(
            "Enter to save, then Esc to the launcher.",
            "按 Enter 儲存，再按 Esc 回啟動畫面。",
        )
    })
    .style(Style::default().fg(palette.primary_fg))
    .wrap(Wrap { trim: false });

    let link_rows = wrapped_prompt_rows(&link, max_body);
    let token_rows = wrapped_prompt_rows(&token_guide, max_body);
    let token_submit_rows = wrapped_prompt_rows(&token_submit, max_body);
    let route_start_rows = wrapped_prompt_rows(&route_start, max_body);
    let route_rows = wrapped_prompt_rows(&route_guide, max_body);
    let host_rows = wrapped_prompt_rows(&host_guide, max_body);
    let host_submit_rows = wrapped_prompt_rows(&host_submit, max_body);
    let area = Rect {
        // Border, two three-row inputs, and the footer take nine rows.
        height: (link_rows + token_rows + token_submit_rows + route_start_rows + route_rows
            + host_rows + host_submit_rows + 9)
            .min(max_area.height),
        ..max_area
    };
    let inner = block.inner(area).inner(margin);
    f.render_widget(Clear, area);
    f.render_widget(block, area);
    let parts = Layout::vertical([
        Constraint::Length(link_rows),
        Constraint::Length(token_rows),
        Constraint::Length(3),
        Constraint::Length(token_submit_rows),
        Constraint::Length(route_start_rows),
        Constraint::Min(0),
        Constraint::Length(host_rows),
        Constraint::Length(3),
        Constraint::Length(host_submit_rows),
        Constraint::Length(1),
    ])
    .split(inner);

    let step_number = |f: &mut Frame<'_>, number: &'static str, color: Color, area: Rect| {
        f.render_widget(
            Paragraph::new(number).style(Style::default().fg(color)),
            Rect { width: area.width.min(2), height: area.height.min(1), ..area },
        );
    };
    let input = |title: &str, value: &str, active| {
        let (marker, caret, border) = if active {
            (">", "_", palette.key_fg)
        } else {
            (" ", "", palette.border_fg)
        };
        Paragraph::new(format!(" {marker} {value}{caret}"))
            .style(Style::default().fg(palette.title_fg))
            .block(
                Block::bordered()
                    .title(title.to_string())
                    .border_type(palette.border_type)
                    .border_style(Style::default().fg(border)),
            )
    };
    let token_label = if keep_saved_token {
        language.text(" Tunnel token (blank to keep) ", " Tunnel token（留空就保留） ")
    } else {
        " Tunnel token "
    };
    let route_scroll_limit = route_rows.saturating_sub(parts[5].height);
    step_number(f, "1.", palette.title_fg, parts[0]);
    f.render_widget(link, step_body(parts[0]));
    step_number(f, "2.", token_color, parts[1]);
    f.render_widget(token_guide, step_body(parts[1]));
    f.render_widget(
        input(token_label, token_preview, entering_token),
        step_body(parts[2]),
    );
    f.render_widget(token_submit, step_body(parts[3]));
    if adding_route {
        step_number(f, "3.", palette.primary_fg, parts[4]);
        f.render_widget(route_start, step_body(parts[4]));
        f.render_widget(
            route_guide.scroll((route_scroll.min(route_scroll_limit), 0)),
            step_body(parts[5]),
        );
    }
    if !entering_token {
        let number = if adding_route { "4." } else { "3." };
        step_number(f, number, palette.primary_fg, parts[6]);
        f.render_widget(host_guide, step_body(parts[6]));
    }
    f.render_widget(
        input(
            language.text(" Public hostname ", " 公開網域 "),
            hostname,
            !entering_token,
        ),
        step_body(parts[7]),
    );
    f.render_widget(host_submit, step_body(parts[8]));
    let next = if entering_token && keep_saved_token {
        language.text("[Enter] Next  [Esc] Cancel", "[Enter] 下一步  [Esc] 取消")
    } else if entering_token {
        language.text("[Enter] Connect  [Esc] Cancel", "[Enter] 連線  [Esc] 取消")
    } else if route_scroll_limit > 0 {
        language.text("[Enter] Save  [Esc] Cancel  ↑/↓ Steps", "[Enter] 儲存  [Esc] 取消  ↑/↓ 步驟")
    } else {
        language.text("[Enter] Save  [Esc] Cancel", "[Enter] 儲存  [Esc] 取消")
    };
    let (footer, color) = input_error
        .map(|error| (error, palette.danger_fg))
        .unwrap_or((next, palette.muted_fg));
    f.render_widget(Paragraph::new(footer).style(Style::default().fg(color)), parts[9]);
    (parts[0], route_scroll_limit)
}

async fn run_prompt(
    terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>,
    prompt_title: &str,
    initial_value: &str,
    mut cloudflare_guide: Option<CloudflareGuide<'_>>,
) -> Result<Option<String>, Box<dyn std::error::Error>> {
    let mut input = initial_value.to_string();
    let mut input_error = None;
    let mut route_scroll = 0u16;
    let secret = cloudflare_guide
        .as_ref()
        .is_some_and(|guide| matches!(guide.page, CloudflareSetupPage::Token));
    loop {
        if let Some(connection) = cloudflare_guide
            .as_mut()
            .and_then(|guide| guide.connection.as_deref_mut())
        {
            connection.check_running().await.map_err(std::io::Error::other)?;
        }
        let mut copy_area = Rect::default();
        let mut route_scroll_limit = 0;
        terminal.draw(|f| {
            if let Some(guide) = &cloudflare_guide {
                let preview = prompt_value(&input, secret);
                let (token_preview, hostname) = if secret {
                    (preview.as_ref(), guide.inactive_value)
                } else {
                    (guide.inactive_value, preview.as_ref())
                };
                (copy_area, route_scroll_limit) = draw_cloudflare_setup_prompt(
                    f,
                    guide.language,
                    token_preview,
                    hostname,
                    guide.page,
                    guide.keep_saved_token,
                    *guide.copy_feedback,
                    input_error,
                    route_scroll,
                );
                return;
            }
            let area = centered_rect(60, 20, f.area());
            let block = Block::default()
                .title(prompt_title)
                .borders(Borders::ALL)
                .border_type(ratatui::widgets::BorderType::Rounded)
                .style(Style::default().fg(Color::Yellow));
            let text = Paragraph::new(format!("> {input}_"))
                .block(block)
                .wrap(Wrap { trim: true });
            f.render_widget(Clear, area);
            f.render_widget(text, area);
        })?;
        route_scroll = route_scroll.min(route_scroll_limit);

        if !event::poll(Duration::from_millis(100))? {
            continue;
        }
        match event::read()? {
            Event::Paste(text) => {
                input.push_str(&text);
                input_error = None;
            }
            Event::Key(key) if key.kind == KeyEventKind::Press => match key.code {
                KeyCode::Enter => {
                    let Some(guide) = &cloudflare_guide else {
                        return Ok(Some(input));
                    };
                    let value = match guide.page {
                        CloudflareSetupPage::Token => {
                            if guide.keep_saved_token && input.trim().is_empty() {
                                return Ok(Some(String::new()));
                            }
                            cloudflare::token_from_paste(&input).map(str::to_owned).map_err(|_| {
                                guide.language.text("Paste a valid Tunnel token.", "請貼上有效的 Tunnel token。")
                            })
                        }
                        CloudflareSetupPage::Hostname { .. } => {
                            cloudflare::normalize_hostname(&input).map_err(|_| {
                                guide.language.text("Enter a valid Full hostname.", "請填寫完整的公開網域。")
                            })
                        }
                    };
                    match value {
                        Ok(value) => return Ok(Some(value)),
                        Err(error) => input_error = Some(error),
                    }
                }
                KeyCode::Esc => return Ok(None),
                KeyCode::Up if route_scroll_limit > 0 => {
                    route_scroll = route_scroll.saturating_sub(1);
                }
                KeyCode::Down if route_scroll_limit > 0 => {
                    route_scroll = route_scroll.saturating_add(1).min(route_scroll_limit);
                }
                KeyCode::Backspace => {
                    input.pop();
                    input_error = None;
                }
                _ if key_is_clipboard_paste(&key) => {
                    if let Some(text) = clipboard_paste() {
                        input.push_str(&text);
                        input_error = None;
                    }
                }
                KeyCode::Char(c) => {
                    input.push(c);
                    input_error = None;
                }
                _ => {}
            },
            Event::Mouse(mouse)
                if matches!(mouse.kind, MouseEventKind::Up(MouseButton::Left))
                    && rect_contains(copy_area, mouse.column, mouse.row) =>
            {
                if let Some(guide) = &mut cloudflare_guide {
                    *guide.copy_feedback = Some(if clipboard_copy(CLOUDFLARE_SETUP_URL) {
                        guide.language.text(" (copied)", "（已複製）")
                    } else {
                        guide.language.text(" (copy failed)", "（複製失敗）")
                    });
                }
            }
            _ => {}
        }
    }
}

fn prompt_value(input: &str, secret: bool) -> std::borrow::Cow<'_, str> {
    if secret {
        "*".repeat(input.chars().count().min(24)).into()
    } else {
        input.into()
    }
}

fn pick_tunnel_provider(
    terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>,
    current: TunnelProvider,
    language: UiLanguage,
) -> std::io::Result<Option<TunnelProvider>> {
    let providers = [TunnelProvider::Ngrok, TunnelProvider::Cloudflare];
    let mut selected = usize::from(current == TunnelProvider::Cloudflare);
    loop {
        terminal.draw(|f| {
            let area = centered_rect(86, 52, f.area());
            f.render_widget(Clear, area);
            let lines = providers.iter().enumerate().map(|(index, provider)| {
                Line::styled(
                    format!(" {} [{}] {}", if index == selected { ">" } else { " " }, index + 1, provider.label()),
                    Style::default().fg(if index == selected { TUI_PALETTE.key_fg } else { TUI_PALETTE.primary_fg }),
                )
            }).chain([
                Line::styled(
                    language.text(
                        "   Requires a domain on Cloudflare.",
                        "   須先把自己的網域加到 Cloudflare。",
                    ),
                    Style::default().fg(TUI_PALETTE.warning_fg),
                ),
                Line::from(""),
                Line::from(language.text(" [Enter] Select  [Esc] Back", " [Enter] 選擇  [Esc] 返回")),
            ]).collect::<Vec<_>>();
            f.render_widget(
                Paragraph::new(lines)
                    .wrap(Wrap { trim: false })
                    .block(Block::bordered().title(language.text(" Tunnel provider ", " 隧道服務 "))),
                area,
            );
        })?;

        if !event::poll(UI_POLL_INTERVAL)? {
            continue;
        }
        let Event::Key(key) = event::read()? else {
            continue;
        };
        if key.kind != KeyEventKind::Press {
            continue;
        }
        match key.code {
            KeyCode::Up => selected = 0,
            KeyCode::Down => selected = 1,
            KeyCode::Char('1') => return Ok(Some(TunnelProvider::Ngrok)),
            KeyCode::Char('2') => return Ok(Some(TunnelProvider::Cloudflare)),
            KeyCode::Enter => return Ok(Some(providers[selected])),
            KeyCode::Esc => return Ok(None),
            _ => {}
        }
    }
}

async fn run_tunnel_settings(
    terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>,
    state: SharedState,
    language: UiLanguage,
) -> Result<(), Box<dyn std::error::Error>> {
    let busy = language.text(
        "Quit all other CatDesk workspaces before changing the tunnel.",
        "請先關閉其他 CatDesk 工作區，再變更隧道設定。",
    );
    if tokio::task::spawn_blocking(workspace_router::has_live_router_clients).await?? {
        return Err(std::io::Error::other(busy).into());
    }
    let config = load_app_config()
        .map_err(|_| std::io::Error::other("Could not read CatDesk tunnel settings"))?;
    let Some(provider) = pick_tunnel_provider(terminal, config.tunnel_provider, language)? else {
        return Ok(());
    };

    let keep_saved_token = config.cloudflare_tunnel_token.is_some();
    let mut copy_feedback = None;
    let token = if provider == TunnelProvider::Cloudflare {
        let Some(entered) = run_prompt(
            terminal,
            " Tunnel token ",
            "",
            Some(CloudflareGuide {
                language,
                page: CloudflareSetupPage::Token,
                keep_saved_token,
                copy_feedback: &mut copy_feedback,
                inactive_value: config.cloudflare_hostname.as_deref().unwrap_or_default(),
                connection: None,
            }),
        )
        .await?
        else {
            return Ok(());
        };
        if entered.is_empty() {
            config.cloudflare_tunnel_token.clone()
        } else {
            Some(entered)
        }
    } else {
        None
    };

    // A Router must not start while the short-lived setup connection owns
    // its origin port. Keep the same lock until the settings are saved.
    let _start_lock = tokio::task::spawn_blocking(workspace_router::acquire_router_start_lock).await??;
    let slug = state.lock().await.mcp_slug.clone();
    if tokio::task::spawn_blocking(workspace_router::has_live_router_clients).await??
        || workspace_router::router_health(&slug).await.is_ok()
    {
        return Err(std::io::Error::other(busy).into());
    }

    let cloudflare_settings = if let Some(token) = token {
        let saved_hostname = config
            .cloudflare_hostname
            .as_deref()
            .filter(|_| config.cloudflare_tunnel_token.as_ref() == Some(&token));
        let mut connection = if saved_hostname.is_none() {
            Some(cloudflare::SetupConnection::start(&token).map_err(std::io::Error::other)?)
        } else {
            None
        };
        let token_preview = prompt_value(&token, true);
        let hostname_result = run_prompt(
            terminal,
            language.text(" Public hostname ", " 公開網域 "),
            saved_hostname.unwrap_or_default(),
            Some(CloudflareGuide {
                language,
                page: CloudflareSetupPage::Hostname { connecting: connection.is_some() },
                keep_saved_token,
                copy_feedback: &mut copy_feedback,
                inactive_value: &token_preview,
                connection: connection.as_mut(),
            }),
        )
        .await;
        if let Some(connection) = connection {
            connection.stop().await.map_err(std::io::Error::other)?;
        }
        let Some(hostname) = hostname_result? else {
            return Ok(());
        };
        Some((hostname, token))
    } else {
        None
    };
    let url_changed = provider != config.tunnel_provider
        || cloudflare_settings.as_ref().is_some_and(|(hostname, _)| {
            config.cloudflare_hostname.as_ref() != Some(hostname)
        });

    tokio::task::spawn_blocking(move || save_tunnel_settings(provider, cloudflare_settings))
        .await?
        .map_err(|_| std::io::Error::other("Could not save CatDesk tunnel settings"))?;
    let mut app = state.lock().await;
    app.tunnel_provider = provider;
    if url_changed {
        app.is_returning_user = false;
    }
    Ok(())
}

async fn run_settings(
    terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>,
    state: SharedState,
) -> Result<(), Box<dyn std::error::Error>> {
    let show_detail_modes = ShowDetailMode::all();
    let widget_corner_styles = WidgetCornerStyle::all();
    let mut current_widget_corner_style = load_app_config()
        .map(|config| config.widget_corner_style)
        .unwrap_or_default();
    let mut confirm_reset_token_billing = false;
    let mut confirm_disable_sandbox = false;
    let mut selected_row = 0;
    let detail_mode_end = show_detail_modes.len();
    let corner_end = detail_mode_end + widget_corner_styles.len();
    let total_rows = corner_end + 7;
    let mut tunnel_settings_error = None;

    loop {
        let (
            current_show_detail_mode,
            current_ui_language,
            usage_totals,
            set_catdesk_as_co_author,
            sandbox_enabled,
            handoff_enabled,
            mcp_slug,
            ngrok_domain,
            tunnel_provider,
        ) = {
            let app = state.lock().await;
            (
                app.show_detail_mode,
                app.ui_language,
                app.all_time_usage_totals(),
                app.set_catdesk_as_co_author,
                app.sandbox_enabled,
                app.handoff_enabled,
                app.mcp_slug.clone(),
                app.ngrok_domain.clone(),
                app.tunnel_provider,
            )
        };
        terminal.draw(|f| {
            draw_settings(
                f,
                current_show_detail_mode,
                current_widget_corner_style,
                current_ui_language,
                set_catdesk_as_co_author,
                sandbox_enabled,
                handoff_enabled,
                &mcp_slug,
                ngrok_domain.as_deref(),
                tunnel_provider,
                tunnel_settings_error.as_deref(),
                &usage_totals,
                selected_row,
                confirm_reset_token_billing,
                confirm_disable_sandbox,
            )
        })?;

        if event::poll(UI_POLL_INTERVAL)? {
            if let Event::Key(key) = event::read()? {
                if key.kind != KeyEventKind::Press {
                    continue;
                }
                match key.code {
                    KeyCode::Char('q') | KeyCode::Esc => return Ok(()),
                    KeyCode::Up => {
                        confirm_reset_token_billing = false;
                        confirm_disable_sandbox = false;
                        selected_row = selected_row.saturating_sub(1);
                    }
                    KeyCode::Down => {
                        confirm_reset_token_billing = false;
                        confirm_disable_sandbox = false;
                        if selected_row + 1 < total_rows {
                            selected_row += 1;
                        }
                    }
                    KeyCode::Enter => {
                        confirm_reset_token_billing = false;
                        // Changing the connector identity while other workers
                        // are live would desynchronize their URLs and the router.
                        let config_identity_row = corner_end + 4;
                        let connector_change_blocked = if selected_row == config_identity_row
                            || selected_row == config_identity_row + 1
                        {
                            let current_workspace = state.lock().await.workspace_root.clone();
                            tokio::task::spawn_blocking(move || {
                                workspace_router::has_other_live_router_clients(&current_workspace)
                            })
                            .await
                            .map_err(std::io::Error::other)??
                        } else {
                            false
                        };
                        let mut app = state.lock().await;
                        if selected_row < detail_mode_end {
                            let picked = show_detail_modes[selected_row];
                            if app.show_detail_mode != picked {
                                app.show_detail_mode = picked;
                                app.log(
                                    "INFO",
                                    format!("Widget detail mode: {}", picked.label()),
                                );
                                app.persist_state_with_log();
                            }
                        } else if selected_row < corner_end {
                            let picked = widget_corner_styles[selected_row - detail_mode_end];
                            if current_widget_corner_style != picked {
                                match save_widget_corner_style(picked) {
                                    Ok(_) => {
                                        current_widget_corner_style = picked;
                                        app.log(
                                            "INFO",
                                            format!(
                                                "Widget corner style: {}",
                                                picked.label_for(current_ui_language)
                                            ),
                                        );
                                    }
                                    Err(error) => {
                                        app.log(
                                            "ERROR",
                                            format!(
                                                "Failed to save widget corner style: {error}"
                                            ),
                                        );
                                    }
                                }
                            }
                        } else if selected_row == corner_end {
                            if app.sandbox_enabled && !confirm_disable_sandbox {
                                confirm_disable_sandbox = true;
                                continue;
                            }
                            app.sandbox_enabled = !app.sandbox_enabled;
                            let enabled = app.sandbox_enabled;
                            app.log(
                                "INFO",
                                format!(
                                    "Command sandbox: {}",
                                    if enabled { "enabled" } else { "disabled" }
                                ),
                            );
                            app.persist_state_with_log();
                            confirm_disable_sandbox = false;
                        } else if selected_row == corner_end + 1 {
                            app.set_catdesk_as_co_author = !app.set_catdesk_as_co_author;
                            let enabled = app.set_catdesk_as_co_author;
                            app.log(
                                "INFO",
                                format!(
                                    "Set CatDesk as co-author: {}",
                                    if enabled { "enabled" } else { "disabled" }
                                ),
                            );
                            app.persist_state_with_log();
                        } else if selected_row == corner_end + 2 {
                            app.handoff_enabled = !app.handoff_enabled;
                            let enabled = app.handoff_enabled;
                            app.log(
                                "INFO",
                                format!(
                                    "Library handoff: {}",
                                    if enabled { "enabled" } else { "disabled" }
                                ),
                            );
                            app.persist_state_with_log();
                        } else if selected_row == corner_end + 3 {
                            // Keep existing slug, do nothing
                        } else if selected_row == corner_end + 4 {
                            if connector_change_blocked {
                                app.log("WARN", "Stop all other CatDesk workspaces before changing the MCP slug or ngrok domain.".into());
                            } else {
                                app.regenerate_mcp_slug();
                                app.log("INFO", "Generated new random MCP slug".into());
                                app.persist_state_with_log();
                            }
                        } else if selected_row == corner_end + 5 {
                            if connector_change_blocked {
                                app.log("WARN", "Stop all other CatDesk workspaces before changing the MCP slug or ngrok domain.".into());
                                continue;
                            }
                            let current_domain =
                                app.ngrok_domain.clone().unwrap_or_default();
                            drop(app);
                            if let Some(new_domain) = run_prompt(
                                terminal,
                                current_ui_language.text(
                                    "Enter ngrok static domain (with/without https://, empty to clear):",
                                    "輸入 ngrok 固定網域（可含或不含 https://，留空可清除）：",
                                ),
                                &current_domain,
                                None,
                            )
                            .await?
                            {
                                let mut cleaned = new_domain.trim();
                                if let Some(stripped) = cleaned.strip_prefix("https://") {
                                    cleaned = stripped;
                                } else if let Some(stripped) = cleaned.strip_prefix("http://") {
                                    cleaned = stripped;
                                }
                                cleaned = cleaned.trim_end_matches('/');
                                let mut app = state.lock().await;
                                app.ngrok_domain = if cleaned.is_empty() { None } else { Some(cleaned.to_string()) };
                                app.log("INFO", "Updated ngrok static domain".into());
                                app.persist_state_with_log();
                            }
                        } else if selected_row == corner_end + 6 {
                            drop(app);
                            tunnel_settings_error = run_tunnel_settings(terminal, state.clone(), current_ui_language)
                                .await
                                .err()
                                .map(|error| error.to_string());
                        }
                    }
                    KeyCode::Char('r') => {
                        confirm_disable_sandbox = false;
                        if !confirm_reset_token_billing {
                            confirm_reset_token_billing = true;
                            continue;
                        }
                        let mut app = state.lock().await;
                        app.reset_token_billing();
                        app.log("INFO", "Token billing totals reset".into());
                        app.persist_state_with_log();
                        confirm_reset_token_billing = false;
                    }
                    _ => {
                        confirm_reset_token_billing = false;
                        confirm_disable_sandbox = false;
                    }
                }
            }
        }
    }
}

fn draw_settings(
    f: &mut Frame,
    current_show_detail_mode: ShowDetailMode,
    current_widget_corner_style: WidgetCornerStyle,
    ui_language: UiLanguage,
    set_catdesk_as_co_author: bool,
    sandbox_enabled: bool,
    handoff_enabled: bool,
    mcp_slug: &str,
    ngrok_domain: Option<&str>,
    tunnel_provider: TunnelProvider,
    tunnel_settings_error: Option<&str>,
    usage_totals: &UsageTotals,
    selected_row: usize,
    confirm_reset_token_billing: bool,
    confirm_disable_sandbox: bool,
) {
    let show_detail_modes = ShowDetailMode::all();
    let widget_corner_styles = WidgetCornerStyle::all();
    let palette = TUI_PALETTE;
    let area = f.area();
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(8),
            Constraint::Length(3),
        ])
        .split(area);

    draw_tui_header(f, chunks[0], &palette, ui_language.text("Settings", "設定"));

    let mut selected_line_idx = 0;
    let mut lines = vec![
        Line::from(""),
        Line::from(Span::styled(
            ui_language.text("  Choose a widget detail mode", "  選擇 Widget 詳細程度"),
            Style::default()
                .fg(palette.title_fg)
                .add_modifier(Modifier::BOLD),
        )),
    ];
    for (idx, detail_mode) in show_detail_modes.iter().enumerate() {
        let row_idx = idx;
        let selected = row_idx == selected_row;
        let marker = if selected { ">" } else { " " };
        let name_style = if selected {
            Style::default()
                .fg(palette.key_fg)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(palette.primary_fg)
        };
        lines.push(Line::from(""));
        if selected {
            selected_line_idx = lines.len();
        }
        let mut spans = vec![Span::styled(
            format!(
                " {} [{}] {}",
                marker,
                row_idx + 1,
                detail_mode.label_for(ui_language)
            ),
            name_style,
        )];
        if *detail_mode == current_show_detail_mode {
            spans.push(Span::styled(
                ui_language.text("  [current]", "  [目前]"),
                Style::default()
                    .fg(palette.secondary_fg)
                    .add_modifier(Modifier::BOLD),
            ));
        }
        lines.push(Line::from(spans));
        lines.push(Line::from(vec![Span::styled(
            format!("     {}", detail_mode.description_for(ui_language)),
            Style::default().fg(palette.muted_fg),
        )]));
    }

    let widget_corner_start = show_detail_modes.len();
    lines.push(Line::from(""));
    lines.push(Line::from(vec![Span::styled(
        ui_language.text("  Choose a widget corner style", "  選擇 Widget 邊角樣式"),
        Style::default()
            .fg(palette.title_fg)
            .add_modifier(Modifier::BOLD),
    )]));
    for (idx, corner_style) in widget_corner_styles.iter().enumerate() {
        let row_idx = widget_corner_start + idx;
        let selected = row_idx == selected_row;
        let marker = if selected { ">" } else { " " };
        let name_style = if selected {
            Style::default()
                .fg(palette.key_fg)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(palette.primary_fg)
        };
        lines.push(Line::from(""));
        if selected {
            selected_line_idx = lines.len();
        }
        let mut spans = vec![Span::styled(
            format!(
                " {} [{}] {}",
                marker,
                row_idx + 1,
                corner_style.label_for(ui_language)
            ),
            name_style,
        )];
        if *corner_style == current_widget_corner_style {
            spans.push(Span::styled(
                ui_language.text("  [current]", "  [目前]"),
                Style::default()
                    .fg(palette.secondary_fg)
                    .add_modifier(Modifier::BOLD),
            ));
        }
        lines.push(Line::from(spans));
        lines.push(Line::from(vec![Span::styled(
            format!("     {}", corner_style.description_for(ui_language)),
            Style::default().fg(palette.muted_fg),
        )]));
    }

    let sandbox_row = widget_corner_start + widget_corner_styles.len();
    let sandbox_selected = sandbox_row == selected_row;
    let sandbox_marker = if sandbox_selected { ">" } else { " " };
    let sandbox_name_style = if sandbox_selected {
        Style::default()
            .fg(palette.key_fg)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(palette.primary_fg)
    };
    lines.push(Line::from(""));
    lines.push(Line::from(vec![Span::styled(
        ui_language.text("  Command sandbox", "  指令沙盒"),
        Style::default()
            .fg(palette.title_fg)
            .add_modifier(Modifier::BOLD),
    )]));
    if sandbox_selected {
        selected_line_idx = lines.len();
    }
    lines.push(Line::from(vec![Span::styled(
        format!(
            " {} [{}] {}",
            sandbox_marker,
            sandbox_row + 1,
            ui_language.text(
                "Sandbox run_command and start_command",
                "用沙盒執行 run_command 和 start_command"
            )
        ),
        sandbox_name_style,
    )]));
    lines.push(Line::from(vec![
        Span::styled("     ", Style::default()),
        Span::styled(
            if sandbox_enabled {
                ui_language.text("[enabled]", "[已啟用]")
            } else {
                ui_language.text("[disabled]", "[已停用]")
            },
            Style::default().fg(if sandbox_enabled {
                palette.success_fg
            } else {
                palette.danger_fg
            }),
        ),
    ]));
    lines.push(Line::from(vec![Span::styled(
        if confirm_disable_sandbox {
            ui_language.text(
                "     Warning: disabling runs Linux commands directly through /bin/bash. Press Enter again to confirm.",
                "     警告：停用後 Linux 指令會直接透過 /bin/bash 執行。再按一次 Enter 確認。",
            )
        } else {
            ui_language.text(
                "     On Linux, enabled uses bubblewrap; disabled runs directly through /bin/bash.",
                "     在 Linux 上，啟用時使用 bubblewrap；停用時直接透過 /bin/bash 執行。",
            )
        },
        Style::default().fg(if confirm_disable_sandbox {
            palette.danger_fg
        } else {
            palette.muted_fg
        }),
    )]));

    let co_author_row = sandbox_row + 1;
    let co_author_selected = co_author_row == selected_row;
    let co_author_marker = if co_author_selected { ">" } else { " " };
    let co_author_name_style = if co_author_selected {
        Style::default()
            .fg(palette.key_fg)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(palette.primary_fg)
    };
    lines.push(Line::from(""));
    lines.push(Line::from(vec![Span::styled(
        ui_language.text("  Commit attribution", "  Commit 署名"),
        Style::default()
            .fg(palette.title_fg)
            .add_modifier(Modifier::BOLD),
    )]));
    if co_author_selected {
        selected_line_idx = lines.len();
    }
    lines.push(Line::from(vec![Span::styled(
        format!(
            " {} [{}] {}",
            co_author_marker,
            co_author_row + 1,
            ui_language.text("Set CatDesk as co-author", "將 CatDesk 設為共同作者")
        ),
        co_author_name_style,
    )]));
    lines.push(Line::from(vec![
        Span::styled("     ", Style::default()),
        Span::styled(
            if set_catdesk_as_co_author {
                ui_language.text("[enabled]", "[已啟用]")
            } else {
                ui_language.text("[disabled]", "[已停用]")
            },
            Style::default().fg(if set_catdesk_as_co_author {
                palette.success_fg
            } else {
                palette.muted_fg
            }),
        ),
    ]));

    lines.push(Line::from(vec![Span::styled(
        ui_language.text(
            "     When enabled, CatDesk automatically appends \"Co-Authored-By: CatDesk\" to git commits and blocks manually written CatDesk co-author trailers.",
            "     啟用後，CatDesk 會自動在 Git commit 加上 \"Co-Authored-By: CatDesk\"，並阻止手動加入重複的 CatDesk co-author trailer。",
        ),
        Style::default().fg(palette.muted_fg),
    )]));

    let handoff_row = co_author_row + 1;
    let handoff_selected = handoff_row == selected_row;
    let handoff_marker = if handoff_selected { ">" } else { " " };
    let handoff_name_style = if handoff_selected {
        Style::default()
            .fg(palette.key_fg)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(palette.primary_fg)
    };
    lines.push(Line::from(""));
    lines.push(Line::from(vec![Span::styled(
        ui_language.text("  Session continuity", "  Session 延續"),
        Style::default()
            .fg(palette.title_fg)
            .add_modifier(Modifier::BOLD),
    )]));
    if handoff_selected {
        selected_line_idx = lines.len();
    }
    lines.push(Line::from(vec![Span::styled(
        format!(
            " {} [{}] {}",
            handoff_marker,
            handoff_row + 1,
            ui_language.text("Enable Library handoff", "啟用 Library handoff")
        ),
        handoff_name_style,
    )]));
    lines.push(Line::from(vec![
        Span::styled("     ", Style::default()),
        Span::styled(
            if handoff_enabled {
                ui_language.text("[enabled]", "[已啟用]")
            } else {
                ui_language.text("[disabled]", "[已停用]")
            },
            Style::default().fg(if handoff_enabled {
                palette.success_fg
            } else {
                palette.muted_fg
            }),
        ),
    ]));
    lines.push(Line::from(vec![Span::styled(
        ui_language.text(
            "     When enabled, CatDesk exposes create_handoff and adds ChatGPT Library continuity guidance.",
            "     啟用後，CatDesk 會提供 create_handoff，並加入 ChatGPT Library 延續指引。",
        ),
        Style::default().fg(palette.muted_fg),
    )]));

    let slug_keep_row = handoff_row + 1;
    let slug_keep_selected = slug_keep_row == selected_row;
    let slug_keep_marker = if slug_keep_selected { ">" } else { " " };
    let slug_keep_name_style = if slug_keep_selected {
        Style::default()
            .fg(palette.key_fg)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(palette.primary_fg)
    };

    let slug_new_row = slug_keep_row + 1;
    let slug_new_selected = slug_new_row == selected_row;
    let slug_new_marker = if slug_new_selected { ">" } else { " " };
    let slug_new_name_style = if slug_new_selected {
        Style::default()
            .fg(palette.key_fg)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(palette.primary_fg)
    };

    let domain_row = slug_new_row + 1;
    let domain_selected = domain_row == selected_row;
    let domain_marker = if domain_selected { ">" } else { " " };
    let domain_name_style = if domain_selected {
        Style::default()
            .fg(palette.key_fg)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(palette.primary_fg)
    };

    lines.push(Line::from(""));
    lines.push(Line::from(vec![Span::styled(
        ui_language.text("  Connection Security URL", "  連線安全 URL"),
        Style::default()
            .fg(palette.title_fg)
            .add_modifier(Modifier::BOLD),
    )]));
    if slug_keep_selected {
        selected_line_idx = lines.len();
    }
    lines.push(Line::from(vec![Span::styled(
        format!(
            " {} [{}] {}",
            slug_keep_marker,
            slug_keep_row + 1,
            ui_language.text("Keep current recorded slug", "保留目前記錄的 slug")
        ),
        slug_keep_name_style,
    )]));
    lines.push(Line::from(vec![
        Span::styled("     ", Style::default()),
        Span::styled(
            format!("[{}]", mcp_slug),
            Style::default().fg(palette.muted_fg),
        ),
    ]));
    if slug_new_selected {
        selected_line_idx = lines.len();
    }
    lines.push(Line::from(vec![Span::styled(
        format!(
            " {} [{}] {}",
            slug_new_marker,
            slug_new_row + 1,
            ui_language.text("Generate new random slug", "產生新的隨機 slug")
        ),
        slug_new_name_style,
    )]));
    if domain_selected {
        selected_line_idx = lines.len();
    }
    lines.push(Line::from(vec![Span::styled(
        format!(
            " {} [{}] {}",
            domain_marker,
            domain_row + 1,
            ui_language.text("Set ngrok static domain", "設定 ngrok 固定網域")
        ),
        domain_name_style,
    )]));
    lines.push(Line::from(vec![
        Span::styled("     ", Style::default()),
        Span::styled(
            if let Some(domain) = ngrok_domain {
                format!("[{}]", domain)
            } else {
                ui_language.text("[not set]", "[未設定]").to_string()
            },
            Style::default().fg(palette.muted_fg),
        ),
    ]));
    lines.push(Line::from(vec![Span::styled(
        ui_language.text(
            "     Pro tip: Your permanent ngrok-free.dev domain is auto-saved above.",
            "     提示：你的永久 ngrok-free.dev 網域會自動儲存在上方。",
        ),
        Style::default().fg(palette.muted_fg),
    )]));
    let tunnel_row = domain_row + 1;
    let tunnel_selected = tunnel_row == selected_row;
    if tunnel_selected {
        selected_line_idx = lines.len();
    }
    let tunnel_style = if tunnel_selected {
        Style::default().fg(palette.key_fg).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(palette.primary_fg)
    };
    lines.push(Line::from(vec![
        Span::styled(
            format!(
                " {} [{}] {}",
                if tunnel_selected { ">" } else { " " },
                tunnel_row + 1,
                ui_language.text("Tunnel provider", "隧道服務"),
            ),
            tunnel_style,
        ),
        Span::styled(format!("  [{}]", tunnel_provider.label()), Style::default().fg(palette.muted_fg)),
    ]));
    if let Some(error) = tunnel_settings_error {
        lines.push(Line::styled(format!("     {error}"), Style::default().fg(palette.danger_fg)));
    }
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        ui_language.text("  Token billing", "  Token 計費"),
        Style::default()
            .fg(palette.title_fg)
            .add_modifier(Modifier::BOLD),
    )));
    lines.push(Line::from(vec![
        Span::styled(
            ui_language.text("  Input ", "  輸入 "),
            Style::default().fg(palette.muted_fg),
        ),
        Span::styled(
            usage_totals.tool_input_tokens.to_string(),
            Style::default().fg(palette.primary_fg),
        ),
        Span::styled(
            ui_language.text("   Output ", "   輸出 "),
            Style::default().fg(palette.muted_fg),
        ),
        Span::styled(
            usage_totals.tool_output_tokens.to_string(),
            Style::default().fg(palette.primary_fg),
        ),
    ]));
    lines.push(Line::from(vec![
        Span::styled(
            ui_language.text("  Total ", "  總計 "),
            Style::default().fg(palette.muted_fg),
        ),
        Span::styled(
            usage_totals.total_tokens.to_string(),
            Style::default()
                .fg(palette.secondary_fg)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            ui_language.text("   Tool calls ", "   工具呼叫 "),
            Style::default().fg(palette.muted_fg),
        ),
        Span::styled(
            usage_totals.tool_call_count.to_string(),
            Style::default().fg(palette.primary_fg),
        ),
    ]));
    lines.push(Line::from(vec![
        Span::styled("  [r]", Style::default().fg(palette.warning_fg)),
        Span::styled(
            if confirm_reset_token_billing {
                ui_language.text(
                    " Press again to confirm token billing reset",
                    " 再按一次確認重設 Token 計費",
                )
            } else {
                ui_language.text(" Reset token billing totals", " 重設 Token 計費總計")
            },
            Style::default().fg(if confirm_reset_token_billing {
                palette.danger_fg
            } else {
                palette.muted_fg
            }),
        ),
    ]));

    let visible_height = chunks[1].height.saturating_sub(2);
    let max_scroll = (lines.len() as u16).saturating_sub(visible_height);
    let target_scroll = (selected_line_idx as u16).saturating_sub(visible_height / 2);
    let scroll_y = target_scroll.min(max_scroll);

    let body = Paragraph::new(lines).scroll((scroll_y, 0)).block(
        Block::default()
            .title(ui_language.text(" Preferences & Billing ", " 偏好與計費 "))
            .borders(Borders::ALL)
            .border_type(palette.border_type)
            .border_style(Style::default().fg(palette.border_fg)),
    );
    f.render_widget(body, chunks[1]);

    let keys = Paragraph::new(Line::from(vec![
        Span::styled("  [Up/Down]", Style::default().fg(palette.key_fg)),
        Span::raw(ui_language.text(" Select  ", " 選擇  ")),
        Span::styled("[Enter]", Style::default().fg(palette.success_fg)),
        Span::raw(ui_language.text(" Apply  ", " 套用  ")),
        Span::styled(
            "[r]",
            Style::default().fg(if confirm_reset_token_billing {
                palette.danger_fg
            } else {
                palette.warning_fg
            }),
        ),
        Span::raw(if confirm_reset_token_billing {
            ui_language.text(" Confirm reset  ", " 確認重設  ")
        } else {
            ui_language.text(" Reset token billing  ", " 重設 Token 計費  ")
        }),
        Span::styled("[q/Esc]", Style::default().fg(palette.danger_fg)),
        Span::raw(ui_language.text(" Back", " 返回")),
    ]))
    .block(
        Block::default()
            .title(ui_language.text(" Keys ", " 按鍵 "))
            .borders(Borders::ALL)
            .border_type(palette.border_type)
            .border_style(Style::default().fg(palette.border_fg)),
    );
    f.render_widget(keys, chunks[2]);
}

async fn mode_is_browser_enabled(state: SharedState) -> bool {
    state.lock().await.mode.browser_enabled()
}

fn browser_identity_matches(
    browser: &browser::DetectedBrowser,
    selected: &browser::DetectedBrowser,
) -> bool {
    browser.path == selected.path && browser.binary == selected.binary
}

fn selected_supported_browser_idx(
    browsers: &[browser::DetectedBrowser],
    selected_browser: Option<&browser::DetectedBrowser>,
) -> usize {
    let supported_indices: Vec<usize> = browsers
        .iter()
        .enumerate()
        .filter(|(_, browser)| browser.mcp_supported)
        .map(|(idx, _)| idx)
        .collect();
    if supported_indices.is_empty() {
        return 0;
    }
    let Some(selected_browser) = selected_browser else {
        return 0;
    };
    let Some(browser_idx) = browsers
        .iter()
        .position(|browser| browser_identity_matches(browser, selected_browser))
    else {
        return 0;
    };
    supported_indices
        .iter()
        .position(|idx| *idx == browser_idx)
        .unwrap_or(0)
}

async fn run_browser_select(
    terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>,
    state: SharedState,
) -> Result<bool, Box<dyn std::error::Error>> {
    let mut browsers = browser::detect_browsers();
    let mut selected_supported_idx = {
        let mut app = state.lock().await;
        app.detected_browsers = browsers.clone();
        let selected_missing = app.selected_browser.as_ref().is_some_and(|selected| {
            !browsers
                .iter()
                .any(|browser| browser_identity_matches(browser, selected))
        });
        if selected_missing {
            app.selected_browser = None;
            app.persist_state_with_log();
        }
        selected_supported_browser_idx(&browsers, app.selected_browser.as_ref())
    };
    loop {
        let supported_indices: Vec<usize> = browsers
            .iter()
            .enumerate()
            .filter(|(_, b)| b.mcp_supported)
            .map(|(idx, _)| idx)
            .collect();
        if !supported_indices.is_empty() {
            selected_supported_idx =
                selected_supported_idx.min(supported_indices.len().saturating_sub(1));
        } else {
            selected_supported_idx = 0;
        }

        let current_ui_language = state.lock().await.ui_language;
        terminal.draw(|f| {
            draw_browser_select(
                f,
                &browsers,
                &supported_indices,
                selected_supported_idx,
                current_ui_language,
            )
        })?;

        if event::poll(UI_POLL_INTERVAL)? {
            if let Event::Key(key) = event::read()? {
                if key.kind != KeyEventKind::Press {
                    continue;
                }
                match key.code {
                    KeyCode::Char('q') => return Ok(false),
                    KeyCode::Char('r') => {
                        browsers = browser::detect_browsers();
                        let mut app = state.lock().await;
                        app.detected_browsers = browsers.clone();
                        let selected_missing =
                            app.selected_browser.as_ref().is_some_and(|selected| {
                                !browsers
                                    .iter()
                                    .any(|browser| browser_identity_matches(browser, selected))
                            });
                        if selected_missing {
                            app.selected_browser = None;
                            app.persist_state_with_log();
                        }
                        selected_supported_idx = selected_supported_browser_idx(
                            &browsers,
                            app.selected_browser.as_ref(),
                        );
                    }
                    KeyCode::Up => {
                        selected_supported_idx = selected_supported_idx.saturating_sub(1)
                    }
                    KeyCode::Down => {
                        if selected_supported_idx + 1 < supported_indices.len() {
                            selected_supported_idx += 1;
                        }
                    }
                    KeyCode::Enter => {
                        if let Some(selected_idx) = supported_indices.get(selected_supported_idx) {
                            if let Some(selected) = browsers.get(*selected_idx).cloned() {
                                persist_selected_browser(state.clone(), selected).await;
                                return Ok(true);
                            }
                        }
                    }
                    KeyCode::Char(c) if c.is_ascii_digit() => {
                        let index = c.to_digit(10).unwrap_or(0) as usize;
                        if index == 0 {
                            continue;
                        }
                        let target_idx = index - 1;
                        if let Some(browser_idx) = supported_indices.get(target_idx) {
                            if let Some(selected) = browsers.get(*browser_idx).cloned() {
                                persist_selected_browser(state.clone(), selected).await;
                                return Ok(true);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

async fn persist_selected_browser(state: SharedState, selected: browser::DetectedBrowser) {
    let remote_info = selected
        .remote_debug_target
        .as_deref()
        .unwrap_or("not active");
    let mut app = state.lock().await;
    app.selected_browser = Some(selected.clone());
    app.log(
        "INFO",
        format!(
            "Selected browser: {} ({}, {})",
            selected.name, selected.binary, selected.path
        ),
    );
    app.log(
        "INFO",
        format!("Selected browser remote debugging: {remote_info}"),
    );
    app.persist_state_with_log();
}

fn draw_browser_select(
    f: &mut Frame,
    browsers: &[browser::DetectedBrowser],
    supported_indices: &[usize],
    selected_supported_idx: usize,
    ui_language: UiLanguage,
) {
    let palette = TUI_PALETTE;
    let area = f.area();
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(10),
            Constraint::Length(3),
        ])
        .split(area);

    draw_tui_header(
        f,
        chunks[0],
        &palette,
        ui_language.text(
            "Select Browser - Installed and Remote Debugging Status",
            "選擇瀏覽器 - 已安裝與遠端除錯狀態",
        ),
    );

    let active_summary = browser::format_active_remote_debug_names(browsers);
    let mut lines: Vec<Line> = vec![
        Line::from(vec![
            Span::styled(
                ui_language.text("  Installed browsers ", "  已安裝瀏覽器 "),
                Style::default().fg(palette.muted_fg),
            ),
            Span::styled(
                browsers.len().to_string(),
                Style::default()
                    .fg(palette.title_fg)
                    .add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::from(vec![
            Span::styled(
                ui_language.text("  Remote debugging active ", "  遠端除錯啟用 "),
                Style::default().fg(palette.muted_fg),
            ),
            Span::styled(active_summary, Style::default().fg(palette.success_fg)),
        ]),
        Line::from(vec![
            Span::styled(
                ui_language.text("  Selectable (Chromium) ", "  可選擇（Chromium） "),
                Style::default().fg(palette.muted_fg),
            ),
            Span::styled(
                supported_indices.len().to_string(),
                Style::default()
                    .fg(palette.key_fg)
                    .add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::from(""),
    ];

    if browsers.is_empty() {
        lines.push(Line::from(Span::styled(
            ui_language.text(
                "  No browser found in PATH. Press [r] to rescan, [q] to quit.",
                "  在 PATH 中找不到瀏覽器。按 [r] 重新掃描，[q] 離開。",
            ),
            Style::default().fg(palette.danger_fg),
        )));
    } else if supported_indices.is_empty() {
        lines.push(Line::from(Span::styled(
            ui_language.text(
                "  Only unsupported browsers found (e.g. Firefox). Chromium browsers are required.",
                "  只找到尚未支援的瀏覽器（例如 Firefox）。需要 Chromium 瀏覽器。",
            ),
            Style::default().fg(palette.danger_fg),
        )));
        lines.push(Line::from(""));
        for browser in browsers {
            lines.push(Line::from(vec![Span::styled(
                format!("   [x] {} ({})", browser.name, browser.binary),
                Style::default().fg(palette.muted_fg),
            )]));
            lines.push(Line::from(vec![Span::styled(
                format!(
                    "     {} {}",
                    ui_language.text("status", "狀態"),
                    if ui_language.is_traditional_chinese() {
                        if browser.mcp_supported {
                            "Chromium（支援）"
                        } else {
                            "尚未支援（Firefox 的 CDP bridge 尚未接上）"
                        }
                    } else {
                        browser.support_note.as_str()
                    }
                ),
                Style::default().fg(palette.warning_fg),
            )]));
            lines.push(Line::from(""));
        }
    } else {
        let selected_browser_index = supported_indices
            .get(selected_supported_idx)
            .copied()
            .unwrap_or(supported_indices[0]);
        for (idx, browser) in browsers.iter().enumerate() {
            let selected = idx == selected_browser_index;
            let prefix = if selected { ">" } else { " " };
            let quick_pick_num = supported_indices
                .iter()
                .position(|candidate_idx| *candidate_idx == idx)
                .map(|v| v + 1);
            let title_style = if !browser.mcp_supported {
                Style::default().fg(palette.muted_fg)
            } else if selected {
                Style::default()
                    .fg(palette.key_fg)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(palette.primary_fg)
            };
            if let Some(num) = quick_pick_num {
                lines.push(Line::from(vec![Span::styled(
                    format!(
                        " {} [{}] {} ({})",
                        prefix, num, browser.name, browser.binary
                    ),
                    title_style,
                )]));
            } else {
                lines.push(Line::from(vec![Span::styled(
                    format!("   [x] {} ({})", browser.name, browser.binary),
                    title_style,
                )]));
            }
            lines.push(Line::from(vec![Span::styled(
                format!("     {} {}", ui_language.text("path", "路徑"), browser.path),
                Style::default().fg(palette.muted_fg),
            )]));
            lines.push(Line::from(vec![Span::styled(
                format!(
                    "     {} {}",
                    ui_language.text("status", "狀態"),
                    if ui_language.is_traditional_chinese() {
                        if browser.mcp_supported {
                            "Chromium（支援）"
                        } else {
                            "尚未支援（Firefox 的 CDP bridge 尚未接上）"
                        }
                    } else {
                        browser.support_note.as_str()
                    }
                ),
                Style::default().fg(if browser.mcp_supported {
                    palette.success_fg
                } else {
                    palette.warning_fg
                }),
            )]));
            if !browser.mcp_supported {
                lines.push(Line::from(vec![Span::styled(
                    ui_language.text(
                        "     remote debugging integration not supported yet",
                        "     尚未支援遠端除錯整合",
                    ),
                    Style::default().fg(palette.warning_fg),
                )]));
            } else if browser.remote_debug_active {
                let target = browser.remote_debug_target.as_deref().unwrap_or("unknown");
                let pid = browser
                    .remote_debug_pid
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "--".into());
                lines.push(Line::from(vec![Span::styled(
                    if ui_language.is_traditional_chinese() {
                        format!("     遠端除錯已啟用：{target}（PID {pid}）")
                    } else {
                        format!("     remote debugging ACTIVE at {target} (pid {pid})")
                    },
                    Style::default().fg(palette.success_fg),
                )]));
            } else {
                lines.push(Line::from(vec![Span::styled(
                    if ui_language.is_traditional_chinese() {
                        format!(
                            "     遠端除錯未啟用（支援參數 {}）",
                            browser.remote_debug_hint
                        )
                    } else {
                        format!(
                            "     remote debugging not active (supported flag {})",
                            browser.remote_debug_hint
                        )
                    },
                    Style::default().fg(palette.warning_fg),
                )]));
            }
            lines.push(Line::from(""));
        }
    }

    let body = Paragraph::new(lines).block(
        Block::default()
            .title(ui_language.text(" Browser List ", " 瀏覽器清單 "))
            .borders(Borders::ALL)
            .border_type(palette.border_type)
            .border_style(Style::default().fg(palette.border_fg)),
    );
    f.render_widget(body, chunks[1]);

    let keys = Paragraph::new(Line::from(vec![
        Span::styled("  [Up/Down]", Style::default().fg(palette.key_fg)),
        Span::raw(ui_language.text(" Select  ", " 選擇  ")),
        Span::styled("[1-9]", Style::default().fg(palette.key_fg)),
        Span::raw(ui_language.text(
            " Quick select (Chromium only)  ",
            " 快速選擇（僅 Chromium）  ",
        )),
        Span::styled("[Enter]", Style::default().fg(palette.success_fg)),
        Span::raw(ui_language.text(" Confirm  ", " 確認  ")),
        Span::styled("[r]", Style::default().fg(palette.warning_fg)),
        Span::raw(ui_language.text(" Rescan  ", " 重新掃描  ")),
        Span::styled("[q]", Style::default().fg(palette.danger_fg)),
        Span::raw(ui_language.text(" Quit", " 離開")),
    ]))
    .block(
        Block::default()
            .title(ui_language.text(" Keys ", " 按鍵 "))
            .borders(Borders::ALL)
            .border_type(palette.border_type)
            .border_style(Style::default().fg(palette.border_fg)),
    );
    f.render_widget(keys, chunks[2]);
}

fn find_available_remote_debug_port(start: u16, end: u16) -> Option<u16> {
    (start..=end).find(|port| std::net::TcpListener::bind(("127.0.0.1", *port)).is_ok())
}

fn sanitize_for_filename(input: &str) -> String {
    let sanitized: String = input
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    if sanitized.is_empty() {
        "browser".into()
    } else {
        sanitized
    }
}

async fn wait_remote_debug_ready(port: u16, timeout: Duration) -> bool {
    let client = reqwest::Client::new();
    let endpoint = format!("http://127.0.0.1:{port}/json/version");
    let started = Instant::now();
    while started.elapsed() < timeout {
        let result = client
            .get(&endpoint)
            .timeout(Duration::from_millis(600))
            .send()
            .await;
        if let Ok(response) = result {
            if response.status().is_success() {
                return true;
            }
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    false
}

async fn ensure_selected_browser_remote_debugging(
    state: SharedState,
    selected_browser: Option<browser::DetectedBrowser>,
) -> Option<browser::DetectedBrowser> {
    let Some(mut selected) = selected_browser else {
        return None;
    };
    if !selected.mcp_supported {
        state.lock().await.log(
            "ERROR",
            format!(
                "Selected browser {} is not supported yet for chrome-devtools-mcp",
                selected.name
            ),
        );
        return None;
    }
    if selected.remote_debug_active && selected.remote_debug_target.is_some() {
        return Some(selected);
    }

    let Some(port) = find_available_remote_debug_port(9222, 9322) else {
        state.lock().await.log(
            "ERROR",
            "No available local port in range 9222-9322 for remote debugging".into(),
        );
        return Some(selected);
    };

    let catdesk_port = state.lock().await.port;
    let user_data_dir = format!(
        "/tmp/catdesk-remote-debug-{}-{catdesk_port}",
        sanitize_for_filename(&selected.binary)
    );
    if let Err(e) = std::fs::create_dir_all(&user_data_dir) {
        state.lock().await.log(
            "WARN",
            format!("Failed to create user data dir {user_data_dir}: {e}"),
        );
    }

    let mut command = tokio::process::Command::new(&selected.path);
    command
        .arg(format!("--remote-debugging-port={port}"))
        .arg("--remote-debugging-address=127.0.0.1")
        .arg(format!("--user-data-dir={user_data_dir}"))
        .arg("--no-first-run")
        .arg("--no-default-browser-check")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());

    let child = match command.spawn() {
        Ok(child) => child,
        Err(e) => {
            state.lock().await.log(
                "ERROR",
                format!(
                    "Failed to launch {} with remote debugging: {}",
                    selected.name, e
                ),
            );
            return Some(selected);
        }
    };
    let launched_pid = child.id();

    let existing_child = {
        let mut app = state.lock().await;
        app.remote_browser_child.take()
    };
    if let Some(mut old_child) = existing_child {
        let _ = old_child.kill().await;
    }

    {
        let mut app = state.lock().await;
        app.remote_browser_child = Some(child);
        app.log(
            "INFO",
            format!(
                "Launched {} with remote debugging on 127.0.0.1:{}",
                selected.name, port
            ),
        );
    }

    if wait_remote_debug_ready(port, Duration::from_secs(10)).await {
        selected.remote_debug_active = true;
        selected.remote_debug_target = Some(format!("127.0.0.1:{port}"));
        selected.remote_debug_pid = launched_pid;
        {
            let mut app = state.lock().await;
            app.selected_browser = Some(selected.clone());
            app.log(
                "INFO",
                format!(
                    "Remote debugging ready for {} at 127.0.0.1:{}",
                    selected.name, port
                ),
            );
            app.persist_state_with_log();
        }
        Some(selected)
    } else {
        state.lock().await.log(
            "WARN",
            format!(
                "Remote debugging endpoint for {} did not become ready in time",
                selected.name
            ),
        );
        Some(selected)
    }
}

// ── Start services ──────────────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq)]
enum BrowserStartup {
    LaunchIfNeeded,
    AttachOnly,
}

async fn start_services(
    state: SharedState,
    ui_events: UnboundedSender<ServerUiEvent>,
    browser_startup: BrowserStartup,
) -> Option<Arc<Mutex<DevtoolsBridge>>> {
    let (port, mode, mut detected_browsers, mut selected_browser) = {
        let app = state.lock().await;
        (
            app.port,
            app.mode,
            app.detected_browsers.clone(),
            app.selected_browser.clone(),
        )
    };

    if mode.browser_enabled() && detected_browsers.is_empty() {
        detected_browsers = browser::detect_browsers();
    }
    if mode.browser_enabled() && browser_startup == BrowserStartup::LaunchIfNeeded {
        selected_browser =
            ensure_selected_browser_remote_debugging(state.clone(), selected_browser).await;
        detected_browsers = browser::detect_browsers();
        if let Some(selected) = &selected_browser {
            if let Some(refreshed) = detected_browsers
                .iter()
                .find(|b| b.path == selected.path && b.binary == selected.binary)
                .cloned()
            {
                selected_browser = Some(refreshed);
            }
        }
        let mut app = state.lock().await;
        app.detected_browsers = detected_browsers.clone();
        app.selected_browser = selected_browser.clone();
        app.persist_state_with_log();
    }

    let browser_summary = browser::format_browser_names(&detected_browsers);
    let remote_support_summary = browser::format_remote_debug_names(&detected_browsers);
    let remote_active_summary = browser::format_active_remote_debug_names(&detected_browsers);
    let browser_details: Vec<String> = detected_browsers
        .iter()
        .map(|b| {
            format!(
                "Browser: {} (binary: {}, path: {}, support: {}, remote debug flag: {}, remote debug active: {}, pid: {})",
                b.name,
                b.binary,
                b.path,
                b.support_note,
                b.remote_debug_hint,
                b.remote_debug_target.as_deref().unwrap_or("no"),
                b.remote_debug_pid
                    .map(|pid| pid.to_string())
                    .unwrap_or_else(|| "--".into())
            )
        })
        .collect();
    {
        let mut app = state.lock().await;
        app.detected_browsers = detected_browsers;
        if browser_summary == "--" {
            app.log("WARN", "No local browser found in PATH".into());
        } else {
            app.log("INFO", format!("Local browsers: {browser_summary}"));
        }
        if remote_support_summary == "--" {
            app.log(
                "WARN",
                "No detected browser supports remote debugging".into(),
            );
        } else {
            app.log(
                "INFO",
                format!("Remote debugging supported: {remote_support_summary}"),
            );
        }
        if remote_active_summary == "--" {
            app.log(
                "WARN",
                "No browser currently runs with remote debugging".into(),
            );
        } else {
            app.log(
                "INFO",
                format!("Remote debugging active: {remote_active_summary}"),
            );
        }
        if mode.browser_enabled() {
            if let Some(selected) = &selected_browser {
                let target = selected
                    .remote_debug_target
                    .as_deref()
                    .unwrap_or("launch new browser instance");
                app.log(
                    "INFO",
                    format!(
                        "Using browser: {} ({}) -> {}",
                        selected.name, selected.path, target
                    ),
                );
            } else {
                app.log("WARN", "No browser was selected before startup".into());
            }
        }
        for detail in browser_details {
            app.log("INFO", detail);
        }
    }

    // Start MCP HTTP server
    let devtools_bridge = if mode.browser_enabled() {
        if selected_browser.is_none() {
            state.lock().await.log(
                "ERROR",
                "Browser mode requires selecting a supported Chromium browser".into(),
            );
            None
        } else {
            state
                .lock()
                .await
                .log("INFO", "Starting chrome-devtools-mcp...".into());
            match DevtoolsBridge::start(selected_browser.as_ref()).await {
                Ok(bridge) => {
                    let mut app = state.lock().await;
                    app.devtools_running = true;
                    app.log("INFO", "chrome-devtools-mcp started".into());
                    Some(bridge)
                }
                Err(e) => {
                    let mut app = state.lock().await;
                    app.log("ERROR", format!("chrome-devtools-mcp: {e}"));
                    None
                }
            }
        }
    } else {
        None
    };

    if mode.browser_enabled()
        && browser_startup == BrowserStartup::AttachOnly
        && devtools_bridge.is_none()
    {
        return None;
    }

    let (mcp_path, command_jobs) = {
        let app = state.lock().await;
        (app.mcp_path(), app.command_jobs.clone())
    };
    let router = server::router(
        state.clone(),
        devtools_bridge.clone(),
        command_jobs,
        mcp_path,
        ui_events,
    );
    let listener = match tokio::net::TcpListener::bind(format!("127.0.0.1:{port}")).await {
        Ok(l) => l,
        Err(e) => {
            state
                .lock()
                .await
                .log("ERROR", format!("Failed to bind port {port}: {e}"));
            return devtools_bridge;
        }
    };

    let (workspace_root, workspace_worker, local_only) = {
        let app = state.lock().await;
        (app.workspace_root.clone(), app.workspace_worker, app.local_only)
    };
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    // Registration checks existing workers over HTTP. Keep the listener live
    // while probing, and never block the Tokio executor on registry I/O.
    let registration = tokio::task::spawn_blocking(move || {
        workspace_router::register_workspace(&workspace_root, port)
    })
    .await;
    if let Err(error) = registration.unwrap_or_else(|error| Err(std::io::Error::other(error))) {
        handle.abort();
        state.lock().await.log(
            "ERROR",
            format!("Failed to register workspace for session routing: {error}"),
        );
        return devtools_bridge;
    }

    {
        let mut app = state.lock().await;
        app.server_running = true;
        app.server_handle = Some(handle);
        app.log("INFO", format!("MCP Server started on port {port}"));
        if workspace_worker {
            app.log(
                "INFO",
                "Workspace worker is ready; the existing CatDesk connector will route a ChatGPT session here when needed."
                    .into(),
            );
        }
    }

    if !local_only && !workspace_worker && let Err(error) = ngrok::start(state.clone()).await {
        let mut app = state.lock().await;
        app.log("ERROR", format!("ngrok: {error}"));
        app.tunnel_status = Some(TunnelStatus::Stopped);
        app.tunnel_error = Some(error);
    }

    devtools_bridge
}

// ── Dashboard layout editing ──────────────────────────────

const DASHBOARD_PANELS: [Panel; 4] = [Panel::Status, Panel::Router, Panel::Logs, Panel::Mascot];

fn dashboard_panel_label(panel: Panel, language: UiLanguage) -> &'static str {
    match panel {
        Panel::Status => language.text("Status", "狀態"),
        Panel::Router => "Router",
        Panel::Logs => language.text("Logs", "紀錄"),
        Panel::Mascot => "Binagotchy",
    }
}

#[derive(Default)]
struct DashboardView {
    available: bool,
    body: Rect,
    status: Rect,
    language: UiLanguage,
    tiled: Option<(DashboardLayout, DashboardGeometry)>,
    classic_height: Option<u16>,
    classic_editable: bool,
    classic_mascot_hidden: bool,
    classic: Option<ClassicDashboardView>,
    mascot_hits: Option<DashboardGeometry>,
    mascot_seed: Option<DashboardLayout>,
    attached_divider: Option<AttachedMascotDivider>,
}

struct AttachedMascotDivider {
    area: Rect,
    total_width: u16,
    mascot_width: u16,
}

struct ClassicDashboardView {
    geometry: DashboardGeometry,
    divider: Rect,
    status_height: u16,
    seed: Option<DashboardLayout>,
}

struct DashboardPresentation<'a> {
    saved: Option<&'a DashboardPreference>,
    editor: Option<&'a DashboardEditor>,
    view: &'a mut DashboardView,
}

#[derive(Default)]
struct DashboardEditor {
    draft: Option<DashboardPreference>,
    drag: Option<DashboardDrag>,
    pointer: Option<(u16, u16)>,
    title_hint_started_at: Option<Instant>,
    add_panel_menu: bool,
}

enum DashboardDrag {
    Move(Panel),
    Hide(Panel),
    Resize {
        divider: Divider,
        layout: DashboardLayout,
        before: Option<DashboardPreference>,
    },
    ResizeClassic {
        original_height: u16,
        before: Option<DashboardPreference>,
    },
    ResizeAttachedMascot {
        start_column: u16,
        total_width: u16,
        original_width: u16,
        before: Option<DashboardPreference>,
    },
}

impl DashboardView {
    fn place(
        body: Rect,
        available: bool,
        saved: Option<&DashboardPreference>,
        editor: Option<&DashboardEditor>,
    ) -> Self {
        let requested = match editor {
            Some(editor) => editor.draft.as_ref(),
            None => saved,
        };
        let mut view = Self { available, body, ..Self::default() };
        if available {
            match requested {
                Some(DashboardPreference::Tiled(layout)) => {
                    view.tiled = layout.geometry(body).map(|geometry| (layout.clone(), geometry));
                }
                requested => {
                    view.classic_height = requested.and_then(|p| p.classic_status_height(body.height));
                    view.classic_editable = editor.is_some();
                    view.classic_mascot_hidden =
                        requested.is_some_and(|preference| !preference.allows_attached_mascot());
                }
            }
        }
        view
    }

    fn panel(&self, panel: Panel) -> Option<Rect> {
        self.tiled.as_ref()?.1.panel(panel)
    }

    fn editable_geometry(&self) -> Option<&DashboardGeometry> {
        self.mascot_hits.as_ref()
            .or_else(|| self.tiled.as_ref().map(|(_, geometry)| geometry))
            .or_else(|| self.classic.as_ref().map(|classic| &classic.geometry))
    }

    fn layout_seed(&self) -> Option<&DashboardLayout> {
        self.tiled.as_ref().map(|(layout, _)| layout)
            .or_else(|| self.classic.as_ref()?.seed.as_ref())
    }

    fn set_attached_mascot_handle(&mut self, area: Rect, total_width: u16) {
        if area.height >= 3 && total_width >= 56 {
            // The two adjacent frame columns form the divider. Leave both title corners alone.
            self.attached_divider = Some(AttachedMascotDivider {
                area: Rect::new(area.x.saturating_sub(1), area.y + 1, 2, area.height - 2),
                total_width,
                mascot_width: area.width,
            });
        }
        if let Some(geometry) = self.editable_geometry() {
            self.mascot_hits = Some(geometry.with_attached_mascot(area));
        }
        if let Some(mut seed) = self.layout_seed().cloned()
            && seed.add_attached_mascot(self.body, area.width)
        {
            // Only use the detached seed after a completed docking operation.
            self.mascot_seed = Some(seed);
        }
    }

    fn close_area(&self, panel: Panel) -> Option<Rect> {
        let geometry = self.editable_geometry()?;
        if DASHBOARD_PANELS.iter().filter(|&&id| geometry.panel(id).is_some()).count() <= 1 {
            return None;
        }
        let area = geometry.panel(panel)?;
        let title_width = terminal_cell_width(dashboard_panel_label(panel, self.language)) as u16 + 4;
        let x = area.x + 2 + title_width;
        (x.saturating_add(3) < area.right()).then(|| Rect::new(x, area.y, 3, 1))
    }

    fn close_at(&self, column: u16, row: u16) -> Option<Panel> {
        DASHBOARD_PANELS.into_iter().find(|&panel| {
            self.close_area(panel).is_some_and(|area| rect_contains(area, column, row))
        })
    }

    fn can_dock(&self) -> bool {
        self.layout_seed().is_some() && self.editable_geometry().is_some_and(|geometry| {
            DASHBOARD_PANELS.iter().filter(|&&panel| geometry.panel(panel).is_some()).take(2).count() == 2
        })
    }

    fn set_classic_handles(&mut self, status: Rect, logs: Rect, router_start: Option<u16>) {
        let status_height = logs.y.saturating_sub(self.body.y);
        if !self.classic_editable
            || status.width < 10
            || logs.height < 3
            || status_height < 12
        {
            return;
        }
        let router = router_start
            .filter(|&y| y > status.y && y < status.bottom().saturating_sub(1))
            .map_or(Rect::default(), |y| Rect {
                y, height: status.bottom() - 1 - y, ..status
            });
        let status_region = if router.height > 0 {
            Rect { height: router.y - status.y, ..status }
        } else {
            status
        };
        let divider = Rect::new(self.body.x, logs.y - 1, self.body.width, 1);
        let split_y = if router.height > 0 { router.y } else { status.y + status.height / 2 };
        self.classic = Some(ClassicDashboardView {
            geometry: DashboardGeometry::for_classic(status_region, router, logs),
            divider,
            status_height,
            seed: DashboardLayout::from_stacked_positions(self.body, split_y, logs.y)
                .map(|mut layout| {
                    if self.classic_mascot_hidden {
                        layout.remove_panel(Panel::Mascot);
                    }
                    layout
                }),
        });
    }
}

impl DashboardEditor {
    fn title_hint_is_bright(&self, now: Instant) -> bool {
        self.title_hint_started_at
            .and_then(|start| now.checked_duration_since(start))
            .is_some_and(|elapsed| (elapsed.as_millis() / LAYOUT_HANDLE_PULSE_MS) % 2 == 0)
    }

    fn cancel_drag(&mut self) {
        match self.drag.take() {
            Some(DashboardDrag::Resize { before, .. }
                | DashboardDrag::ResizeClassic { before, .. }
                | DashboardDrag::ResizeAttachedMascot { before, .. }) => {
                self.draft = before;
            }
            _ => {}
        }
        self.pointer = None;
    }

    fn hidden_panels(&self) -> Vec<Panel> {
        self.draft.as_ref().map(DashboardPreference::hidden_panels).unwrap_or_default()
    }

    fn hide_panel(&mut self, view: &DashboardView, panel: Panel) -> bool {
        if view.close_area(panel).is_none() {
            return false;
        }
        if panel == Panel::Mascot && view.panel(Panel::Mascot).is_none() {
            self.draft = DashboardPreference::with_attached_mascot_hidden(self.draft.as_ref(), true);
            return true;
        }
        let mut layout = view.mascot_seed.as_ref().or_else(|| view.layout_seed()).cloned()
            .unwrap_or_else(DashboardLayout::stacked);
        if !layout.remove_panel(panel) || layout.geometry(view.body).is_none() {
            return false;
        }
        self.draft = Some(DashboardPreference::Tiled(layout));
        true
    }

    fn restore_panel(&mut self, view: &DashboardView, panel: Panel) -> bool {
        if !self.hidden_panels().contains(&panel) || !view.available {
            return false;
        }
        if let Some(DashboardPreference::Tiled(layout)) = self.draft.as_ref() {
            let mut layout = layout.clone();
            if !layout.restore_panel(panel, view.body) {
                return false;
            }
            self.draft = Some(DashboardPreference::Tiled(layout));
            return true;
        }
        if panel == Panel::Mascot {
            self.draft = DashboardPreference::with_attached_mascot_hidden(self.draft.as_ref(), false);
            return true;
        }
        false
    }

    fn dock_at(
        view: &DashboardView,
        source: Panel,
        column: u16,
        row: u16,
    ) -> Option<(DashboardLayout, Panel, Dock)> {
        let (target, dock) = view.editable_geometry()?.drop_target(source, column, row)?;
        let mut candidate = view.mascot_seed.as_ref().or_else(|| view.layout_seed())?.clone();
        if candidate.dock(source, target, dock) && candidate.geometry(view.body).is_some() {
            Some((candidate, target, dock))
        } else {
            None
        }
    }

    fn mouse(&mut self, view: &DashboardView, mouse: MouseEvent) -> bool {
        if self.add_panel_menu {
            return false;
        }
        let (column, row) = (mouse.column, mouse.row);
        let previous = self.pointer.replace((column, row));
        let Some(geometry) = view.editable_geometry() else {
            self.cancel_drag();
            return false;
        };
        let moved_title = matches!(self.drag, Some(DashboardDrag::Move(_)))
            && matches!(mouse.kind, MouseEventKind::Drag(MouseButton::Left) | MouseEventKind::Up(MouseButton::Left))
            && previous != Some((column, row));
        if moved_title {
            self.title_hint_started_at = None;
        }
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.drag = if let Some(panel) = view.close_at(column, row) {
                    Some(DashboardDrag::Hide(panel))
                } else if let Some(divider) = &view.attached_divider
                    && rect_contains(divider.area, column, row)
                {
                    Some(DashboardDrag::ResizeAttachedMascot {
                        start_column: column,
                        total_width: divider.total_width,
                        original_width: divider.mascot_width,
                        before: self.draft.clone(),
                    })
                } else if let Some(classic) = &view.classic
                    && rect_contains(classic.divider, column, row)
                {
                    Some(DashboardDrag::ResizeClassic {
                        original_height: classic.status_height,
                        before: self.draft.clone(),
                    })
                } else if let Some((layout, _)) = &view.tiled
                    && let Some(divider) = geometry.divider_at(column, row)
                {
                    Some(DashboardDrag::Resize {
                        divider,
                        layout: layout.clone(),
                        before: self.draft.clone(),
                    })
                } else if view.can_dock() {
                    geometry.title_at(column, row).map(DashboardDrag::Move)
                } else {
                    None
                };
            }
            MouseEventKind::Drag(MouseButton::Left) | MouseEventKind::Up(MouseButton::Left) => {
                let released = matches!(mouse.kind, MouseEventKind::Up(MouseButton::Left));
                match &self.drag {
                    Some(DashboardDrag::Hide(panel)) if released => {
                        if view.close_at(column, row) == Some(*panel) {
                            self.hide_panel(view, *panel);
                        }
                    }
                    Some(DashboardDrag::Hide(panel)) if view.close_at(column, row) != Some(*panel) => {
                        self.drag = None;
                    }
                    Some(DashboardDrag::Move(panel)) if released => {
                        if let Some((candidate, _, _)) = Self::dock_at(view, *panel, column, row) {
                            self.draft = Some(DashboardPreference::Tiled(candidate));
                        }
                    }
                    Some(DashboardDrag::Resize { divider, layout, before }) => {
                        let mut candidate = layout.clone();
                        self.draft = if candidate.resize(divider, column, row) {
                            Some(DashboardPreference::Tiled(candidate))
                        } else {
                            before.clone()
                        };
                    }
                    Some(DashboardDrag::ResizeClassic { original_height, before }) => {
                        let height = row.saturating_sub(view.body.y).saturating_add(1);
                        let candidate = if before.is_some() {
                            DashboardPreference::with_classic_height(before.as_ref(), view.body.height, height)
                        } else {
                            DashboardPreference::classic_from_height(view.body.height, height)
                        };
                        self.draft = candidate.filter(|pref| {
                            pref.classic_status_height(view.body.height) != Some(*original_height)
                        }).or_else(|| before.clone());
                    }
                    Some(DashboardDrag::ResizeAttachedMascot {
                        start_column, total_width, original_width, before,
                    }) => {
                        let requested = (i32::from(*original_width) + i32::from(*start_column) - i32::from(column))
                            .clamp(0, i32::from(u16::MAX)) as u16;
                        let candidate = DashboardPreference::with_attached_mascot_width(
                            before.as_ref(), *total_width, requested,
                        );
                        self.draft = candidate.filter(|pref| {
                            pref.attached_mascot_width(*total_width) != Some(*original_width)
                        }).or_else(|| before.clone());
                    }
                    _ => {}
                }
                if released {
                    self.drag = None;
                }
            }
            _ => {}
        }
        moved_title
    }
}

fn draw_layout_editor_handles(
    f: &mut Frame,
    view: &DashboardView,
    editor: &DashboardEditor,
    language: UiLanguage,
    now: Instant,
) {
    let Some(geometry) = view.editable_geometry() else {
        return;
    };
    let palette = TUI_PALETTE;
    let source = match &editor.drag {
        Some(DashboardDrag::Move(panel)) => Some(*panel),
        _ => None,
    };
    let target = source.and_then(|source| {
        let (column, row) = editor.pointer?;
        DashboardEditor::dock_at(view, source, column, row).map(|(_, target, dock)| (target, dock))
    });
    let active_style = Style::default().fg(palette.selection_fg).bg(palette.selection_bg);
    let handle_style = Style::default().fg(palette.info_fg);
    let can_dock = view.can_dock();
    for panel in DASHBOARD_PANELS {
        if can_dock {
            if let Some(area) = geometry.panel(panel) {
                let label = dashboard_panel_label(panel, language);
                let moving = source == Some(panel);
                // Blink just the outline. Keep the title visible at all times.
                let outline = if moving || editor.title_hint_is_bright(now) {
                    active_style.add_modifier(Modifier::BOLD)
                } else {
                    handle_style
                };
                let label_style = if moving { active_style } else { Style::default().fg(palette.title_fg) };
                let title = Line::from(vec![
                    Span::styled("[ ", outline),
                    Span::styled(label, label_style),
                    Span::styled(" ]", outline),
                ]);
                let width = title.width() as u16;
                if area.width.saturating_sub(2) >= width {
                    f.render_widget(Paragraph::new(title), Rect::new(area.x + 1, area.y, width, 1));
                }
            }
        }
        if let Some(close) = view.close_area(panel) {
            let hovered = editor.pointer.is_some_and(|(column, row)| rect_contains(close, column, row));
            let style = if hovered { active_style } else { handle_style };
            f.render_widget(Paragraph::new(Line::styled("[×]", style)), close);
        }
    }
    let idle_divider = Style::default().fg(palette.border_fg);
    let divider_style = |area: Rect, being_resized: bool| {
        if being_resized
            || (editor.drag.is_none()
                && editor.pointer.is_some_and(|(column, row)| rect_contains(area, column, row)))
        {
            active_style
        } else {
            idle_divider
        }
    };
    if let Some(attached) = &view.attached_divider {
        let resizing = matches!(editor.drag, Some(DashboardDrag::ResizeAttachedMascot { .. }));
        f.buffer_mut().set_style(attached.area, divider_style(attached.area, resizing));
    }
    if let Some(classic) = &view.classic {
        let resizing = matches!(editor.drag, Some(DashboardDrag::ResizeClassic { .. }));
        f.buffer_mut().set_style(classic.divider, divider_style(classic.divider, resizing));
    }
    for divider in &geometry.dividers {
        let area = divider.area;
        let resizing = matches!(&editor.drag, Some(DashboardDrag::Resize { divider: held, .. })
            if held.same_split(divider));
        let style = divider_style(area, resizing);
        let symbol = match divider.axis {
            SplitAxis::Horizontal => "│",
            SplitAxis::Vertical => "─",
        };
        for row in area.y..area.bottom() {
            for column in area.x..area.right() {
                if let Some(cell) = f.buffer_mut().cell_mut((column, row)) {
                    cell.set_symbol(symbol).set_style(style);
                }
            }
        }
    }
    if let Some((panel, side)) = target
        && let Some(area) = geometry.panel(panel)
    {
        let highlight = match side {
            Dock::Center | Dock::Top => Rect { height: 1, ..area },
            Dock::Bottom => Rect { y: area.bottom() - 1, height: 1, ..area },
            Dock::Left => Rect { width: 1, ..area },
            Dock::Right => Rect { x: area.right() - 1, width: 1, ..area },
        };
        f.buffer_mut().set_style(highlight, active_style);
    }
}

fn draw_restore_dashboard_panel_menu(f: &mut Frame, editor: &DashboardEditor, language: UiLanguage) {
    let panels = editor.hidden_panels();
    if !editor.add_panel_menu || panels.is_empty() {
        return;
    }
    let palette = TUI_PALETTE;
    let area = centered_rect(44, panels.len() as u16 + 4, f.area());
    let block = Block::bordered()
        .title(language.text(" Add panel ", " 加回面板 "))
        .border_type(palette.border_type)
        .border_style(Style::default().fg(palette.info_fg));
    let key = Style::default().fg(palette.key_fg).add_modifier(Modifier::BOLD);
    let mut options = panels.into_iter().enumerate().map(|(index, panel)| {
        Line::from(vec![
            Span::raw(" "),
            Span::styled(format!("[{}] ", index + 1), key),
            Span::raw(dashboard_panel_label(panel, language)),
        ])
    }).collect::<Vec<_>>();
    options.push(Line::from(""));
    options.push(Line::from(vec![
        Span::raw(" "),
        Span::styled("[Esc] ", key),
        Span::raw(language.text("Back", "返回")),
    ]));
    f.render_widget(Clear, area);
    f.render_widget(Paragraph::new(options).block(block), area);
}

// ── Phase 2: Main TUI ──────────────────────────────────────

async fn run_tui(
    terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>,
    state: SharedState,
    _devtools: Option<Arc<Mutex<DevtoolsBridge>>>,
    mut ui_events: UnboundedReceiver<ServerUiEvent>,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut log_scroll: usize = 0;
    let mut log_follow_tail = true;
    let mut selection = Selection::new();
    // (message, position (col, row), created_at)
    let mut toast: Option<(&str, (u16, u16), Instant)> = None;
    #[allow(unused_assignments)]
    let mut screen_lines: Vec<String> = vec![];
    let mut last_animation_snapshot = String::new();
    #[allow(unused_assignments)]
    let mut last_mcp_url: Option<String> = None;
    let mut mcp_url_revealed_until: Option<Instant> = None;
    let mut mcp_reveal_button_hovered = false;
    let mut log_secret_revealed_until: HashMap<u64, Instant> = HashMap::new();
    let mut usage_animation = UsageAnimationState::default();
    let mut pending_workspace_selection: Option<workspace_router::PendingSessionSelection> = None;
    let mut workspace_selection_index = 0usize;
    let mut last_workspace_selection_poll = Instant::now() - WORKSPACE_SELECTION_POLL_INTERVAL;
    let mut saved_dashboard_layout = load_app_config().ok().and_then(|config| config.dashboard_layout);
    // A saved docked layout already means the user has used a title handle.
    let mut title_drag_seen = matches!(saved_dashboard_layout, Some(DashboardPreference::Tiled(_)));
    let mut dashboard_editor: Option<DashboardEditor> = None;
    let mut dashboard_view = DashboardView::default();

    loop {
        {
            let mut app = state.lock().await;
            drain_server_ui_events(&mut app, &mut ui_events);
            app.prune_closed_flows();
        }
        if last_workspace_selection_poll.elapsed() >= WORKSPACE_SELECTION_POLL_INTERVAL {
            if let Ok(Ok(pending)) =
                tokio::task::spawn_blocking(workspace_router::pending_session_selection).await
            {
                let changed = pending_workspace_selection
                    .as_ref()
                    .map(|current| current.session_id.as_str())
                    != pending.as_ref().map(|current| current.session_id.as_str());
                if changed {
                    workspace_selection_index = 0;
                    if pending.is_some()
                        && let Some(editor) = dashboard_editor.as_mut()
                    {
                        editor.cancel_drag();
                    }
                }
                if let Some(selection) = pending.as_ref() {
                    workspace_selection_index =
                        workspace_selection_index.min(selection.workspaces.len().saturating_sub(1));
                }
                pending_workspace_selection = pending;
            }
            last_workspace_selection_poll = Instant::now();
        }
        let last_log_view = {
            let reveal_remaining = mcp_url_revealed_until
                .and_then(|deadline| deadline.checked_duration_since(Instant::now()));
            if mcp_url_revealed_until.is_some() && reveal_remaining.is_none() {
                mcp_url_revealed_until = None;
            }
            let now = Instant::now();
            log_secret_revealed_until
                .retain(|_, deadline| deadline.checked_duration_since(now).is_some());
            let app = state.lock().await;
            last_mcp_url = app.public_mcp_url();
            let toast_ref = toast
                .as_ref()
                .filter(|(_, _, t)| t.elapsed().as_secs() < 2)
                .map(|(m, pos, _)| (*m, *pos));
            let mut new_lines: Vec<String> = Vec::new();
            let mut latest_log_view: Option<LogView> = None;
            terminal.draw(|f| {
                draw_ui(
                    f,
                    &app,
                    log_scroll,
                    log_follow_tail,
                    &mut latest_log_view,
                    toast_ref,
                    reveal_remaining,
                    mcp_reveal_button_hovered,
                    &log_secret_revealed_until,
                    &mut usage_animation,
                    Some(DashboardPresentation {
                        saved: saved_dashboard_layout.as_ref(),
                        editor: dashboard_editor.as_ref(),
                        view: &mut dashboard_view,
                    }),
                );
                if let Some(pending) = pending_workspace_selection.as_ref() {
                    draw_workspace_selection_modal(f, &app, pending, workspace_selection_index);
                }

                if let Some(((c0, r0), (c1, r1))) = selection.range() {
                    let palette = TUI_PALETTE;
                    let area = f.area();
                    for row in r0..=r1 {
                        if row >= area.height {
                            break;
                        }
                        let cs = if row == r0 { c0 } else { 0 };
                        let ce = if row == r1 {
                            c1
                        } else {
                            area.width.saturating_sub(1)
                        };
                        for col in cs..=ce {
                            if col >= area.width {
                                break;
                            }
                            if let Some(cell) = f.buffer_mut().cell_mut((col, row)) {
                                cell.set_style(
                                    Style::default()
                                        .bg(palette.selection_bg)
                                        .fg(palette.selection_fg),
                                );
                            }
                        }
                    }
                }

                let area = f.area();
                let buf = f.buffer_mut();
                for row in 0..area.height {
                    let mut line = String::new();
                    for col in 0..area.width {
                        line.push_str(buf[(col, row)].symbol());
                    }
                    new_lines.push(line);
                }
            })?;
            screen_lines = new_lines;
            latest_log_view
        };
        let (last_log_max_scroll, last_log_effective_scroll) = last_log_view.as_ref()
            .map_or((0, 0), |view| (view.max_scroll, view.effective_scroll));
        if last_log_view.is_some() && !log_follow_tail {
            log_scroll = log_scroll.min(last_log_max_scroll);
        }

        let snapshots = {
            let app = state.lock().await;
            build_animation_snapshot(&app)
        };
        if !snapshots.is_empty() {
            let snapshot_joined = snapshots.join("\n");
            if snapshot_joined != last_animation_snapshot {
                last_animation_snapshot = snapshot_joined;
            }
        }

        if let Some((_, _, t)) = &toast {
            if t.elapsed().as_secs() >= 2 {
                toast = None;
            }
        }

        if event::poll(UI_POLL_INTERVAL)? {
            let current_ui_language = { state.lock().await.ui_language };
            match event::read()? {
                Event::Key(key) => {
                    if key.kind != KeyEventKind::Press {
                        continue;
                    }
                    if let Some(pending) = pending_workspace_selection.clone() {
                        match key.code {
                            KeyCode::Up => {
                                workspace_selection_index =
                                    workspace_selection_index.saturating_sub(1);
                            }
                            KeyCode::Down => {
                                workspace_selection_index = (workspace_selection_index + 1)
                                    .min(pending.workspaces.len().saturating_sub(1));
                            }
                            KeyCode::Enter => {
                                if let Some(workspace) =
                                    pending.workspaces.get(workspace_selection_index).cloned()
                                {
                                    let session_id = pending.session_id.clone();
                                    let selected_workspace = workspace.clone();
                                    let result = tokio::task::spawn_blocking(move || {
                                        workspace_router::bind_pending_session(
                                            &session_id,
                                            pending.generation,
                                            &selected_workspace,
                                        )
                                    })
                                    .await;
                                    match result {
                                        Ok(Ok(registration)) => {
                                            pending_workspace_selection = None;
                                            workspace_selection_index = 0;
                                            state.lock().await.log(
                                                "INFO",
                                                format!(
                                                    "Bound ChatGPT session to workspace {}",
                                                    registration.workspace
                                                ),
                                            );
                                            toast = Some((
                                                current_ui_language
                                                    .text("Workspace selected", "已選擇 Workspace"),
                                                (2, 2),
                                                Instant::now(),
                                            ));
                                        }
                                        Ok(Err(error)) => {
                                            state.lock().await.log(
                                                "ERROR",
                                                format!(
                                                    "Failed to bind ChatGPT session to workspace: {error}"
                                                ),
                                            );
                                            toast = Some((
                                                current_ui_language.text(
                                                    "Workspace selection failed",
                                                    "Workspace 選擇失敗",
                                                ),
                                                (2, 2),
                                                Instant::now(),
                                            ));
                                        }
                                        Err(error) => {
                                            state.lock().await.log(
                                                "ERROR",
                                                format!("Workspace selection task failed: {error}"),
                                            );
                                        }
                                    }
                                }
                            }
                            KeyCode::Char('q') => break,
                            _ => {}
                        }
                        continue;
                    }
                    selection.clear();
                    if let Some(editor) = dashboard_editor.as_mut() {
                        if editor.add_panel_menu {
                            match key.code {
                                KeyCode::Esc | KeyCode::Char('a' | 'A') => editor.add_panel_menu = false,
                                KeyCode::Char(key @ '1'..='4') => {
                                    if let Some(panel) = editor.hidden_panels().get((key as usize) - ('1' as usize)).copied() {
                                        if editor.restore_panel(&dashboard_view, panel) {
                                            editor.add_panel_menu = false;
                                        } else {
                                            toast = Some((
                                                current_ui_language.text(
                                                    "Enlarge the terminal to add this panel",
                                                    "請放大終端視窗再加回這個面板",
                                                ),
                                                (2, 2),
                                                Instant::now(),
                                            ));
                                        }
                                    }
                                }
                                _ => {}
                            }
                            continue;
                        }
                        match key.code {
                            KeyCode::Esc => dashboard_editor = None,
                            KeyCode::Char('a' | 'A') if !editor.hidden_panels().is_empty() => {
                                editor.cancel_drag();
                                editor.add_panel_menu = true;
                            }
                            KeyCode::Char('r' | 'R') => {
                                editor.cancel_drag();
                                editor.draft = None;
                            }
                            KeyCode::Char('l' | 'L') => {
                                let draft = editor.draft.clone();
                                if draft == saved_dashboard_layout {
                                    dashboard_editor = None;
                                    continue;
                                }
                                let for_disk = draft.clone();
                                let result = tokio::task::spawn_blocking(move || save_dashboard_layout(for_disk))
                                    .await
                                    .unwrap_or_else(|error| Err(std::io::Error::other(error)));
                                let message = match result {
                                    Ok(_) => {
                                        saved_dashboard_layout = draft;
                                        dashboard_editor = None;
                                        current_ui_language.text("Layout saved", "版面已儲存")
                                    }
                                    Err(error) => {
                                        state.lock().await.log(
                                            "ERROR",
                                            format!("Failed to save dashboard layout: {error}"),
                                        );
                                        current_ui_language.text("Could not save layout", "無法儲存版面")
                                    }
                                };
                                toast = Some((message, (2, 2), Instant::now()));
                            }
                            _ => {}
                        }
                        continue;
                    }
                    match key.code {
                        KeyCode::Char('q') => break,
                        KeyCode::Char('l' | 'L') if dashboard_view.available => {
                            dashboard_editor = Some(DashboardEditor {
                                draft: saved_dashboard_layout.clone(),
                                title_hint_started_at: (!title_drag_seen).then(Instant::now),
                                ..DashboardEditor::default()
                            });
                            mcp_reveal_button_hovered = false;
                        }
                        KeyCode::Char('e') => {
                            let export_result = {
                                let app = state.lock().await;
                                export_logs(&app.logs)
                            };
                            let mut app = state.lock().await;
                            match export_result {
                                Ok(path) => {
                                    app.log(
                                        "INFO",
                                        format!("Exported logs to {}", path.to_string_lossy()),
                                    );
                                    toast = Some((
                                        current_ui_language.text("Logs exported", "紀錄已匯出"),
                                        (2, 2),
                                        Instant::now(),
                                    ));
                                }
                                Err(error) => {
                                    app.log("ERROR", format!("Failed to export logs: {error}"));
                                    toast = Some((
                                        current_ui_language
                                            .text("Log export failed", "紀錄匯出失敗"),
                                        (2, 2),
                                        Instant::now(),
                                    ));
                                }
                            }
                        }
                        KeyCode::Up => {
                            if log_follow_tail {
                                log_follow_tail = false;
                                log_scroll = last_log_effective_scroll.saturating_sub(1);
                            } else {
                                log_scroll = log_scroll.saturating_sub(1);
                            }
                        }
                        KeyCode::Down => {
                            if !log_follow_tail {
                                log_scroll = (log_scroll + 1).min(last_log_max_scroll);
                                if log_scroll >= last_log_max_scroll {
                                    log_follow_tail = true;
                                }
                            }
                        }
                        KeyCode::End => {
                            log_follow_tail = true;
                            log_scroll = last_log_max_scroll;
                        }
                        _ => {}
                    }
                }
                Event::Mouse(_) if pending_workspace_selection.is_some() => continue,
                Event::Mouse(mouse) if dashboard_editor.is_some() => {
                    if let Some(editor) = dashboard_editor.as_mut() {
                        title_drag_seen |= editor.mouse(&dashboard_view, mouse);
                    }
                }
                Event::Resize(_, _) => {
                    if let Some(editor) = dashboard_editor.as_mut() {
                        editor.cancel_drag();
                    }
                }
                Event::Mouse(mouse) => match mouse.kind {
                    MouseEventKind::Down(MouseButton::Left) => {
                        selection.start = Some((mouse.column, mouse.row));
                        selection.end = Some((mouse.column, mouse.row));
                        selection.dragging = true;
                    }
                    MouseEventKind::Drag(MouseButton::Left) => {
                        if selection.dragging {
                            selection.end = Some((mouse.column, mouse.row));
                        }
                    }
                    MouseEventKind::Up(MouseButton::Left) => {
                        if selection.dragging {
                            selection.end = Some((mouse.column, mouse.row));
                            selection.dragging = false;
                            if let Some((start, end)) = selection.range() {
                                if start != end {
                                    let text = extract_from_screen(&screen_lines, start, end);
                                    if !text.is_empty() {
                                        let message = if clipboard_copy(&text) {
                                            current_ui_language.text("Copied!", "已複製！")
                                        } else {
                                            current_ui_language.text("Copy failed", "複製失敗")
                                        };
                                        toast = Some((
                                            message,
                                            (mouse.column, mouse.row),
                                            Instant::now(),
                                        ));
                                    }
                                } else {
                                    let row = start.1 as usize;
                                    if row < screen_lines.len() {
                                        let status = dashboard_view.status;
                                        let line = if rect_contains(status, mouse.column, mouse.row) {
                                            extract_from_screen(
                                                &screen_lines,
                                                (status.x, mouse.row),
                                                (status.right().saturating_sub(1), mouse.row),
                                            )
                                        } else {
                                            String::new()
                                        };
                                        let clicked_log = last_log_view.as_ref().and_then(|view| {
                                            view.log_id_at(mouse.column, mouse.row)
                                        });
                                        let clicked_log = if let Some(log_id) = clicked_log {
                                            let app = state.lock().await;
                                            app.logs
                                                .iter()
                                                .find(|entry| entry.id == log_id)
                                                .map(|entry| (entry.id, entry.message.clone()))
                                        } else {
                                            None
                                        };
                                        let copy_value = if let Some((log_id, message)) =
                                            clicked_log.as_ref().filter(|(_, message)| {
                                                is_secret_log_message(message)
                                            }) {
                                            let revealed = log_secret_revealed_until
                                                .get(log_id)
                                                .and_then(|deadline| {
                                                    deadline.checked_duration_since(Instant::now())
                                                })
                                                .is_some();
                                            if revealed {
                                                secret_log_copy_value(message)
                                            } else {
                                                let now = Instant::now();
                                                log_secret_revealed_until
                                                    .insert(*log_id, now + MCP_URL_REVEAL_DURATION);
                                                let reveal_message = if message
                                                    .starts_with("Auto-saved ngrok static domain: ")
                                                {
                                                    current_ui_language.text(
                                                        "Domain revealed for 10s",
                                                        "網域顯示 10 秒",
                                                    )
                                                } else if post_mcp_path(message).is_some() {
                                                    current_ui_language.text(
                                                        "MCP path revealed for 10s",
                                                        "MCP 路徑顯示 10 秒",
                                                    )
                                                } else {
                                                    current_ui_language.text(
                                                        "URL revealed for 10s",
                                                        "URL 顯示 10 秒",
                                                    )
                                                };
                                                toast = Some((
                                                    reveal_message,
                                                    (mouse.column, mouse.row),
                                                    now,
                                                ));
                                                None
                                            }
                                        } else if line.contains("chatgpt.com/apps") {
                                            Some(CHATGPT_CONNECTOR_SETTINGS_URL.to_string())
                                        } else if let Some(ref url) = last_mcp_url {
                                            let prefix = &url[..url.len().min(30)];
                                            if line.contains("MCP Server URL")
                                                || line.contains("MCP 伺服器 URL")
                                                || line.contains(prefix)
                                            {
                                                let revealed = mcp_url_revealed_until
                                                    .and_then(|deadline| {
                                                        deadline
                                                            .checked_duration_since(Instant::now())
                                                    })
                                                    .is_some();
                                                if revealed {
                                                    Some(url.clone())
                                                } else {
                                                    let now = Instant::now();
                                                    mcp_url_revealed_until =
                                                        Some(now + MCP_URL_REVEAL_DURATION);
                                                    toast = Some((
                                                        current_ui_language.text(
                                                            "URL revealed for 10s",
                                                            "URL 顯示 10 秒",
                                                        ),
                                                        (mouse.column, mouse.row),
                                                        now,
                                                    ));
                                                    None
                                                }
                                            } else {
                                                None
                                            }
                                        } else {
                                            None
                                        }
                                        .or_else(|| {
                                            if line.contains("\u{2502}") {
                                                if line.contains("Name") || line.contains("名稱")
                                                {
                                                    Some("CatDesk".to_string())
                                                } else if line.contains("Authentication")
                                                    || line.contains("驗證方式")
                                                {
                                                    Some("None".to_string())
                                                } else {
                                                    None
                                                }
                                            } else {
                                                None
                                            }
                                        });
                                        if let Some(text) = copy_value {
                                            let message = if clipboard_copy(&text) {
                                                current_ui_language.text("Copied!", "已複製！")
                                            } else {
                                                current_ui_language.text("Copy failed", "複製失敗")
                                            };
                                            toast = Some((
                                                message,
                                                (mouse.column, mouse.row),
                                                Instant::now(),
                                            ));
                                        }
                                    }
                                }
                            }
                        }
                    }
                    MouseEventKind::Moved => {
                        mcp_reveal_button_hovered =
                            rect_contains(dashboard_view.status, mouse.column, mouse.row)
                                && reveal_button_hovered(
                                    &screen_lines,
                                    mouse.column,
                                    mouse.row,
                                    current_ui_language,
                                );
                    }
                    MouseEventKind::ScrollUp => {
                        if log_follow_tail {
                            log_follow_tail = false;
                            log_scroll = last_log_effective_scroll.saturating_sub(1);
                        } else {
                            log_scroll = log_scroll.saturating_sub(1);
                        }
                    }
                    MouseEventKind::ScrollDown => {
                        if !log_follow_tail {
                            log_scroll = (log_scroll + 1).min(last_log_max_scroll);
                            if log_scroll >= last_log_max_scroll {
                                log_follow_tail = true;
                            }
                        }
                    }
                    _ => {}
                },
                _ => {}
            }
        }
    }

    Ok(())
}

// ── Draw main UI ────────────────────────────────────────────

const STATUS_CHOICE_GAP: &str = "  ";

fn status_choices_width<T>(choices: &[(T, &str)]) -> usize {
    choices
        .iter()
        .map(|(_, label)| terminal_cell_width(label))
        .sum::<usize>()
        + STATUS_CHOICE_GAP.len() * choices.len().saturating_sub(1)
}

fn status_choices_line<T: PartialEq>(
    label: Span<'static>,
    choices: impl IntoIterator<Item = (T, &'static str)>,
    selected: T,
    palette: &Palette,
) -> Line<'static> {
    let active = Style::default().fg(palette.primary_fg);
    let inactive = Style::default().fg(palette.muted_fg);
    let mut spans = vec![label];
    for (index, (choice, label)) in choices.into_iter().enumerate() {
        if index > 0 {
            spans.push(Span::raw(STATUS_CHOICE_GAP));
        }
        spans.push(Span::styled(
            label,
            if choice == selected { active } else { inactive },
        ));
    }
    Line::from(spans)
}

fn status_browsers_line(
    app: &AppState,
    palette: &Palette,
    status_width: usize,
    label_style: Style,
) -> Line<'static> {
    let label = app.ui_language.text("Browsers", "瀏覽器");
    let selected = app.selected_browser.as_ref();
    let selected_text = selected.map_or_else(
        || "--".to_owned(),
        |browser| {
            // The bridge connects by URL only for an active port target.
            if browser.remote_debug_active
                && let Some(target) = browser.remote_debug_target.as_deref().filter(|target| *target != "pipe")
            {
                format!("{} ({target})", browser.name)
            } else {
                browser.name.clone()
            }
        },
    );
    let others: Vec<_> = app
        .detected_browsers
        .iter()
        .filter(|browser| selected.is_none_or(|selected| browser.name != selected.name))
        .collect();
    let gap = terminal_cell_width(STATUS_CHOICE_GAP);
    let others_width: usize = others
        .iter()
        .map(|browser| gap + terminal_cell_width(&browser.name))
        .sum();
    // Keep the status dot readable against the subdued terminal palette.
    let (dot, dot_color) = if app.devtools_running {
        ("●", Color::Rgb(115, 165, 135))
    } else if app.mode.browser_enabled() {
        ("○", Color::Rgb(188, 141, 94))
    } else {
        ("○", palette.muted_fg)
    };
    let dot_width = terminal_cell_width(dot) + 1;
    let selected_width = terminal_cell_width(&selected_text);
    let label_width = if STATUS_LABEL_WIDTH + 3 + dot_width + selected_width + others_width <= status_width {
        STATUS_LABEL_WIDTH
    } else {
        terminal_cell_width(label)
    };
    let value_width = status_width.saturating_sub(label_width + 3 + dot_width);
    let selected_text = trim_line(&selected_text, value_width);
    let mut remaining = value_width.saturating_sub(terminal_cell_width(&selected_text));
    let muted = Style::default().fg(palette.muted_fg);
    let mut spans = vec![
        Span::styled(format!("  {} ", pad_right_to_cell_width(label, label_width)), label_style),
        Span::styled(dot, Style::default().fg(dot_color)),
        Span::raw(" "),
        Span::styled(
            selected_text,
            if selected.is_some() { Style::default().fg(palette.primary_fg) } else { muted },
        ),
    ];

    let summarize = others_width > remaining;
    for (index, browser) in others.iter().enumerate() {
        let tail = others.len() - index - 1;
        let suffix_width = if summarize && tail > 0 { format!(" +{tail}").len() } else { 0 };
        let name_width = gap + terminal_cell_width(&browser.name);
        if name_width + suffix_width > remaining {
            let note = format!(" +{}", tail + 1);
            if note.len() <= remaining {
                spans.push(Span::styled(note, muted));
            }
            break;
        }
        spans.extend([
            Span::raw(STATUS_CHOICE_GAP),
            Span::styled(
                browser.name.clone(),
                if browser.mcp_supported { muted } else { muted.add_modifier(Modifier::DIM) },
            ),
        ]);
        remaining -= name_width;
    }
    Line::from(spans)
}

fn dashboard_link_label(
    name: &'static str,
    short: &'static str,
    status: Option<bool>,
    cells: usize,
    palette: &Palette,
) -> Span<'static> {
    let label = if terminal_cell_width(name) + 2 <= cells {
        name
    } else if terminal_cell_width(short) < cells {
        short
    } else {
        ""
    };
    let label_width = terminal_cell_width(label);
    let before = (cells - label_width).div_ceil(2);
    let fg = match status {
        Some(true) => palette.success_fg,
        Some(false) => palette.danger_fg,
        None => palette.muted_fg,
    };
    Span::styled(
        format!("{}{label}{}", " ".repeat(before), " ".repeat(cells - label_width - before)),
        Style::default().fg(fg).add_modifier(Modifier::DIM),
    )
}

fn dashboard_glow_style(color: Color) -> Style {
    let Color::Rgb(r, g, b) = color else {
        unreachable!("dashboard rails use RGB colors");
    };
    // Mix with white so the sweep lifts the rail's brightness without changing its hue.
    let brighten = |channel: u8| {
        let channel = u16::from(channel);
        (channel + (255 - channel) * 46 / 100) as u8
    };
    Style::default()
        .fg(Color::Rgb(brighten(r), brighten(g), brighten(b)))
        .add_modifier(Modifier::BOLD)
}

fn dashboard_active_cells(
    motion: Option<DashboardMotion>,
    links: usize,
    start: usize,
    cells: usize,
) -> usize {
    motion.map_or(0, |motion| {
        let count = (motion.lit * links).div_ceil(FLOW_ROW_CELLS).min(links);
        match motion.direction {
            FlowDirection::Forward => count.saturating_sub(start).min(cells),
            FlowDirection::Backward => (start + cells).saturating_sub((links - count).max(start)),
        }
    })
}

fn dashboard_link_stroke(
    motion: Option<DashboardMotion>,
    links: usize,
    start: usize,
    cells: usize,
    stroke: &str,
    idle: Style,
    active: Style,
) -> [Span<'static>; 2] {
    let count = dashboard_active_cells(motion, links, start, cells);
    let plain = Span::styled(stroke.repeat(cells - count), idle);
    let glow = Span::styled(stroke.repeat(count), active);
    if motion.is_some_and(|motion| motion.direction == FlowDirection::Backward) {
        [plain, glow]
    } else {
        [glow, plain]
    }
}

fn dashboard_session_color(key: workspace_router::DashboardSessionKey) -> Color {
    // Compute a muted RGB color from the full ID digest alone. Other sessions
    // joining, leaving or moving between workspaces cannot change this color.
    let hue = u16::from_be_bytes([key[0], key[1]]) % (6 * 256);
    let low = 83 + key[2] % 19;
    let chroma = 30 + key[3] % 20;
    let high = low + chroma;
    let step = ((hue % 256) * u16::from(chroma) / 255) as u8;
    match hue / 256 {
        0 => Color::Rgb(high, low + step, low),
        1 => Color::Rgb(high - step, high, low),
        2 => Color::Rgb(low, high, low + step),
        3 => Color::Rgb(low, high - step, high),
        4 => Color::Rgb(low + step, low, high),
        _ => Color::Rgb(high, low, high - step),
    }
}

struct DashboardTopology {
    lines: Vec<Line<'static>>,
    center_x: usize,
}

impl DashboardTopology {
    fn visible_columns(&self, width: usize) -> std::ops::Range<usize> {
        let mut left = width;
        let mut right = 0;
        for line in &self.lines {
            let mut column = 0;
            for span in &line.spans {
                let content = span.content.as_ref();
                let visible = content.trim_start();
                let start =
                    column + terminal_cell_width(&content[..content.len() - visible.len()]);
                let end = start + terminal_cell_width(visible.trim_end());
                if start < end && start < width {
                    left = left.min(start);
                    right = right.max(end.min(width));
                }
                column += span.width();
            }
        }
        left.min(right)..right
    }
}

fn dashboard_instruction_suffix(
    instruction: &workspace_router::DashboardInstruction,
    width: usize,
) -> Option<String> {
    const SEPARATOR: &str = " · ";
    let environment = instruction.environment.label();
    let environment_width = terminal_cell_width(" ()") + terminal_cell_width(environment);
    let model_room = width
        .checked_sub(environment_width)?
        .saturating_sub(terminal_cell_width(SEPARATOR));
    let model = &instruction.model_name;
    if model_room >= 8 || terminal_cell_width(model) <= model_room {
        let model = trim_line(model, model_room);
        Some(format!(" ({model}{SEPARATOR}{environment})"))
    } else {
        Some(format!(" ({environment})"))
    }
}

fn dashboard_routed_lanes(
    app: &AppState,
    palette: &Palette,
    area: Rect,
    dashboard: Option<&workspace_router::DashboardRouting>,
    motion: Option<DashboardMotion>,
) -> DashboardTopology {
    const SESSION_COLUMN: usize = 8;
    const CHATGPT_LABEL: &str = "ChatGPT";
    const MIN_SUFFIX_WIDTH: usize = " (Work)".len();
    const MAX_SUFFIX_WIDTH: usize = 26;
    const ROUTER_LABEL: &str = " Router ";
    const ROUTER_TOP: &str = "╭────────╮";
    const ROUTER_BOTTOM: &str = "╰────────╯";
    let width = usize::from(area.width);
    let indent = 1;
    let group_padding = 1;
    let workspace_gap = 2 * group_padding + 1;
    let session_gap = 2;
    let router_width = terminal_cell_width(ROUTER_TOP);
    let router_inner = router_width - 2;
    let fixed = indent + workspace_gap + router_width + session_gap;
    let label = |worker: &workspace_router::DashboardWorkspace| {
        worker
            .name
            .clone()
            .unwrap_or_else(|| app.ui_language.text("Workspace", "工作區").to_owned())
    };
    // This worker exists even before the first Router snapshot arrives.
    let local_worker = workspace_router::DashboardWorkspace {
        name: workspace_router::dashboard_workspace_name(&app.workspace_root),
        local: true,
        sessions: Vec::new(),
    };
    let observed = dashboard.map_or(&[][..], |snapshot| snapshot.workspaces.as_slice());
    let has_local = observed.iter().any(|worker| worker.local);
    let workers: Vec<_> = std::iter::once(&local_worker)
        .filter(|_| !has_local)
        .chain(observed.iter())
        .collect();
    let natural_left = workers
        .iter()
        .map(|worker| terminal_cell_width(&label(worker)))
        .max()
        .unwrap_or(0);
    let full_workspace = app.ui_language.text("Workspace", "工作區");
    let short_workspace = app.ui_language.text("WS", "工作區");
    let reserved_id_width = terminal_cell_width(CHATGPT_LABEL).max(SESSION_COLUMN);
    let natural_full_name_width = natural_left.max(terminal_cell_width(full_workspace));
    // Keep room for the environment when switching to the longer route labels.
    let (workspace_header, minimum_links, suffix_limit) = if width
        >= fixed + natural_full_name_width.min(10) + reserved_id_width + 14 + MIN_SUFFIX_WIDTH
    {
        (full_workspace, 14, MAX_SUFFIX_WIDTH)
    } else {
        (short_workspace, 6, MIN_SUFFIX_WIDTH)
    };
    // Reserve these cells before the instruction succeeds so the route never shifts.
    let workspace_header_width = terminal_cell_width(workspace_header);
    let min_name_width = natural_left.min(10).max(workspace_header_width);
    let suffix_space = width
        .saturating_sub(fixed + min_name_width + reserved_id_width + minimum_links)
        .min(suffix_limit);
    let suffix_space = if suffix_space >= MIN_SUFFIX_WIDTH {
        suffix_space
    } else {
        0
    };
    let name_width = natural_left
        .max(workspace_header_width)
        .min(width.saturating_sub(fixed + minimum_links + reserved_id_width + suffix_space));
    let workspace_header = trim_line(workspace_header, name_width);
    // Use the same span on both sides. Any spare column stays at the margin.
    let span = width
        .saturating_sub(fixed + name_width + reserved_id_width + suffix_space)
        .min(40)
        / 2;
    let rail_x = indent + name_width + workspace_gap;
    let router_x = rail_x + span;
    let id_x = router_x + router_width + span + session_gap;
    let id_room = width.saturating_sub(id_x);
    let muted = Style::default().fg(palette.muted_fg);
    let frame = Style::default().fg(palette.border_fg);
    let bright = Style::default().fg(palette.primary_fg);
    let pad = |cells: usize| Span::raw(" ".repeat(cells));
    let centered = |text: String, style: Style, column_width: usize| {
        let padding = column_width.saturating_sub(terminal_cell_width(&text));
        let before = padding / 2;
        [pad(before), Span::styled(text, style), pad(padding - before)]
    };

    // Keep the existing lane budget so the compact header frees a row
    // for the nearby request details instead of making the graph taller.
    let slots = usize::from(area.height.saturating_sub(9)).max(1);
    let mut lanes: Vec<_> = workers
        .iter()
        .enumerate()
        .flat_map(|(worker, workspace)| {
            let idle = std::iter::once((worker, None)).filter(move |_| workspace.sessions.is_empty());
            let bound = workspace.sessions.iter().filter_map(move |session| {
                (terminal_cell_width(&session.label) <= id_room).then_some((worker, Some(session)))
            });
            idle.chain(bound)
        })
        .take(slots)
        .collect();
    let total_sessions = dashboard
        .into_iter()
        .flat_map(workspace_router::DashboardRouting::sessions)
        .count();
    let total_idle = workers.iter().filter(|worker| worker.sessions.is_empty()).count();
    if lanes.len() == slots && lanes.len() < total_sessions + total_idle {
        lanes.pop();
    }
    let shown_sessions = lanes.iter().filter(|(_, session)| session.is_some()).count();
    let session_remaining = total_sessions - shown_sessions;
    let idle_remaining = total_idle - (lanes.len() - shown_sessions);
    // A collision-extended ID may widen the text column without moving the rail.
    let id_column_width = lanes
        .iter()
        .filter_map(|(_, session)| session.map(|session| terminal_cell_width(&session.label)))
        .max()
        .unwrap_or(0)
        .max(reserved_id_width)
        .min(id_room.max(terminal_cell_width(CHATGPT_LABEL)));
    let mut header = vec![pad(indent)];
    header.extend(centered(workspace_header, bright, name_width));
    header.extend([
        pad(workspace_gap),
        dashboard_link_label("MCP", "M", Some(app.server_running), span, palette),
        Span::styled(ROUTER_TOP, frame),
        dashboard_link_label(
            app.tunnel_provider.label(),
            app.tunnel_provider.short_label(),
            app.tunnel_status.and_then(TunnelStatus::link_status),
            span,
            palette,
        ),
        pad(session_gap),
    ]);
    header.extend(centered(CHATGPT_LABEL.to_owned(), bright, id_column_width));
    let title_row = lanes.len().saturating_sub(1) / 2;
    let mut lines = vec![Line::from(""), Line::from(header)];

    for (index, &(worker_index, session)) in lanes.iter().enumerate() {
        let same_above = index > 0 && lanes[index - 1].0 == worker_index;
        let same_below = lanes.get(index + 1).is_some_and(|next| next.0 == worker_index);
        let worker = workers[worker_index];
        let label_style = if worker.local { bright } else { muted };
        let name = if same_above {
            String::new()
        } else {
            trim_line(&label(worker), name_width)
        };
        // Keep the group mark beside the name without touching the session rail.
        let group_mark = if same_above || same_below { "│" } else { " " };
        let mut row = vec![pad(indent)];
        row.extend(centered(name, label_style, name_width));
        row.extend([
            pad(group_padding),
            Span::styled(group_mark, muted),
            pad(group_padding),
        ]);

        let rail_color = session.map_or(DASHBOARD_WAITING_RAIL_COLOR, |session| {
            dashboard_session_color(session.key)
        });
        let color = Style::default().fg(rail_color);
        let lit = dashboard_glow_style(rail_color);
        let activity = session.and_then(|session| motion.filter(|m| m.session == Some(session.key)));
        // Emphasize this workspace without changing the weight of the vertical frame.
        let (stroke, left_port, right_port) = if worker.local {
            ("━", "┥", "┝")
        } else {
            ("─", "┤", "├")
        };
        let route_cells = span * 2;
        row.extend(dashboard_link_stroke(activity, route_cells, 0, span, stroke, color, lit));
        row.push(Span::styled(left_port, frame));
        row.push(if index == title_row { Span::styled(ROUTER_LABEL, bright) } else { pad(router_inner) });
        if let Some(session) = session {
            row.push(Span::styled(right_port, frame));
            row.extend(dashboard_link_stroke(
                activity, route_cells, span, span, stroke, color, lit,
            ));
            row.push(pad(session_gap));
            let label_width = terminal_cell_width(&session.label);
            let before = (id_column_width - label_width) / 2;
            row.push(pad(before));
            row.push(Span::styled(session.label.clone(), bright));
            // Center the Session ID itself, not the ID and its annotation.
            let suffix_room = id_room.saturating_sub(before + label_width);
            if let Some(suffix) = session
                .instruction
                .as_ref()
                .and_then(|report| dashboard_instruction_suffix(report, suffix_room))
            {
                row.push(Span::styled(suffix, muted));
            }
        } else {
            row.push(Span::styled("│", frame));
        }
        lines.push(Line::from(row));
    }
    if lanes.is_empty() {
        lines.push(Line::from(vec![
            pad(router_x),
            Span::styled("│", frame),
            Span::styled(ROUTER_LABEL, bright),
            Span::styled("│", frame),
        ]));
    }
    lines.push(Line::from(vec![pad(router_x), Span::styled(ROUTER_BOTTOM, frame)]));
    if session_remaining > 0 || idle_remaining > 0 {
        let idle_note = if idle_remaining > 0 { format!("+{idle_remaining}") } else { String::new() };
        let workspace_note_width = name_width.max(terminal_cell_width(&idle_note));
        let mut row = vec![pad(indent)];
        row.extend(centered(idle_note, muted, name_width));
        if session_remaining > 0 {
            row.push(pad(id_x.saturating_sub(indent + workspace_note_width)));
            row.extend(centered(format!("+{session_remaining}"), muted, id_column_width));
        }
        lines.push(Line::from(row));
    }
    DashboardTopology {
        lines,
        center_x: router_x + router_width / 2,
    }
}

fn dashboard_topology_lines(
    app: &AppState,
    palette: &Palette,
    area: Rect,
    progress: Option<DashboardMotion>,
) -> DashboardTopology {
    if app.workspace_worker {
        return dashboard_routed_lanes(app, palette, area, app.dashboard_routing.as_ref(), progress);
    }

    // An explicit standalone port has no shared Router.
    let language = app.ui_language;
    let width = usize::from(area.width);
    let fixed_width = |remote: &str, indent, gap| indent + terminal_cell_width(remote) + 2 * gap;
    let full_local = language.text("Your computer", "你的電腦");
    let short_local = language.text("Computer", "電腦");
    let (local, remote, indent, gap, min_links) =
        if width >= fixed_width("ChatGPT Web", 2, 1) + 13 + terminal_cell_width(full_local).min(12) {
            (full_local, "ChatGPT Web", 2, 1, 13)
        } else if width >= fixed_width("Web", 2, 1) + 13 + terminal_cell_width(short_local).min(8) {
            (short_local, "Web", 2, 1, 13)
        } else {
            ("PC", "Web", 0, 0, 8)
        };
    let name_room = width.saturating_sub(fixed_width(remote, indent, gap) + min_links);
    let local = trim_line(local, name_room);
    let local_width = terminal_cell_width(&local);
    let span = width.saturating_sub(fixed_width(remote, indent, gap) + local_width).min(40) / 2;
    let links = span * 2;
    let normal = Style::default().fg(palette.primary_fg);
    let waiting = Style::default().fg(DASHBOARD_WAITING_RAIL_COLOR);
    let lit = dashboard_glow_style(DASHBOARD_WAITING_RAIL_COLOR);
    let pad = |cells| Span::raw(" ".repeat(cells));
    let mut axes = vec![pad(indent), Span::styled(local, normal), pad(gap)];
    axes.extend(dashboard_link_stroke(progress, links, 0, span, "─", waiting, lit));
    axes.extend(dashboard_link_stroke(progress, links, span, span, "─", waiting, lit));
    axes.extend([pad(gap), Span::styled(remote, normal)]);

    let header = vec![
        pad(indent + local_width + gap),
        dashboard_link_label("MCP", "M", Some(app.server_running), span, palette),
        dashboard_link_label(
            app.tunnel_provider.label(),
            app.tunnel_provider.short_label(),
            app.tunnel_status.and_then(TunnelStatus::link_status),
            span,
            palette,
        ),
    ];
    DashboardTopology {
        lines: vec![Line::from(""), Line::from(header), Line::from(axes)],
        center_x: indent + local_width + gap + span,
    }
}

fn draw_ui(
    f: &mut Frame,
    app: &AppState,
    log_scroll: usize,
    log_follow_tail: bool,
    log_view: &mut Option<LogView>,
    toast: Option<(&str, (u16, u16))>,
    mcp_url_reveal_remaining: Option<Duration>,
    mcp_reveal_button_hovered: bool,
    log_secret_revealed_until: &HashMap<u64, Instant>,
    usage_animation: &mut UsageAnimationState,
    presentation: Option<DashboardPresentation<'_>>,
) {
    let palette = TUI_PALETTE;
    let editor = presentation.as_ref().and_then(|presentation| presentation.editor);
    let saved_layout = presentation.as_ref().and_then(|presentation| presentation.saved);
    let ui_language = app.ui_language;
    let area = f.area();
    let now_millis = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();

    let has_url = app.public_url.is_some();
    let visible_flow_count = app
        .flows
        .iter()
        .filter(|flow| should_display_flow_row(flow, app.remote_connected))
        .count() as u16;
    let show_guide = should_show_connect_guide(app, now_millis);
    let bootstrap_status_flow = active_bootstrap_status_flow(app, now_millis);
    let show_dashboard = !show_guide && bootstrap_status_flow.is_none();
    let logs_min_height = if show_guide || show_dashboard { 3 } else { 5 };
    // Reserve the bottom first, so status, logs and animation cannot move it.
    let footer_height = if area.height >= 3 { 3 } else { area.height.min(1) };
    let body_height = area.height - footer_height;
    let max_status_height = body_height.saturating_sub(logs_min_height).max(17);
    // Keep the main panel deterministic: mascot size must not drive layout.
    let status_height_limit = STATUS_PANEL_HEIGHT + if show_dashboard { 4 } else { 0 };
    let default_status_height = status_height_limit.min(max_status_height).min(body_height);
    let body = Rect { height: body_height, ..area };
    let mut view = DashboardView::place(body, show_dashboard, saved_layout, editor);
    view.language = ui_language;
    let requested_layout = match editor {
        Some(editor) => editor.draft.as_ref(),
        None => saved_layout,
    };
    let active_preference = requested_layout.filter(|pref| {
        show_dashboard && (!matches!(pref, DashboardPreference::Tiled(_)) || view.tiled.is_some())
    });
    let status_height = view.classic_height.unwrap_or(default_status_height);
    let status_area = if view.tiled.is_some() {
        view.panel(Panel::Status).unwrap_or_default()
    } else {
        Rect::new(area.x, area.y, area.width, status_height)
    };
    let logs_area = if view.tiled.is_some() {
        view.panel(Panel::Logs).unwrap_or_default()
    } else {
        Rect::new(area.x, area.y + status_height, area.width, body_height - status_height)
    };
    let footer_area = Rect::new(area.x, body.bottom(), area.width, footer_height);

    let detached_mascot = view.panel(Panel::Mascot);
    let show_attached_mascot = detached_mascot.is_none()
        && status_area.width >= 120
        && active_preference.is_none_or(DashboardPreference::allows_attached_mascot);
    let separate_mascot = show_attached_mascot && view.tiled.is_none();
    let mascot_columns = |container: Rect| {
        let width = active_preference.and_then(|pref| pref.attached_mascot_width(container.width))
            .unwrap_or(TUI_MASCOT_BLOCK_WIDTH);
        Layout::horizontal([Constraint::Min(0), Constraint::Length(width)]).split(container)
    };
    let status_columns = if separate_mascot {
        mascot_columns(status_area)
    } else {
        Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Min(0)])
            .split(status_area)
    };
    let status_title = if show_guide {
        ui_language.text(" What to do next? ", " 接下來怎麼做？ ")
    } else if bootstrap_status_flow.is_some() {
        ui_language.text(" MCP bootstrap ", " MCP 初始化 ")
    } else {
        ui_language.text(" Status ", " 狀態 ")
    };
    let status_block = Block::default()
        .title(status_title)
        .borders(Borders::ALL)
        .border_type(palette.border_type)
        .border_style(Style::default().fg(palette.border_fg));
    let status_outline = status_columns[0];
    let status_inner = status_block.inner(status_outline);
    let (status_slot, attached_mascot, attached_total_width) = if separate_mascot {
        (status_inner, Some(status_columns[1]), status_area.width)
    } else if show_attached_mascot {
        // In a tiled layout the title and full outside border belong to Status.
        let inside = mascot_columns(status_inner);
        (inside[0], Some(inside[1]), status_inner.width)
    } else {
        (status_inner, None, 0)
    };
    view.status = status_slot;
    let status_content = status_slot.inner(if view.tiled.is_some() {
        Margin { horizontal: 1, vertical: 0 }
    } else {
        Margin { horizontal: 2, vertical: 1 }
    });
    let router_area = view.panel(Panel::Router);
    let router_block = Block::default()
        .title(" Router ")
        .borders(Borders::ALL)
        .border_type(palette.border_type)
        .border_style(Style::default().fg(palette.border_fg));
    let router_content = router_area.map(|area| {
        router_block.inner(area).inner(Margin { horizontal: 1, vertical: 0 })
    });

    // ── Status ──
    let full_mcp_url = app.public_mcp_url();
    let mcp_url_is_revealed = full_mcp_url.is_some() && mcp_url_reveal_remaining.is_some();
    let mcp_url = match (&full_mcp_url, mcp_url_is_revealed) {
        (Some(url), true) => url.clone(),
        (Some(_), false) => MCP_URL_MASK.to_string(),
        (None, _) if app.tunnel_provider == TunnelProvider::Cloudflare => {
            match app.tunnel_status {
                Some(TunnelStatus::Starting) => ui_language.text("Connecting to Cloudflare…", "正在連線至 Cloudflare…"),
                Some(TunnelStatus::Stopped) => ui_language.text("Cloudflare unavailable (see Logs)", "Cloudflare 無法連線（詳見 Logs）"),
                _ => "--",
            }.to_string()
        }
        (None, _) if !app.local_only && app.tunnel_provider == TunnelProvider::Ngrok => {
            match app.tunnel_status {
                Some(TunnelStatus::Starting) => ui_language.text("Connecting to ngrok…", "正在連線至 ngrok…"),
                Some(TunnelStatus::Retrying) => ui_language.text("Retrying ngrok… (see Logs)", "正在重試 ngrok…（詳見 Logs）"),
                Some(TunnelStatus::Stopped) => ui_language.text("ngrok stopped (see Logs)", "ngrok 已停止（詳見 Logs）"),
                _ => "--",
            }.to_string()
        }
        (None, _) => "--".to_string(),
    };
    let mcp_url_security_status = mcp_url_reveal_remaining.map(|remaining| {
        let seconds = mcp_url_reveal_seconds(remaining);
        if ui_language.is_traditional_chinese() {
            format!("[ 已顯示 {:>2}秒 ]", seconds)
        } else {
            format!("[ EXPOSED {:>2}s ]", seconds)
        }
    });
    let flow_meta_style = Style::default()
        .fg(palette.info_fg)
        .add_modifier(Modifier::BOLD);
    let status_label_style = Style::default()
        .fg(palette.primary_fg)
        .add_modifier(Modifier::BOLD);
    let label_with_width = |label: &'static str, width| {
        Span::styled(
            format!("  {} ", pad_right_to_cell_width(label, width)),
            status_label_style,
        )
    };
    let status_label = |label| label_with_width(label, STATUS_LABEL_WIDTH);
    let mode_title = ui_language.text("Mode", "模式");
    let tool_mode_title = ui_language.text("Tool mode", "工具模式");
    let modes = startup_mode_labels(ui_language);
    let tool_modes = [ToolMode::MultiTools, ToolMode::ReadOnly]
        .map(|mode| (mode, mode.label_for(ui_language)));
    let status_width = usize::from(status_content.width);
    let mode_width = status_choices_width(&modes);
    let tool_mode_width = status_choices_width(&tool_modes);
    // Keep the two choice rows aligned; reclaim label padding before
    // shortening the mode names on a narrow terminal.
    let choice_label_width = if STATUS_LABEL_WIDTH + 3 + mode_width.max(tool_mode_width) <= status_width {
        STATUS_LABEL_WIDTH
    } else {
        terminal_cell_width(mode_title).max(terminal_cell_width(tool_mode_title))
    };
    let modes = if choice_label_width + 3 + mode_width <= status_width {
        modes
    } else {
        modes.map(|(mode, _)| (mode, mode.label_for(ui_language)))
    };
    let status_content_height = usize::from(status_content.height);
    let topology_content = router_content.unwrap_or(status_content);
    let topology_width = usize::from(topology_content.width);
    let flow_block_lines = 2;

    let all_time_usage = app.all_time_usage();
    let usage_widths = USAGE_VALUE_WIDTHS;
    let (session_usage_frame, all_time_usage_frame) =
        usage_animation.frames(&app.session_usage, &all_time_usage, Instant::now());
    let mut status_lines: Vec<Line> = vec![
        status_choices_line(
            label_with_width(mode_title, choice_label_width),
            modes,
            app.mode,
            &palette,
        ),
        status_choices_line(
            label_with_width(tool_mode_title, choice_label_width),
            tool_modes,
            app.tool_mode,
            &palette,
        ),
        status_browsers_line(app, &palette, status_width, status_label_style),
        {
            let mut spans = vec![
                status_label(ui_language.text("MCP Server URL", "MCP 伺服器 URL")),
                Span::styled(
                    &mcp_url,
                    Style::default().fg(if has_url {
                        if mcp_url_is_revealed {
                            palette.info_fg
                        } else {
                            palette.muted_fg
                        }
                    } else {
                        palette.muted_fg
                    }),
                ),
            ];
            if has_url {
                spans.push(Span::raw("  "));
                if mcp_url_reveal_remaining.is_none() {
                    spans.push(reveal_button_span(
                        ui_language.text("Click to reveal", "點擊顯示"),
                        &palette,
                        mcp_reveal_button_hovered,
                    ));
                } else {
                    let security_text = mcp_url_security_status.as_deref().unwrap_or_default();
                    let security_color = match mcp_url_reveal_remaining {
                        Some(remaining) if mcp_url_reveal_seconds(remaining) <= 3 => {
                            palette.danger_fg
                        }
                        Some(_) => palette.warning_fg,
                        None => palette.muted_fg,
                    };
                    spans.push(Span::styled(
                        security_text.to_string(),
                        Style::default()
                            .fg(security_color)
                            .add_modifier(Modifier::BOLD),
                    ));
                    if let Some(remaining) = mcp_url_reveal_remaining {
                        let (remaining_bar, elapsed_bar) = mcp_url_reveal_bar_segments(remaining);
                        spans.push(Span::raw("  "));
                        spans.push(Span::styled(
                            remaining_bar,
                            Style::default()
                                .fg(security_color)
                                .add_modifier(Modifier::BOLD),
                        ));
                        spans.push(Span::styled(
                            elapsed_bar,
                            Style::default().fg(palette.muted_fg),
                        ));
                    }
                }
            }
            Line::from(spans)
        },
    ];
    status_lines.push(Line::from(vec![
        status_label(ui_language.text("Workspace", "工作區")),
        Span::styled(
            &*app.workspace_root,
            Style::default().fg(palette.secondary_fg),
        ),
    ]));
    status_lines.extend([
        usage_line(
            &session_usage_frame,
            status_label(ui_language.text("Session", "本次工作階段")),
            &palette,
            &usage_widths,
            ui_language,
        ),
        usage_line(
            &all_time_usage_frame,
            status_label(ui_language.text("All-time", "累計")),
            &palette,
            &usage_widths,
            ui_language,
        ),
    ]);

    let mut bottom_topology = None;
    let mut detached_topology = None;
    let mut classic_router_offset = None;
    let mut classic_router_gap = false;
    let detail_layout = if show_dashboard && (view.tiled.is_none() || router_area.is_some()) {
        let progress = app.flows.iter().find_map(|flow| flow_topology_progress(flow, now_millis));
        // One row below the graph belongs to the current tool name.
        let topology_area = Rect {
            height: topology_content.height.saturating_sub(1),
            ..topology_content
        };
        let topology = dashboard_topology_lines(app, &palette, topology_area, progress);
        let detail_columns = app.workspace_worker.then(|| topology.visible_columns(topology_width));
        let DashboardTopology {
            lines: topology,
            center_x,
        } = topology;
        if router_area.is_some() {
            detached_topology = Some(topology);
        } else {
            classic_router_gap = topology.first().is_some_and(|line| line.width() == 0);
            if status_lines.len() + topology.len() < status_content_height
                && status_lines.iter().all(|line| line.width() <= status_width)
            {
                classic_router_offset = Some(status_lines.len() as u16);
                status_lines.extend(topology);
            } else {
                // Keep the graph and the tool name together below wrapping metadata.
                bottom_topology = Some(topology);
            }
        }
        Some((center_x, detail_columns))
    } else {
        None
    };

    let flow_room = if let Some(topology) = &detached_topology {
        usize::from(topology_content.height).saturating_sub(topology.len())
    } else {
        match &bottom_topology {
            Some(topology) => status_content_height.saturating_sub(topology.len()).min(1),
            None => status_content_height.saturating_sub(status_lines.len()),
        }
    };
    if let Some((center_x, columns)) = detail_layout.filter(|_| flow_room > 0) {
        let lines = detached_topology.as_mut().or(bottom_topology.as_mut()).unwrap_or(&mut status_lines);
        let call_line = |text: &str| {
            if let Some(columns) = &columns {
                dashboard_tool_line(text, flow_meta_style, center_x, columns)
            } else {
                let text = trim_line(text, FLOW_ROW_CELLS.min(topology_width));
                center_dashboard_detail(Line::styled(text, flow_meta_style), center_x, topology_width)
            }
        };
        let telemetry_line = |usage| {
            center_dashboard_detail(
                flow_telemetry_line(
                    usage,
                    app.request_count,
                    app.last_tool_call_ms,
                    now_millis,
                    &palette,
                ),
                center_x,
                topology_width,
            )
        };
        // Keep one tool name even when there's no room for its telemetry.
        let flow_gap = usize::from(flow_room > flow_block_lines);
        let has_telemetry = flow_room >= flow_block_lines;
        let visible_flow_slots = ((flow_room - flow_gap) / flow_block_lines).max(1);
        if flow_gap != 0 {
            lines.push(Line::from(""));
        }
        if visible_flow_count == 0 {
            let call_text = if app.remote_connected {
                ui_language.text("awaiting request", "等待請求")
            } else {
                ui_language.text("awaiting connection", "等待連線")
            };
            lines.push(call_line(call_text));
            if has_telemetry {
                lines.push(telemetry_line(None));
            }
        } else {
            for flow in app
                .flows
                .iter()
                .filter(|flow| should_display_flow_row(flow, app.remote_connected))
                .take(visible_flow_slots)
            {
                lines.push(call_line(&latest_flow_action(flow)));
                if has_telemetry {
                    lines.push(telemetry_line(flow.turn_usage.as_ref()));
                }
            }
        }
    }

    if let Some(flow) = bootstrap_status_flow {
        status_lines = flow_bootstrap_status_lines(app, flow, &palette, status_content, now_millis);
    }

    let guide_step_style = Style::default()
        .fg(palette.title_fg)
        .add_modifier(Modifier::BOLD);
    let guide_text_style = Style::default().fg(palette.primary_fg);
    let guide_detail_style = Style::default().fg(palette.secondary_fg);
    let guide_strong_style = Style::default()
        .fg(palette.primary_fg)
        .add_modifier(Modifier::BOLD);
    let guide_separator_style = Style::default().fg(palette.secondary_fg);
    let guide_copyable_style = Style::default()
        .fg(palette.primary_fg)
        .add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
    let guide_lines = if show_guide {
        if app.is_returning_user {
            vec![
                Line::from(vec![
                    Span::styled("  ✅ ", guide_step_style),
                    Span::styled(
                        ui_language.text(
                            "Connection URL is fixed and ready!",
                            "連線 URL 已固定並準備完成！",
                        ),
                        guide_strong_style,
                    ),
                ]),
                Line::from(""),
                Line::from(vec![
                    Span::styled(
                        ui_language.text("     You do ", "     你"),
                        guide_text_style,
                    ),
                    Span::styled(ui_language.text("NOT", "不需要"), guide_strong_style),
                    Span::styled(
                        ui_language.text(
                            " need to recreate the app in ChatGPT.",
                            "在 ChatGPT 裡重新建立 App。",
                        ),
                        guide_text_style,
                    ),
                ]),
                Line::from(""),
                Line::from(vec![Span::styled(
                    ui_language.text(
                        "     Simply go to your ChatGPT conversation and send a message.",
                        "     直接回到 ChatGPT 對話並傳送一則訊息即可。",
                    ),
                    guide_text_style,
                )]),
                Line::from(vec![Span::styled(
                    ui_language.text(
                        "     CatDesk will instantly connect and this screen will disappear.",
                        "     CatDesk 會立即連線，這個畫面也會自動消失。",
                    ),
                    guide_detail_style,
                )]),
            ]
        } else {
            vec![
                Line::from(vec![
                    Span::styled("  1. ", guide_step_style),
                    Span::styled(
                        ui_language.text("Open connector settings: ", "開啟 Connector 設定："),
                        guide_text_style,
                    ),
                    Span::styled(
                        ui_language.text("(click to copy)", "（點擊複製）"),
                        guide_detail_style,
                    ),
                ]),
                Line::from(vec![
                    Span::styled("     ", guide_text_style),
                    Span::styled(CHATGPT_CONNECTOR_SETTINGS_URL, guide_copyable_style),
                ]),
                Line::from(""),
                Line::from(vec![
                    Span::styled("  2. ", guide_step_style),
                    Span::styled(ui_language.text("Click ", "點擊 "), guide_text_style),
                    Span::styled("Create app", guide_strong_style),
                ]),
                Line::from(""),
                Line::from(vec![
                    Span::styled("  3. ", guide_step_style),
                    Span::styled(
                        ui_language.text("Fill in the form: ", "填寫表單："),
                        guide_text_style,
                    ),
                    Span::styled(
                        ui_language.text("(URL reveals before copy)", "（複製前會顯示 URL）"),
                        guide_detail_style,
                    ),
                ]),
                Line::from(vec![
                    Span::styled(
                        ui_language.text("     Name          ", "     名稱          "),
                        guide_detail_style,
                    ),
                    Span::styled(" │ ", guide_separator_style),
                    Span::styled("CatDesk", guide_copyable_style),
                ]),
                {
                    let mut spans = vec![
                        Span::styled(
                            ui_language.text("     MCP Server URL", "     MCP 伺服器 URL"),
                            guide_detail_style,
                        ),
                        Span::styled(" │ ", guide_separator_style),
                        Span::styled(
                            mcp_url.clone(),
                            if mcp_url_is_revealed {
                                guide_copyable_style
                            } else {
                                guide_detail_style
                            },
                        ),
                    ];
                    if has_url {
                        spans.push(Span::raw("  "));
                        if mcp_url_reveal_remaining.is_none() {
                            spans.push(reveal_button_span(
                                ui_language.text("Click to reveal", "點擊顯示"),
                                &palette,
                                mcp_reveal_button_hovered,
                            ));
                        } else {
                            let security_text =
                                mcp_url_security_status.as_deref().unwrap_or_default();
                            let security_color = match mcp_url_reveal_remaining {
                                Some(remaining) if mcp_url_reveal_seconds(remaining) <= 3 => {
                                    palette.danger_fg
                                }
                                Some(_) => palette.warning_fg,
                                None => palette.muted_fg,
                            };
                            spans.push(Span::styled(
                                security_text.to_string(),
                                Style::default()
                                    .fg(security_color)
                                    .add_modifier(Modifier::BOLD),
                            ));
                            if let Some(remaining) = mcp_url_reveal_remaining {
                                let (remaining_bar, elapsed_bar) =
                                    mcp_url_reveal_bar_segments(remaining);
                                spans.push(Span::raw("  "));
                                spans.push(Span::styled(
                                    remaining_bar,
                                    Style::default()
                                        .fg(security_color)
                                        .add_modifier(Modifier::BOLD),
                                ));
                                spans.push(Span::styled(
                                    elapsed_bar,
                                    Style::default().fg(palette.muted_fg),
                                ));
                            }
                        }
                    }
                    Line::from(spans)
                },
                Line::from(vec![
                    Span::styled(
                        ui_language.text("     Authentication", "     驗證方式"),
                        guide_detail_style,
                    ),
                    Span::styled(" │ ", guide_separator_style),
                    Span::styled("None", guide_copyable_style),
                ]),
                Line::from(""),
                Line::from(vec![
                    Span::styled("  4. ", guide_step_style),
                    Span::styled(ui_language.text("Click ", "點擊 "), guide_text_style),
                    Span::styled("I understand and want to continue", guide_strong_style),
                ]),
                Line::from(""),
                Line::from(vec![
                    Span::styled("  5. ", guide_step_style),
                    Span::styled(ui_language.text("Click ", "點擊 "), guide_text_style),
                    Span::styled("Create", guide_strong_style),
                ]),
            ]
        }
    } else {
        Vec::new()
    };
    if show_guide {
        status_lines = guide_lines;
    }

    f.render_widget(status_block, status_outline);
    if let Some(mascot_area) = detached_mascot.or(attached_mascot) {
        let mascot_block = Block::default()
            .title(" Binagotchy ")
            .borders(Borders::ALL)
            .border_type(palette.border_type)
            .border_style(Style::default().fg(palette.border_fg));
        let mascot_inner = mascot_block.inner(mascot_area);
        f.render_widget(mascot_block, mascot_area);
        let lines = render_tui_lines_fitting(
            app.mascot.current_tui_frame(now_millis),
            mascot_inner.width,
            mascot_inner.height,
        );
        let mascot = Paragraph::new(lines).alignment(Alignment::Center);
        f.render_widget(mascot, mascot_inner);
    }

    let metadata_height = status_content.height.saturating_sub(
        bottom_topology.as_ref().map_or(0, |lines| lines.len() as u16),
    );
    let metadata_area = Rect {
        height: metadata_height,
        ..status_content
    };
    let router_start = if classic_router_gap {
        if bottom_topology.is_some() {
            Some(metadata_area.bottom())
        } else {
            classic_router_offset.map(|offset| status_content.y + offset)
        }
    } else {
        None
    };
    view.set_classic_handles(status_outline, logs_area, router_start);
    if editor.is_some() && let Some(area) = attached_mascot {
        view.set_attached_mascot_handle(area, attached_total_width);
    }
    let status = Paragraph::new(status_lines).wrap(Wrap { trim: false });
    f.render_widget(status, metadata_area);
    if let Some(topology) = bottom_topology {
        let topology_area = Rect {
            y: metadata_area.bottom(),
            height: status_content.height - metadata_height,
            ..status_content
        };
        f.render_widget(Paragraph::new(topology), topology_area);
    }
    if let (Some(area), Some(content), Some(topology)) =
        (router_area, router_content, detached_topology)
    {
        f.render_widget(router_block, area);
        f.render_widget(Paragraph::new(topology), content);
    }

    // ── Logs ──
    if logs_area.width == 0 || logs_area.height == 0 {
        *log_view = None;
    } else {
        const LOG_PREFIX_WIDTH: usize = 16;
        let log_content_width = logs_area.width.saturating_sub(2) as usize;
        let message_width = log_content_width.saturating_sub(LOG_PREFIX_WIDTH).max(1);
        let mut log_rows: Vec<(u64, ListItem<'static>)> = Vec::new();
        for entry in &app.logs {
            let session_color = entry.dashboard_session.map(dashboard_session_color);
            let time_color = session_color.unwrap_or(palette.muted_fg);
            let level_color = session_color.unwrap_or(match entry.level {
                "ERROR" => palette.danger_fg,
                "WARN" => palette.warning_fg,
                _ => palette.muted_fg,
            });
            let message_color = session_color.unwrap_or(palette.primary_fg);
            let message = mask_secret_log_message(
                &entry.message,
                log_secret_revealed_until.contains_key(&entry.id),
            );
            let message = localize_log_message(&message, ui_language);
            let wrapped = wrap_log_message(&message, message_width);
            for (index, line) in wrapped.into_iter().enumerate() {
                let item = if index == 0 {
                    ListItem::new(Line::from(vec![
                        Span::styled(
                            format!(" {} ", entry.time),
                            Style::default().fg(time_color),
                        ),
                        Span::styled(format!("{:5} ", entry.level), Style::default().fg(level_color)),
                        Span::styled(line, Style::default().fg(message_color)),
                    ]))
                } else {
                    ListItem::new(Line::from(vec![
                        Span::raw(" ".repeat(LOG_PREFIX_WIDTH)),
                        Span::styled(line, Style::default().fg(message_color)),
                    ]))
                };
                log_rows.push((entry.id, item));
            }
        }

        let visible_height = logs_area.height.saturating_sub(2) as usize;
        let total = log_rows.len();
        let max_scroll = total.saturating_sub(visible_height);
        let effective_scroll = if log_follow_tail {
            max_scroll
        } else {
            log_scroll.min(max_scroll)
        };
        let visible_log_ids = log_rows
            .iter()
            .skip(effective_scroll)
            .take(visible_height)
            .map(|(log_id, _)| *log_id)
            .collect();
        *log_view = Some(LogView {
            max_scroll,
            effective_scroll,
            area: logs_area,
            visible_log_ids,
        });
        let visible_items: Vec<ListItem> = log_rows
            .into_iter()
            .skip(effective_scroll)
            .take(visible_height)
            .map(|(_, item)| item)
            .collect();
        let logs = List::new(visible_items).block(
            Block::default()
                .title(ui_language.text(" Logs ", " 紀錄 "))
                .borders(Borders::ALL)
                .border_type(palette.border_type)
                .border_style(Style::default().fg(palette.border_fg)),
        );
        f.render_widget(logs, logs_area);
    }
    if let Some(editor) = editor {
        draw_layout_editor_handles(f, &view, editor, ui_language, Instant::now());
    }
    draw_dashboard_footer(f, footer_area, &palette, ui_language, &view, editor);
    if let Some(editor) = editor {
        draw_restore_dashboard_panel_menu(f, editor, ui_language);
    }
    if let Some(presentation) = presentation {
        *presentation.view = view;
    }

    // ── Floating toast (top-most layer) ──
    if let Some((msg, pos)) = toast {
        render_toast(f, palette, msg, pos);
    }
}

fn draw_dashboard_footer(
    f: &mut Frame,
    area: Rect,
    palette: &Palette,
    language: UiLanguage,
    view: &DashboardView,
    editor: Option<&DashboardEditor>,
) {
    let editing = editor.is_some();
    if area.width == 0 || area.height == 0 {
        return;
    }
    let inner = if area.height >= 3 {
        let title = if editing {
            language.text(" Edit layout ", " 編輯版面 ")
        } else {
            language.text(" Keys ", " 按鍵 ")
        };
        let block = Block::default()
            .title(title)
            .borders(Borders::ALL)
            .border_type(palette.border_type)
            .border_style(Style::default().fg(palette.border_fg));
        let inner = block.inner(area);
        f.render_widget(block, area);
        inner
    } else {
        area
    };
    // Keep the same two-cell right inset as the launcher.
    let row = if inner.width >= 22 {
        Rect::new(inner.x + 1, inner.y, inner.width - 3, 1)
    } else {
        inner
    };
    let key = Style::default().fg(palette.key_fg);
    let width = usize::from(row.width);
    if let Some(editor) = editor {
        let can_add = !editor.hidden_panels().is_empty();
        let detail = if view.can_dock() {
            language.text(
                "Drag titles to move, dividers to resize  [×] Hide",
                "拖標題移動，拖分隔線調整大小  [×] 隱藏",
            )
        } else if view.attached_divider.is_some()
            || view.classic.is_some()
            || view.editable_geometry().is_some_and(|geometry| !geometry.dividers.is_empty())
        {
            language.text("Drag the divider to resize", "拖分隔線調整大小")
        } else if view.editable_geometry().is_some() {
            language.text("Keep one panel visible", "至少保留一個面板")
        } else if view.available {
            language.text("Enlarge the terminal", "請放大終端視窗")
        } else {
            language.text("Layout editing paused", "版面編輯暫停")
        };
        let mut actions = vec![
            Span::styled("[l]", key),
            Span::raw(language.text(" Save  ", " 儲存  ")),
            Span::styled("[Esc]", key),
            Span::raw(language.text(" Cancel  ", " 取消  ")),
            Span::styled("[r]", key),
            Span::raw(language.text(" Reset", " 還原")),
        ];
        if can_add {
            actions.extend([
                Span::raw("  "),
                Span::styled("[a]", key),
                Span::raw(language.text(" Add panel", " 加回面板")),
            ]);
        }
        let compact = if can_add { "[l] [Esc] [r] [a]" } else { "[l] [Esc] [r]" };
        let mut detailed = actions.clone();
        detailed.push(Span::raw("  "));
        detailed.push(Span::styled(detail, Style::default().fg(palette.secondary_fg)));
        let detailed = Line::from(detailed);
        let actions = Line::from(actions);
        let line = if detailed.width() <= width {
            detailed
        } else if view.editable_geometry().is_none() {
            Line::from(vec![Span::styled(compact, key), Span::raw("  "), Span::raw(detail)])
        } else if actions.width() <= width {
            actions
        } else {
            Line::styled(compact, key)
        };
        f.render_widget(Paragraph::new(line), row);
        return;
    }
    let quit = Style::default().fg(palette.danger_fg);
    let mut shortcuts = vec![
        Span::styled("[q]", quit),
        Span::raw(language.text(" Quit ", " 離開 ")),
        Span::styled("[Up/Down/Wheel]", key),
        Span::raw(language.text(" Scroll ", " 捲動 ")),
        Span::styled("[End]", key),
        Span::raw(language.text(" Latest ", " 最新 ")),
        Span::styled("[e]", key),
        Span::raw(language.text(" Export logs", " 匯出紀錄")),
    ];
    if view.available {
        shortcuts.extend([
            Span::raw("  "),
            Span::styled("[l]", key),
            Span::raw(language.text(" Layout", " 版面")),
        ]);
    }
    let shortcuts = Line::from(shortcuts);
    let shortcuts_width = shortcuts.width();
    if width >= shortcuts_width {
        f.render_widget(Paragraph::new(shortcuts), row);
        draw_footer_version(f, row, palette, shortcuts_width + 1);
    } else {
        let (compact, tiny) = if view.available {
            ("[q] [Up/Down/Wheel] [End] [e] [l]", "[q] [↑↓] [End] [e] [l]")
        } else {
            ("[q] [Up/Down/Wheel] [End] [e]", "[q] [↑↓] [End] [e]")
        };
        let hints = if width >= terminal_cell_width(compact) { compact } else { tiny };
        f.render_widget(Paragraph::new(Line::styled(hints, key)), row);
    }
}
