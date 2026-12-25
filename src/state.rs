use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;
use time::{OffsetDateTime, UtcOffset};
use tokio::sync::Mutex;
use uuid::Uuid;

use crate::browser::DetectedBrowser;
use crate::command_jobs::CommandJobManager;
use crate::dashboard_layout::DashboardPreference;
use crate::mascot::{self, MascotPack};
use crate::tunnel::{TunnelProvider, TunnelStatus, TunnelTask};
use crate::token_pricing::{
    self, LEGACY_USAGE_BUCKET, ModelRate, UNPRICED_USAGE_BUCKET, UsageEstimate,
};

/// Log entry displayed in the TUI.
#[derive(Clone)]
pub struct LogEntry {
    pub id: u64,
    pub time: String,
    pub level: &'static str,
    pub message: String,
    pub(crate) dashboard_session: Option<crate::workspace_router::DashboardSessionKey>,
}

/// MCP request flow rendered as a single timeline line.
#[derive(Clone)]
pub struct FlowLane {
    pub flow_id: String,
    pub(crate) dashboard_session: Option<crate::workspace_router::DashboardSessionKey>,
    pub short_id: String,
    pub events: Vec<String>,
    pub turn_usage: Option<UsageSummary>,
    pub bootstrap_status_active: bool,
    pub bootstrap_progress: FlowBootstrapProgress,
    pub bootstrap_status_close_deadline_ms: Option<u128>,
    pub anim_queue: VecDeque<FlowAnimSegment>,
    pub last_direction: FlowDirection,
    pub closing_started_ms: Option<u128>,
    pub closing_step_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlowBootstrapWidget {
    pub uri: String,
    pub tool_name: String,
    pub label: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FlowBootstrapProgress {
    pub discover_complete: bool,
    pub tools_list_complete: bool,
    pub expected_widgets: Vec<FlowBootstrapWidget>,
    pub loaded_widget_tool_names: HashSet<String>,
}

impl FlowBootstrapProgress {
    pub fn widgets_complete(&self) -> bool {
        self.expected_widgets
            .iter()
            .all(|widget| self.loaded_widget_tool_names.contains(&widget.tool_name))
    }

    pub fn is_complete(&self) -> bool {
        self.discover_complete && self.tools_list_complete && self.widgets_complete()
    }
}

const APP_CONFIG_DIR_NAME: &str = ".catdesk";
const APP_CONFIG_FILE_NAME: &str = "config.toml";
/// Bump only when an existing ChatGPT connector must be removed and added again.
pub const CURRENT_CHATGPT_CONNECTOR_REVISION: u32 = 6;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageTotals {
    pub tool_input_tokens: u64,
    pub tool_output_tokens: u64,
    pub total_tokens: u64,
    pub tool_call_count: u64,
}

impl UsageTotals {
    pub fn accumulate(
        &mut self,
        tool_input_tokens: u64,
        tool_output_tokens: u64,
        tool_call_count: u64,
    ) {
        self.tool_input_tokens = self.tool_input_tokens.saturating_add(tool_input_tokens);
        self.tool_output_tokens = self.tool_output_tokens.saturating_add(tool_output_tokens);
        self.total_tokens = self
            .tool_input_tokens
            .saturating_add(self.tool_output_tokens);
        self.tool_call_count = self.tool_call_count.saturating_add(tool_call_count);
    }

    pub fn merge(&mut self, other: &Self) {
        self.accumulate(
            other.tool_input_tokens,
            other.tool_output_tokens,
            other.tool_call_count,
        );
    }

    fn delta_since(&self, previous: &Self) -> Self {
        Self {
            tool_input_tokens: self
                .tool_input_tokens
                .saturating_sub(previous.tool_input_tokens),
            tool_output_tokens: self
                .tool_output_tokens
                .saturating_sub(previous.tool_output_tokens),
            total_tokens: 0,
            tool_call_count: self
                .tool_call_count
                .saturating_sub(previous.tool_call_count),
        }
        .normalized()
    }

    fn normalized(mut self) -> Self {
        self.total_tokens = self
            .tool_input_tokens
            .saturating_add(self.tool_output_tokens);
        self
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct UsageSummary {
    pub(crate) totals: UsageTotals,
    pub(crate) estimate: UsageEstimate,
}

impl UsageSummary {
    pub(crate) fn for_call(
        rate: Option<ModelRate>,
        tool_input_tokens: u64,
        tool_output_tokens: u64,
    ) -> Self {
        let mut totals = UsageTotals::default();
        totals.accumulate(tool_input_tokens, tool_output_tokens, 1);
        Self {
            totals,
            estimate: UsageEstimate::from_tool_tokens(rate, tool_input_tokens, tool_output_tokens),
        }
    }
}

fn acquire_config_lock(path: &Path) -> std::io::Result<crate::file_lock::OwnedFileLock> {
    crate::file_lock::acquire(&path.with_extension("lock"), 3_000)
}

fn update_app_config(update: impl FnOnce(&mut AppConfig)) -> std::io::Result<PathBuf> {
    let path = app_config_path()?;
    let _lock = acquire_config_lock(&path)?;
    let mut config = AppConfig::load_from_path(&path)?;
    update(&mut config);
    config.save_to_path(&path)?;
    Ok(path)
}

#[cfg(not(windows))]
fn replace_config_file(temporary_path: &Path, path: &Path) -> std::io::Result<()> {
    fs::rename(temporary_path, path)
}

#[cfg(windows)]
fn replace_config_file(temporary_path: &Path, path: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    };

    let temporary_path = temporary_path
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect::<Vec<_>>();
    let path = path
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect::<Vec<_>>();
    if unsafe {
        MoveFileExW(
            temporary_path.as_ptr(),
            path.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LegacyUsageTotals {
    input_tokens: u64,
    output_tokens: u64,
    total_tokens: u64,
    tool_call_count: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UsageConfigMigration {
    usage_totals: Option<LegacyUsageTotals>,
    usage_by_model: Option<BTreeMap<String, UsageTotals>>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentsPathMode {
    #[default]
    Default,
    Workspace,
    Catdesk,
    Codex,
    Disabled,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TokenStatsLayout {
    Disable,
    #[default]
    Right,
    Bottom,
}

impl TokenStatsLayout {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Disable => "disable",
            Self::Right => "right",
            Self::Bottom => "bottom",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WidgetCornerStyle {
    #[default]
    Rounded,
    Square,
}

impl WidgetCornerStyle {
    pub fn all() -> &'static [WidgetCornerStyle] {
        const STYLES: [WidgetCornerStyle; 2] =
            [WidgetCornerStyle::Rounded, WidgetCornerStyle::Square];
        &STYLES
    }

    pub fn label_for(self, language: UiLanguage) -> &'static str {
        match (self, language) {
            (Self::Rounded, UiLanguage::English) => "Rounded",
            (Self::Square, UiLanguage::English) => "Square",
            (Self::Rounded, UiLanguage::TraditionalChinese) => "圓角",
            (Self::Square, UiLanguage::TraditionalChinese) => "方角",
        }
    }

    pub fn description_for(self, language: UiLanguage) -> &'static str {
        if language == UiLanguage::English {
            return self.description();
        }
        match self {
            Self::Rounded => "Widget 邊角使用圓角樣式。",
            Self::Square => "Widget 邊角使用直角樣式。",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Rounded => "Use rounded corners for the web widget.",
            Self::Square => "Use square corners for the web widget.",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Rounded => "rounded",
            Self::Square => "square",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShowDetailMode {
    Disable,
    #[default]
    Expanded,
    Collapsed,
}

impl ShowDetailMode {
    pub fn all() -> &'static [ShowDetailMode] {
        const MODES: [ShowDetailMode; 3] = [
            ShowDetailMode::Disable,
            ShowDetailMode::Expanded,
            ShowDetailMode::Collapsed,
        ];
        &MODES
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Disable => "Disable",
            Self::Expanded => "Expanded",
            Self::Collapsed => "Collapsed",
        }
    }

    pub fn label_for(self, language: UiLanguage) -> &'static str {
        match (self, language) {
            (Self::Disable, UiLanguage::English) => "Disable",
            (Self::Expanded, UiLanguage::English) => "Expanded",
            (Self::Collapsed, UiLanguage::English) => "Collapsed",
            (Self::Disable, UiLanguage::TraditionalChinese) => "停用",
            (Self::Expanded, UiLanguage::TraditionalChinese) => "展開",
            (Self::Collapsed, UiLanguage::TraditionalChinese) => "收合",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Disable => "Completely disable the web widget. Fastest and uses least memory.",
            Self::Expanded => "Show the full web widget with syntax-highlighted diffs.",
            Self::Collapsed => "Show the web widget but keep code changes collapsed by default.",
        }
    }

    pub fn description_for(self, language: UiLanguage) -> &'static str {
        if language == UiLanguage::English {
            return self.description();
        }
        match self {
            Self::Disable => "完全停用網頁 Widget，速度最快且最省記憶體。",
            Self::Expanded => "顯示完整網頁 Widget 與語法高亮差異。",
            Self::Collapsed => "顯示網頁 Widget，但預設收合程式碼變更。",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Disable => "disable",
            Self::Expanded => "expanded",
            Self::Collapsed => "collapsed",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UiLanguage {
    #[default]
    English,
    TraditionalChinese,
}

impl UiLanguage {
    pub fn toggled(self) -> Self {
        match self {
            Self::English => Self::TraditionalChinese,
            Self::TraditionalChinese => Self::English,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::English => "English",
            Self::TraditionalChinese => "繁體中文",
        }
    }

    pub fn is_traditional_chinese(self) -> bool {
        matches!(self, Self::TraditionalChinese)
    }

    pub fn text<'a>(self, english: &'a str, traditional_chinese: &'a str) -> &'a str {
        if self.is_traditional_chinese() {
            traditional_chinese
        } else {
            english
        }
    }
}
pub fn app_config_path() -> std::io::Result<PathBuf> {
    Ok(user_home_dir()?
        .join(APP_CONFIG_DIR_NAME)
        .join(APP_CONFIG_FILE_NAME))
}

pub fn save_widget_corner_style(style: WidgetCornerStyle) -> std::io::Result<PathBuf> {
    update_app_config(|config| config.widget_corner_style = style)
}

pub(crate) fn save_dashboard_layout(layout: Option<DashboardPreference>) -> std::io::Result<PathBuf> {
    if layout.as_ref().is_some_and(|layout| !layout.is_valid()) {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "Invalid dashboard layout"));
    }
    update_app_config(|config| config.dashboard_layout = layout)
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppConfig {
    pub ngrok_authtoken: Option<String>,
    pub mcp_slug: Option<String>,
    pub ngrok_domain: Option<String>,
    #[serde(default)]
    pub(crate) tunnel_provider: TunnelProvider,
    pub(crate) cloudflare_hostname: Option<String>,
    pub(crate) cloudflare_tunnel_token: Option<String>,
    #[serde(default)]
    pub last_started_version: Option<String>,
    #[serde(default)]
    pub chatgpt_connector_revision: Option<u32>,
    #[serde(default)]
    pub agents_path_mode: AgentsPathMode,
    #[serde(default)]
    pub token_stats_layout: TokenStatsLayout,
    #[serde(default)]
    pub show_detail_mode: ShowDetailMode,
    #[serde(default)]
    pub widget_corner_style: WidgetCornerStyle,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) dashboard_layout: Option<DashboardPreference>,
    #[serde(default)]
    pub macos_terminal_profile: Option<bool>,
    #[serde(default)]
    pub ui_language: UiLanguage,
    #[serde(default)]
    pub partner_binagotchy_seed: Option<String>,
    #[serde(default)]
    pub set_catdesk_as_co_author: bool,
    #[serde(default)]
    pub handoff_enabled: bool,
    #[serde(default = "default_sandbox_enabled")]
    pub sandbox_enabled: bool,
    #[serde(default)]
    pub usage_by_model: BTreeMap<String, UsageTotals>,
    #[serde(default)]
    pub usage_epoch: Option<String>,
    pub selected_browser: Option<DetectedBrowser>,
}

fn default_sandbox_enabled() -> bool {
    true
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            ngrok_authtoken: None,
            mcp_slug: None,
            ngrok_domain: None,
            tunnel_provider: TunnelProvider::Ngrok,
            cloudflare_hostname: None,
            cloudflare_tunnel_token: None,
            last_started_version: None,
            chatgpt_connector_revision: None,
            agents_path_mode: AgentsPathMode::Default,
            token_stats_layout: TokenStatsLayout::Right,
            show_detail_mode: ShowDetailMode::Expanded,
            widget_corner_style: WidgetCornerStyle::Rounded,
            dashboard_layout: None,
            macos_terminal_profile: None,
            ui_language: UiLanguage::English,
            partner_binagotchy_seed: None,
            set_catdesk_as_co_author: false,
            handoff_enabled: false,
            sandbox_enabled: true,
            usage_by_model: BTreeMap::new(),
            usage_epoch: None,
            selected_browser: None,
        }
    }
}

impl AppConfig {
    fn normalized(mut self) -> Self {
        self.dashboard_layout = self.dashboard_layout.filter(DashboardPreference::is_valid);
        self.ngrok_authtoken = self
            .ngrok_authtoken
            .take()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        self.ngrok_domain = self
            .ngrok_domain
            .take()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        self.partner_binagotchy_seed = self
            .partner_binagotchy_seed
            .take()
            .map(|value| value.trim().to_ascii_lowercase())
            .filter(|value| !value.is_empty());
        self.usage_by_model = self
            .usage_by_model
            .into_iter()
            .map(|(bucket, usage)| (bucket, usage.normalized()))
            .collect();
        self
    }

    fn load_from_path(path: &Path) -> std::io::Result<Self> {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e),
        };
        // TOML's full error includes source text, which can include tunnel credentials.
        let invalid_toml = |error: toml::de::Error| {
            let location = error.span().map_or_else(String::new, |span| {
                let line = text.as_bytes()[..span.start]
                    .iter()
                    .filter(|&&byte| byte == b'\n')
                    .count()
                    + 1;
                format!(" (line {line})")
            });
            std::io::Error::other(format!("Invalid CatDesk config.toml{location}"))
        };
        let mut config = toml::from_str::<Self>(&text).map_err(&invalid_toml)?;
        let migration = toml::from_str::<UsageConfigMigration>(&text).map_err(invalid_toml)?;

        match (migration.usage_totals, migration.usage_by_model) {
            (Some(_), Some(_)) => Err(std::io::Error::other(
                "config contains both legacy usageTotals and usageByModel",
            )),
            (Some(legacy), None) => {
                let _legacy_total_tokens = legacy.total_tokens;
                config.usage_by_model.insert(
                    LEGACY_USAGE_BUCKET.to_string(),
                    UsageTotals {
                        tool_input_tokens: legacy.input_tokens,
                        tool_output_tokens: legacy.output_tokens,
                        total_tokens: legacy.input_tokens.saturating_add(legacy.output_tokens),
                        tool_call_count: legacy.tool_call_count,
                    },
                );
                let config = config.normalized();
                config.save_to_path(path)?;
                Ok(config)
            }
            (None, _) => Ok(config.normalized()),
        }
    }

    fn save_to_path(&self, path: &Path) -> std::io::Result<()> {
        let config = self.clone().normalized();
        let parent = path.parent().ok_or_else(|| {
            std::io::Error::other("failed to resolve config directory for config.toml")
        })?;
        fs::create_dir_all(parent)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;
        }

        let text = toml::to_string_pretty(&config).map_err(std::io::Error::other)?;
        let temporary_path = path.with_extension(format!("{}.tmp", Uuid::new_v4()));
        let mut options = OpenOptions::new();
        options.create(true).write(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temporary_path)?;
        use std::io::Write as _;
        file.write_all(text.as_bytes())?;
        file.flush()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&temporary_path, fs::Permissions::from_mode(0o600))?;
        }
        replace_config_file(&temporary_path, path)?;
        Ok(())
    }
}

/// Direction for flow animation.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum FlowDirection {
    Forward,  // request: Your computer -> ChatGPT Web
    Backward, // response: ChatGPT Web -> Your computer
}

pub enum ServerUiEvent {
    IncrementRequestCount,
    SetRemoteConnected(bool),
    RecordFlow {
        flow_id: String,
        dashboard_session: Option<crate::workspace_router::DashboardSessionKey>,
        events: Vec<String>,
        direction: FlowDirection,
        turn_usage: Option<UsageSummary>,
    },
    RecordBootstrapDiscoverResponse {
        flow_id: String,
        success: bool,
    },
    RecordBootstrapToolsListResponse {
        flow_id: String,
        success: bool,
        widgets: Vec<FlowBootstrapWidget>,
    },
    RecordBootstrapWidgetReadResponse {
        flow_id: String,
        tool_name: String,
        success: bool,
    },
    BeginFlowClose {
        flow_id: String,
    },
    Log {
        level: &'static str,
        message: String,
        dashboard_session: Option<crate::workspace_router::DashboardSessionKey>,
    },
}

/// Per-flow queued animation segment.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum FlowAnimKind {
    Move,
    Turn,
}

#[derive(Clone, Copy)]
pub struct FlowAnimSegment {
    pub kind: FlowAnimKind,
    pub direction: FlowDirection,
    pub started_ms: u128,
    pub ends_ms: u128,
    pub step_ms: u64,
    pub start_cells: usize,
    pub end_cells: usize,
}

/// Which MCP backends to enable.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Mode {
    Computer, // run_command only
    Browser,  // chrome-devtools-mcp only
    Both,     // both
}

impl Mode {
    pub fn label(self) -> &'static str {
        match self {
            Mode::Computer => "Computer",
            Mode::Browser => "Browser",
            Mode::Both => "Both",
        }
    }

    pub fn label_for(self, language: UiLanguage) -> &'static str {
        match (self, language) {
            (Mode::Computer, UiLanguage::English) => "Computer",
            (Mode::Browser, UiLanguage::English) => "Browser",
            (Mode::Both, UiLanguage::English) => "Both",
            (Mode::Computer, UiLanguage::TraditionalChinese) => "電腦",
            (Mode::Browser, UiLanguage::TraditionalChinese) => "瀏覽器",
            (Mode::Both, UiLanguage::TraditionalChinese) => "兩者",
        }
    }

    pub fn computer_enabled(self) -> bool {
        matches!(self, Mode::Computer | Mode::Both)
    }
    pub fn browser_enabled(self) -> bool {
        matches!(self, Mode::Browser | Mode::Both)
    }
}

/// Which local toolset to expose in MCP.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ToolMode {
    MultiTools, // codex/claude-style workspace tools
    ReadOnly,   // read-only safe tools only
}

impl ToolMode {
    pub fn label(self) -> &'static str {
        self.label_for(UiLanguage::English)
    }

    pub fn label_for(self, language: UiLanguage) -> &'static str {
        match self {
            Self::MultiTools => language.text("Read & write", "讀寫"),
            Self::ReadOnly => language.text("Read-only", "唯讀"),
        }
    }

    pub fn run_command_enabled(self) -> bool {
        matches!(self, ToolMode::MultiTools)
    }

    pub fn write_tools_enabled(self) -> bool {
        matches!(self, ToolMode::MultiTools)
    }

    pub fn read_only(self) -> bool {
        matches!(self, ToolMode::ReadOnly)
    }
}

/// Shared application state across the server, public tunnel, and TUI.
pub struct AppState {
    pub mode: Mode,
    pub tool_mode: ToolMode,
    pub show_detail_mode: ShowDetailMode,
    pub ui_language: UiLanguage,
    pub mcp_slug: String,
    pub ngrok_domain: Option<String>,
    pub is_returning_user: bool,
    pub chatgpt_connector_refresh_required: bool,
    pub chatgpt_connector_revision: Option<u32>,
    pub server_running: bool,
    pub(crate) tunnel_provider: TunnelProvider,
    pub(crate) local_only: bool,
    pub(crate) ngrok_started_once: bool,
    pub(crate) tunnel_status: Option<TunnelStatus>,
    pub(crate) public_url: Option<String>,
    pub(crate) tunnel_error: Option<String>,
    pub remote_connected: bool,
    pub last_remote_activity_ms: Option<u128>,
    pub devtools_running: bool,
    pub port: u16,
    pub workspace_root: String,
    pub workspace_worker: bool,
    pub workspace_router: bool,
    pub(crate) dashboard_routing: Option<crate::workspace_router::DashboardRouting>,
    pub mascot_seed: u64,
    pub partner_binagotchy_seed: Option<String>,
    pub set_catdesk_as_co_author: bool,
    pub handoff_enabled: bool,
    pub sandbox_enabled: bool,
    pub mascot: MascotPack,
    pub detected_browsers: Vec<DetectedBrowser>,
    pub selected_browser: Option<DetectedBrowser>,
    pub logs: Vec<LogEntry>,
    next_log_id: u64,
    pub flows: Vec<FlowLane>,
    pub flow_bootstrap_progress: HashMap<String, FlowBootstrapProgress>,
    pub request_count: u64,
    pub last_tool_call_ms: Option<u128>,
    pub usage_by_model: BTreeMap<String, UsageTotals>,
    persisted_usage_by_model: BTreeMap<String, UsageTotals>,
    usage_reset_requested: bool,
    persisted_config: AppConfig,
    pub(crate) session_usage: UsageSummary,
    pub command_jobs: CommandJobManager,
    config_path: PathBuf,
    pub server_handle: Option<tokio::task::JoinHandle<()>>,
    pub(crate) tunnel_task: Option<TunnelTask>,
    pub remote_browser_child: Option<tokio::process::Child>,
    pub devtools_child: Option<tokio::process::Child>,
    pub router_client_guard: Option<crate::workspace_router::RouterClientGuard>,
    pub router_client_heartbeat: Option<tokio::task::JoinHandle<()>>,
}

pub type SharedState = Arc<Mutex<AppState>>;

pub const FLOW_ANIM_CELLS: usize = 48;
const FLOW_LINK_CELLS: u64 = FLOW_ANIM_CELLS as u64;
const FLOW_CHAIN_DELAY_CELLS: u64 = 0;
const FLOW_FORWARD_ANIMATION_DURATION_MS: u64 = 125;
const FLOW_BACKWARD_ANIMATION_DURATION_MS: u64 = 125;
const FLOW_STEP_FIXED_MS: u64 =
    (FLOW_FORWARD_ANIMATION_DURATION_MS + FLOW_LINK_CELLS - 1) / FLOW_LINK_CELLS;
const FLOW_TURN_TRANSITION_MS: u64 = 24;
const FLOW_CLOSE_PRUNE_MULTIPLIER: u64 = 3;
const FLOW_BOOTSTRAP_STATUS_CLOSE_DELAY_MS: u128 = 3_000;

fn short_flow_id(flow_id: &str) -> String {
    flow_id[..flow_id.len().min(8)].to_string()
}

#[cfg(test)]
pub fn user_home_dir() -> std::io::Result<PathBuf> {
    Ok(std::env::temp_dir().join(format!("catdesk-test-home-{}", std::process::id())))
}

#[cfg(not(test))]
pub fn user_home_dir() -> std::io::Result<PathBuf> {
    if let Some(home) = std::env::var_os("HOME").filter(|value| !value.is_empty()) {
        return Ok(PathBuf::from(home));
    }

    #[cfg(windows)]
    {
        if let Some(user_profile) =
            std::env::var_os("USERPROFILE").filter(|value| !value.is_empty())
        {
            return Ok(PathBuf::from(user_profile));
        }

        let home_drive = std::env::var_os("HOMEDRIVE").filter(|value| !value.is_empty());
        let home_path = std::env::var_os("HOMEPATH").filter(|value| !value.is_empty());
        if let (Some(home_drive), Some(home_path)) = (home_drive, home_path) {
            let mut path = PathBuf::from(home_drive);
            path.push(home_path);
            return Ok(path);
        }
    }

    Err(std::io::Error::other(
        "could not resolve the user home directory from HOME, USERPROFILE, or HOMEDRIVE/HOMEPATH",
    ))
}

pub fn load_app_config() -> std::io::Result<AppConfig> {
    AppConfig::load_from_path(&app_config_path()?)
}

pub fn load_ngrok_authtoken() -> std::io::Result<Option<String>> {
    Ok(load_app_config()?.ngrok_authtoken)
}

pub fn save_ngrok_authtoken(token: &str) -> std::io::Result<PathBuf> {
    update_app_config(|config| config.ngrok_authtoken = Some(token.to_string()))
}

pub fn load_ngrok_domain() -> std::io::Result<Option<String>> {
    Ok(load_app_config()?.ngrok_domain)
}

pub fn save_ngrok_domain(domain: &str) -> std::io::Result<PathBuf> {
    update_app_config(|config| config.ngrok_domain = Some(domain.to_string()))
}

pub(crate) fn save_tunnel_settings(
    provider: TunnelProvider,
    cloudflare: Option<(String, String)>,
) -> std::io::Result<PathBuf> {
    update_app_config(|config| {
        config.tunnel_provider = provider;
        if let Some((hostname, token)) = cloudflare {
            config.cloudflare_hostname = Some(hostname);
            config.cloudflare_tunnel_token = Some(token);
        }
    })
}

pub fn save_agents_path_mode(mode: AgentsPathMode) -> std::io::Result<PathBuf> {
    update_app_config(|config| config.agents_path_mode = mode)
}

pub fn save_token_stats_layout(layout: TokenStatsLayout) -> std::io::Result<PathBuf> {
    update_app_config(|config| config.token_stats_layout = layout)
}

pub fn save_show_detail_mode(mode: ShowDetailMode) -> std::io::Result<PathBuf> {
    update_app_config(|config| config.show_detail_mode = mode)
}

pub fn load_macos_terminal_profile() -> std::io::Result<Option<bool>> {
    Ok(load_app_config()?.macos_terminal_profile)
}

pub fn save_macos_terminal_profile(enabled: bool) -> std::io::Result<PathBuf> {
    update_app_config(|config| config.macos_terminal_profile = Some(enabled))
}

pub(crate) fn parse_seed_hex(seed: &str) -> std::io::Result<u64> {
    u64::from_str_radix(seed, 16).map_err(|error| {
        std::io::Error::other(format!("invalid partner Binagotchy seed `{seed}`: {error}"))
    })
}

pub(crate) fn local_now() -> OffsetDateTime {
    let now = OffsetDateTime::now_utc();
    let offset = UtcOffset::local_offset_at(now).unwrap_or(UtcOffset::UTC);
    now.to_offset(offset)
}

fn format_hms(now: OffsetDateTime) -> String {
    format!("{:02}:{:02}:{:02}", now.hour(), now.minute(), now.second())
}

fn now_hms() -> String {
    format_hms(local_now())
}

fn now_unix_millis() -> u128 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

fn derive_flow_step_ms() -> u64 {
    FLOW_STEP_FIXED_MS
}

fn prune_finished_segments(queue: &mut VecDeque<FlowAnimSegment>, now_ms: u128) {
    while let Some(seg) = queue.front() {
        if seg.ends_ms <= now_ms {
            queue.pop_front();
        } else {
            break;
        }
    }
}

fn current_queue_segment(
    queue: &VecDeque<FlowAnimSegment>,
    now_ms: u128,
) -> Option<FlowAnimSegment> {
    if let Some(seg) = queue
        .iter()
        .find(|seg| seg.started_ms <= now_ms && now_ms < seg.ends_ms)
    {
        return Some(*seg);
    }
    queue.front().copied()
}

pub(crate) fn flow_anim_lit_count(seg: FlowAnimSegment, now_ms: u128) -> usize {
    if seg.started_ms >= seg.ends_ms {
        return seg.end_cells;
    }
    if now_ms <= seg.started_ms {
        return seg.start_cells;
    }
    if now_ms >= seg.ends_ms {
        return seg.end_cells;
    }

    let duration_ms = seg.ends_ms.saturating_sub(seg.started_ms);
    if duration_ms == 0 {
        return seg.end_cells;
    }

    let elapsed_ms = now_ms.saturating_sub(seg.started_ms);
    let distance = seg.end_cells.abs_diff(seg.start_cells) as u128;
    let progressed = ((distance * elapsed_ms) / duration_ms) as usize;

    if seg.end_cells >= seg.start_cells {
        (seg.start_cells + progressed).min(seg.end_cells)
    } else {
        seg.start_cells
            .saturating_sub(progressed.min(seg.start_cells - seg.end_cells))
    }
}

fn move_segment_duration_ms(
    direction: FlowDirection,
    _step_ms: u64,
    start_cells: usize,
    end_cells: usize,
) -> u128 {
    let cells_to_travel = end_cells.abs_diff(start_cells) as u128;
    if cells_to_travel == 0 {
        return 0;
    }
    let base_duration_ms = match direction {
        FlowDirection::Forward => FLOW_FORWARD_ANIMATION_DURATION_MS as u128,
        FlowDirection::Backward => FLOW_BACKWARD_ANIMATION_DURATION_MS as u128,
    };
    ((cells_to_travel + FLOW_CHAIN_DELAY_CELLS as u128) * base_duration_ms)
        .div_ceil(FLOW_LINK_CELLS as u128)
}

fn enqueue_flow_segment(
    queue: &mut VecDeque<FlowAnimSegment>,
    direction: FlowDirection,
    now_ms: u128,
    step_ms: u64,
) {
    prune_finished_segments(queue, now_ms);

    let current_seg = current_queue_segment(queue, now_ms);
    let current_direction = current_seg
        .map(|seg| seg.direction)
        .or_else(|| queue.back().map(|seg| seg.direction));
    let current_cells = current_seg
        .map(|seg| flow_anim_lit_count(seg, now_ms))
        .or_else(|| queue.back().map(|seg| seg.end_cells))
        .unwrap_or(0)
        .min(FLOW_ANIM_CELLS);

    queue.clear();

    let mut start_ms = now_ms;
    let mut move_start_cells = 0usize;

    if let Some(current_direction) = current_direction {
        if current_direction == direction {
            move_start_cells = current_cells;
        } else if current_cells > 0 {
            let turn_end = start_ms + FLOW_TURN_TRANSITION_MS as u128;
            queue.push_back(FlowAnimSegment {
                kind: FlowAnimKind::Turn,
                direction: current_direction,
                started_ms: start_ms,
                ends_ms: turn_end,
                step_ms,
                start_cells: current_cells,
                end_cells: 0,
            });
            start_ms = turn_end;
        }
    }

    let move_end =
        start_ms + move_segment_duration_ms(direction, step_ms, move_start_cells, FLOW_ANIM_CELLS);
    if move_end > start_ms {
        queue.push_back(FlowAnimSegment {
            kind: FlowAnimKind::Move,
            direction,
            started_ms: start_ms,
            ends_ms: move_end,
            step_ms,
            start_cells: move_start_cells,
            end_cells: FLOW_ANIM_CELLS,
        });
    }
}

fn events_start_bootstrap_status(events: &[String]) -> bool {
    events.iter().any(|event| event == "server/discover")
}

fn is_bootstrap_status_event(event: &str) -> bool {
    event == "server/discover" || event == "tools/list" || event.starts_with("resources/read:")
}

fn events_are_bootstrap_status_events(events: &[String]) -> bool {
    events.iter().all(|event| is_bootstrap_status_event(event))
}

impl AppState {
    pub fn new(port: u16, workspace_root: String) -> std::io::Result<Self> {
        let config_path = app_config_path()?;
        Self::from_config_path(port, workspace_root, config_path)
    }

    #[cfg(test)]
    pub(crate) fn new_for_test(
        port: u16,
        workspace_root: String,
        config_path: PathBuf,
    ) -> std::io::Result<Self> {
        Self::from_config_path(port, workspace_root, config_path)
    }

    fn from_config_path(
        port: u16,
        workspace_root: String,
        config_path: PathBuf,
    ) -> std::io::Result<Self> {
        let config = AppConfig::load_from_path(&config_path)?;
        let persisted_config = config.clone();
        let partner_binagotchy_seed = config.partner_binagotchy_seed.clone();
        let persisted_usage_by_model = config.usage_by_model.clone();
        let mascot_seed = if let Some(seed) = partner_binagotchy_seed.as_deref() {
            parse_seed_hex(seed)?
        } else {
            rand::random::<u64>()
        };
        let mascot = mascot::build_workspace_mascot(mascot_seed);
        #[cfg(not(test))]
        if partner_binagotchy_seed.is_none() {
            mascot::archive_startup_mascot(mascot_seed)?;
        }
        let tunnel_configured = match config.tunnel_provider {
            TunnelProvider::Ngrok => config.ngrok_domain.is_some(),
            TunnelProvider::Cloudflare => {
                config.cloudflare_hostname.is_some() && config.cloudflare_tunnel_token.is_some()
            }
        };
        let is_returning_user = config.mcp_slug.is_some() && tunnel_configured;
        let stored_connector_revision = config.chatgpt_connector_revision;
        let chatgpt_connector_refresh_required = is_returning_user
            && stored_connector_revision.unwrap_or(0) < CURRENT_CHATGPT_CONNECTOR_REVISION;
        let chatgpt_connector_revision = if is_returning_user {
            stored_connector_revision
        } else {
            Some(CURRENT_CHATGPT_CONNECTOR_REVISION)
        };
        let mcp_slug = match config.mcp_slug {
            Some(slug) if !slug.is_empty() => slug,
            _ => generate_mcp_slug(),
        };

        Ok(Self {
            // The interactive launcher sets both choices before serving tools.
            mode: Mode::Computer,
            tool_mode: ToolMode::ReadOnly,
            show_detail_mode: config.show_detail_mode,
            ui_language: config.ui_language,
            mcp_slug,
            ngrok_domain: config.ngrok_domain.clone(),
            is_returning_user,
            chatgpt_connector_refresh_required,
            chatgpt_connector_revision,
            server_running: false,
            tunnel_provider: config.tunnel_provider,
            local_only: false,
            ngrok_started_once: false,
            tunnel_status: None,
            public_url: None,
            tunnel_error: None,
            remote_connected: false,
            last_remote_activity_ms: None,
            devtools_running: false,
            port,
            mascot_seed,
            partner_binagotchy_seed,
            set_catdesk_as_co_author: config.set_catdesk_as_co_author,
            handoff_enabled: config.handoff_enabled,
            sandbox_enabled: config.sandbox_enabled,
            mascot,
            workspace_root,
            workspace_worker: false,
            workspace_router: false,
            dashboard_routing: None,
            detected_browsers: Vec::new(),
            selected_browser: config.selected_browser,
            logs: Vec::new(),
            next_log_id: 0,
            flows: Vec::new(),
            flow_bootstrap_progress: HashMap::new(),
            request_count: 0,
            last_tool_call_ms: None,
            usage_by_model: config.usage_by_model,
            persisted_usage_by_model,
            usage_reset_requested: false,
            persisted_config,
            session_usage: UsageSummary::default(),
            command_jobs: CommandJobManager::new(),
            config_path,
            server_handle: None,
            tunnel_task: None,
            remote_browser_child: None,
            devtools_child: None,
            router_client_guard: None,
            router_client_heartbeat: None,
        })
    }

    pub fn mcp_path(&self) -> String {
        format!("/{}/mcp", self.mcp_slug)
    }

    pub(crate) fn tunnel_is_running(&self) -> bool {
        self.tunnel_status == Some(TunnelStatus::Running)
    }

    pub fn public_mcp_url(&self) -> Option<String> {
        self.public_url
            .as_ref()
            .map(|url| format!("{url}{}", self.mcp_path()))
    }

    pub fn log(&mut self, level: &'static str, message: String) {
        self.log_for_session(level, message, None);
    }

    pub(crate) fn log_for_session(
        &mut self,
        level: &'static str,
        message: String,
        dashboard_session: Option<crate::workspace_router::DashboardSessionKey>,
    ) {
        let now = now_hms();
        let id = self.next_log_id;
        self.next_log_id = self.next_log_id.checked_add(1).expect("log id exhausted");
        self.logs.push(LogEntry {
            id,
            time: now,
            level,
            message,
            dashboard_session,
        });
        if self.logs.len() > 500 {
            self.logs.remove(0);
        }
    }

    fn app_config(&self) -> std::io::Result<AppConfig> {
        let mut config = AppConfig::load_from_path(&self.config_path)?;
        if self.persisted_config.mcp_slug.as_deref() != Some(&self.mcp_slug) {
            config.mcp_slug = Some(self.mcp_slug.clone());
        }
        if self.ngrok_domain != self.persisted_config.ngrok_domain {
            config.ngrok_domain = self.ngrok_domain.clone();
        }
        config.last_started_version = Some(env!("CARGO_PKG_VERSION").to_string());
        if self.chatgpt_connector_revision != self.persisted_config.chatgpt_connector_revision {
            config.chatgpt_connector_revision = self.chatgpt_connector_revision;
        }
        if self.partner_binagotchy_seed != self.persisted_config.partner_binagotchy_seed {
            config.partner_binagotchy_seed = self.partner_binagotchy_seed.clone();
        }
        if self.set_catdesk_as_co_author != self.persisted_config.set_catdesk_as_co_author {
            config.set_catdesk_as_co_author = self.set_catdesk_as_co_author;
        }
        if self.handoff_enabled != self.persisted_config.handoff_enabled {
            config.handoff_enabled = self.handoff_enabled;
        }
        if self.sandbox_enabled != self.persisted_config.sandbox_enabled {
            config.sandbox_enabled = self.sandbox_enabled;
        }
        if self.show_detail_mode != self.persisted_config.show_detail_mode {
            config.show_detail_mode = self.show_detail_mode;
        }
        if self.ui_language != self.persisted_config.ui_language {
            config.ui_language = self.ui_language;
        }
        if self.usage_reset_requested {
            config.usage_epoch = Some(Uuid::new_v4().to_string());
            config.usage_by_model.clear();
        }
        // Do not resurrect pre-reset usage from another process's stale snapshot.
        let stale_epoch =
            !self.usage_reset_requested && config.usage_epoch != self.persisted_config.usage_epoch;
        for (bucket, usage) in &self.usage_by_model {
            if stale_epoch {
                break;
            }
            let previous = self
                .persisted_usage_by_model
                .get(bucket)
                .cloned()
                .unwrap_or_default();
            let delta = usage.delta_since(&previous);
            config
                .usage_by_model
                .entry(bucket.clone())
                .or_default()
                .merge(&delta);
        }
        if !self.server_running
            && serde_json::to_value(&self.selected_browser).ok()
                != serde_json::to_value(&self.persisted_config.selected_browser).ok()
        {
            config.selected_browser = self.selected_browser.clone();
        }
        Ok(config.normalized())
    }

    pub fn regenerate_mcp_slug(&mut self) {
        self.mcp_slug = generate_mcp_slug();
    }

    pub fn acknowledge_chatgpt_connector_refresh(&mut self) {
        self.chatgpt_connector_revision = Some(CURRENT_CHATGPT_CONNECTOR_REVISION);
        self.chatgpt_connector_refresh_required = false;
    }

    pub fn persist_state(&mut self) -> std::io::Result<()> {
        // Config locks can wait for another process. On a multi-thread Tokio
        // runtime, let the executor replace this blocked worker thread.
        if tokio::runtime::Handle::try_current().is_ok_and(|handle| {
            handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread
        }) {
            return tokio::task::block_in_place(|| self.persist_state_inner());
        }
        self.persist_state_inner()
    }

    fn persist_state_inner(&mut self) -> std::io::Result<()> {
        let _lock = acquire_config_lock(&self.config_path)?;
        let config = self.app_config()?;
        config.save_to_path(&self.config_path)?;
        self.show_detail_mode = config.show_detail_mode;
        self.ui_language = config.ui_language;
        self.ngrok_domain = config.ngrok_domain.clone();
        self.chatgpt_connector_revision = config.chatgpt_connector_revision;
        self.partner_binagotchy_seed = config.partner_binagotchy_seed.clone();
        self.set_catdesk_as_co_author = config.set_catdesk_as_co_author;
        self.handoff_enabled = config.handoff_enabled;
        self.sandbox_enabled = config.sandbox_enabled;
        if !self.server_running {
            self.selected_browser = config.selected_browser.clone();
        }
        self.usage_by_model = config.usage_by_model.clone();
        self.persisted_usage_by_model = config.usage_by_model.clone();
        self.persisted_config = config;
        self.usage_reset_requested = false;
        Ok(())
    }

    pub fn persist_state_with_log(&mut self) {
        if let Err(e) = self.persist_state() {
            self.log("WARN", format!("Failed to persist app state: {e}"));
        }
    }

    pub fn all_time_usage_totals(&self) -> UsageTotals {
        self.all_time_usage().totals
    }

    pub(crate) fn all_time_usage(&self) -> UsageSummary {
        let mut summary = UsageSummary::default();
        for (bucket, usage) in &self.usage_by_model {
            summary.totals.merge(usage);
            summary.estimate.merge(UsageEstimate::from_tool_tokens(
                token_pricing::rate_for_bucket(bucket),
                usage.tool_input_tokens,
                usage.tool_output_tokens,
            ));
        }
        summary
    }

    pub fn reset_token_billing(&mut self) {
        self.usage_by_model.clear();
        self.persisted_usage_by_model.clear();
        self.usage_reset_requested = true;
    }

    pub(crate) fn record_turn_usage(
        &mut self,
        rate: Option<ModelRate>,
        tool_input_tokens: u64,
        tool_output_tokens: u64,
    ) -> UsageSummary {
        if !self.usage_reset_requested {
            if let Ok(config) = AppConfig::load_from_path(&self.config_path) {
                if config.usage_epoch != self.persisted_config.usage_epoch {
                    self.usage_by_model = config.usage_by_model.clone();
                    self.persisted_usage_by_model = config.usage_by_model;
                    self.persisted_config.usage_epoch = config.usage_epoch;
                }
            }
        }
        let bucket = rate.map_or(UNPRICED_USAGE_BUCKET, |rate| rate.model_id);
        let usage = UsageSummary::for_call(rate, tool_input_tokens, tool_output_tokens);
        self.usage_by_model
            .entry(bucket.to_string())
            .or_default()
            .merge(&usage.totals);
        self.session_usage.totals.merge(&usage.totals);
        self.session_usage.estimate.merge(usage.estimate);
        usage
    }

    pub fn apply_server_ui_event(&mut self, event: ServerUiEvent) {
        match event {
            ServerUiEvent::IncrementRequestCount => {
                self.request_count = self.request_count.saturating_add(1);
            }
            ServerUiEvent::SetRemoteConnected(connected) => {
                self.remote_connected = connected;
                if connected {
                    self.last_remote_activity_ms = Some(now_unix_millis());
                } else {
                    self.last_remote_activity_ms = None;
                }
            }
            ServerUiEvent::RecordFlow {
                flow_id,
                dashboard_session,
                events,
                direction,
                turn_usage,
            } => {
                if let Some(flow) = self.flows.iter_mut().find(|flow| flow.flow_id == flow_id)
                    && flow.dashboard_session != dashboard_session
                {
                    flow.anim_queue.clear();
                    flow.turn_usage = None;
                }
                self.record_flow(&flow_id, &events, direction);
                if !events.is_empty()
                    && let Some(flow) = self.flows.first_mut()
                {
                    flow.dashboard_session = dashboard_session;
                    if direction == FlowDirection::Backward
                        && events.iter().any(|event| event.starts_with("tools/call:"))
                    {
                        flow.turn_usage = turn_usage;
                    }
                }
            }
            ServerUiEvent::RecordBootstrapDiscoverResponse { flow_id, success } => {
                self.record_bootstrap_discover_response(&flow_id, success);
            }
            ServerUiEvent::RecordBootstrapToolsListResponse {
                flow_id,
                success,
                widgets,
            } => {
                self.record_bootstrap_tools_list_response(&flow_id, success, widgets);
            }
            ServerUiEvent::RecordBootstrapWidgetReadResponse {
                flow_id,
                tool_name,
                success,
            } => {
                self.record_bootstrap_widget_read_response(&flow_id, &tool_name, success);
            }
            ServerUiEvent::BeginFlowClose { flow_id } => {
                self.begin_flow_close(&flow_id);
            }
            ServerUiEvent::Log {
                level,
                message,
                dashboard_session,
            } => {
                self.log_for_session(level, message, dashboard_session);
            }
        }
    }
}

impl AppState {
    pub fn record_flow(&mut self, flow_id: &str, events: &[String], direction: FlowDirection) {
        if events.is_empty() {
            return;
        }
        let now_ms = now_unix_millis();
        self.last_remote_activity_ms = Some(now_ms);
        self.remote_connected = true;
        let step_ms = derive_flow_step_ms();
        let starts_bootstrap_status = events_start_bootstrap_status(events);
        let only_bootstrap_status_events = events_are_bootstrap_status_events(events);
        let starts_tool_call = direction == FlowDirection::Forward
            && events.iter().any(|event| event.starts_with("tools/call:"));
        if starts_tool_call {
            self.last_tool_call_ms = Some(now_ms);
        }

        if let Some(idx) = self.flows.iter().position(|flow| flow.flow_id == flow_id) {
            let mut flow = self.flows.remove(idx);
            if starts_tool_call {
                flow.turn_usage = None;
            }
            if starts_bootstrap_status {
                if !flow.bootstrap_status_active {
                    let progress = FlowBootstrapProgress::default();
                    self.flow_bootstrap_progress
                        .insert(flow_id.to_string(), progress.clone());
                    flow.bootstrap_progress = progress;
                }
                flow.bootstrap_status_active = true;
            } else if flow.bootstrap_status_active && !only_bootstrap_status_events {
                flow.bootstrap_status_active = false;
                flow.bootstrap_status_close_deadline_ms = None;
            }
            flow.events.extend(events.iter().cloned());
            if flow.events.len() > 12 {
                let drop_n = flow.events.len() - 12;
                flow.events.drain(0..drop_n);
            }
            flow.bootstrap_progress = self
                .flow_bootstrap_progress
                .get(flow_id)
                .cloned()
                .unwrap_or_default();
            flow.closing_started_ms = None;
            flow.closing_step_ms = 0;
            flow.bootstrap_status_close_deadline_ms = None;
            flow.last_direction = direction;
            enqueue_flow_segment(&mut flow.anim_queue, direction, now_ms, step_ms);
            self.flows.insert(0, flow);
            return;
        }

        let bootstrap_progress = self
            .flow_bootstrap_progress
            .entry(flow_id.to_string())
            .or_default()
            .clone();
        let mut trimmed = events.to_vec();
        if trimmed.len() > 12 {
            trimmed = trimmed[trimmed.len() - 12..].to_vec();
        }
        self.flows.insert(
            0,
            FlowLane {
                flow_id: flow_id.to_string(),
                dashboard_session: None,
                short_id: short_flow_id(flow_id),
                events: trimmed,
                turn_usage: None,
                bootstrap_status_active: starts_bootstrap_status,
                bootstrap_progress,
                bootstrap_status_close_deadline_ms: None,
                anim_queue: VecDeque::new(),
                last_direction: direction,
                closing_started_ms: None,
                closing_step_ms: 0,
            },
        );
        if let Some(flow) = self.flows.first_mut() {
            enqueue_flow_segment(&mut flow.anim_queue, direction, now_ms, step_ms);
        }
    }

    fn sync_flow_bootstrap_progress(&mut self, flow_id: &str) {
        let Some(progress) = self.flow_bootstrap_progress.get(flow_id).cloned() else {
            return;
        };
        if let Some(flow) = self.flows.iter_mut().find(|flow| flow.flow_id == flow_id) {
            flow.bootstrap_progress = progress;
        }
    }

    pub fn record_bootstrap_discover_response(&mut self, flow_id: &str, success: bool) {
        if !success {
            return;
        }
        self.flow_bootstrap_progress
            .entry(flow_id.to_string())
            .or_default()
            .discover_complete = true;
        self.sync_flow_bootstrap_progress(flow_id);
    }

    pub fn record_bootstrap_tools_list_response(
        &mut self,
        flow_id: &str,
        success: bool,
        widgets: Vec<FlowBootstrapWidget>,
    ) {
        if !success {
            return;
        }
        let mut seen_tool_names = HashSet::new();
        let widgets = widgets
            .into_iter()
            .filter(|widget| seen_tool_names.insert(widget.tool_name.clone()))
            .collect();
        let progress = self
            .flow_bootstrap_progress
            .entry(flow_id.to_string())
            .or_default();
        progress.tools_list_complete = true;
        progress.expected_widgets = widgets;
        progress
            .loaded_widget_tool_names
            .retain(|tool_name| seen_tool_names.contains(tool_name));
        self.sync_flow_bootstrap_progress(flow_id);
    }

    pub fn record_bootstrap_widget_read_response(
        &mut self,
        flow_id: &str,
        tool_name: &str,
        success: bool,
    ) {
        if !success {
            return;
        }
        self.flow_bootstrap_progress
            .entry(flow_id.to_string())
            .or_default()
            .loaded_widget_tool_names
            .insert(tool_name.to_string());
        self.sync_flow_bootstrap_progress(flow_id);
    }

    pub fn begin_flow_close(&mut self, flow_id: &str) {
        let now_ms = now_unix_millis();
        self.flow_bootstrap_progress.remove(flow_id);
        if let Some(flow) = self.flows.iter_mut().find(|flow| flow.flow_id == flow_id) {
            if flow.closing_started_ms.is_none() {
                flow.closing_started_ms = Some(now_ms);
                flow.closing_step_ms = flow
                    .anim_queue
                    .back()
                    .map(|seg| seg.step_ms.max(1))
                    .unwrap_or_else(derive_flow_step_ms);
                flow.anim_queue.clear();
                flow.bootstrap_status_active = false;
                flow.bootstrap_status_close_deadline_ms = None;
            }
        }
    }

    pub fn prune_closed_flows(&mut self) {
        let now_ms = now_unix_millis();

        for flow in &mut self.flows {
            prune_finished_segments(&mut flow.anim_queue, now_ms);
            if !flow.bootstrap_status_active {
                flow.bootstrap_status_close_deadline_ms = None;
                continue;
            }
            let bootstrap_complete = flow.bootstrap_progress.is_complete();
            if flow.closing_started_ms.is_none() && bootstrap_complete {
                if flow.anim_queue.is_empty() {
                    match flow.bootstrap_status_close_deadline_ms {
                        Some(deadline) if now_ms >= deadline => {
                            flow.bootstrap_status_active = false;
                            flow.bootstrap_status_close_deadline_ms = None;
                        }
                        Some(_) => {}
                        None => {
                            flow.bootstrap_status_close_deadline_ms =
                                Some(now_ms + FLOW_BOOTSTRAP_STATUS_CLOSE_DELAY_MS);
                        }
                    }
                } else {
                    flow.bootstrap_status_close_deadline_ms = None;
                }
            } else {
                flow.bootstrap_status_close_deadline_ms = None;
            }
        }
        self.flows.retain(|flow| {
            let Some(closing_started_ms) = flow.closing_started_ms else {
                return true;
            };
            let step_ms = flow.closing_step_ms.max(1) as u128;
            let ttl_ms = (FLOW_LINK_CELLS * FLOW_CLOSE_PRUNE_MULTIPLIER) as u128 * step_ms;
            now_ms.saturating_sub(closing_started_ms) < ttl_ms
        });
    }
}

fn generate_mcp_slug() -> String {
    let random = Uuid::new_v4();
    URL_SAFE_NO_PAD.encode(&random.as_bytes()[..12])
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEGACY_CONFIG_FIXTURE: &str = include_str!("../tests/fixtures/legacy_config.toml");

    fn test_app(name: &str) -> (AppState, PathBuf, PathBuf) {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let workspace = std::env::temp_dir().join(format!("{name}-{unique}"));
        std::fs::create_dir_all(&workspace).expect("create temp workspace");
        let config_path = workspace.join(APP_CONFIG_FILE_NAME);
        let app = AppState::from_config_path(
            8787,
            workspace.to_string_lossy().into_owned(),
            config_path.clone(),
        )
        .expect("create app state");
        (app, workspace, config_path)
    }

    #[test]
    fn log_time_uses_the_datetime_offset() {
        let local = OffsetDateTime::from_unix_timestamp(0)
            .expect("unix epoch")
            .to_offset(UtcOffset::from_hms(9, 0, 0).expect("UTC+09"));
        assert_eq!(format_hms(local), "09:00:00");
    }

    #[test]
    fn log_ids_stay_stable_when_old_entries_are_evicted() {
        let (mut app, workspace, config_path) = test_app("catdesk-log-id-buffer");

        for index in 0..501 {
            app.log("INFO", format!("entry-{index}"));
        }

        assert_eq!(app.logs.len(), 500);
        assert_eq!(app.logs.first().map(|entry| entry.id), Some(1));
        assert_eq!(app.logs.last().map(|entry| entry.id), Some(500));
        assert!(
            app.logs
                .windows(2)
                .all(|pair| pair[0].id.saturating_add(1) == pair[1].id)
        );

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(workspace);
    }

    #[test]
    fn tests_use_isolated_home_directory() {
        let test_home = user_home_dir().expect("resolve test home");
        let process_home = std::env::var_os("HOME").map(PathBuf::from);

        assert!(test_home.starts_with(std::env::temp_dir()));
        assert_ne!(Some(test_home), process_home);
    }

    #[test]
    fn new_user_starts_on_current_connector_revision_without_refresh() {
        let (app, workspace, config_path) = test_app("catdesk-new-user-connector-revision");

        assert!(!app.is_returning_user);
        assert!(!app.chatgpt_connector_refresh_required);
        assert_eq!(
            app.chatgpt_connector_revision,
            Some(CURRENT_CHATGPT_CONNECTOR_REVISION)
        );

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(workspace);
    }

    #[test]
    fn returning_user_without_connector_revision_requires_refresh_until_acknowledged() {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let workspace = std::env::temp_dir().join(format!(
            "catdesk-returning-user-connector-revision-{unique}"
        ));
        std::fs::create_dir_all(&workspace).expect("create temp workspace");
        let config_path = workspace.join(APP_CONFIG_FILE_NAME);
        AppConfig {
            mcp_slug: Some("existing-secret-slug".into()),
            ngrok_domain: Some("catdesk-example.ngrok.app".into()),
            ..AppConfig::default()
        }
        .save_to_path(&config_path)
        .expect("save old config");

        let mut app = AppState::from_config_path(
            8787,
            workspace.to_string_lossy().into_owned(),
            config_path.clone(),
        )
        .expect("load returning user");
        assert!(app.is_returning_user);
        assert!(app.chatgpt_connector_refresh_required);
        assert_eq!(app.chatgpt_connector_revision, None);

        app.persist_state().expect("persist pending refresh state");
        let pending = AppConfig::load_from_path(&config_path).expect("load pending config");
        assert_eq!(pending.chatgpt_connector_revision, None);
        assert_eq!(
            pending.last_started_version.as_deref(),
            Some(env!("CARGO_PKG_VERSION"))
        );

        app.acknowledge_chatgpt_connector_refresh();
        app.persist_state().expect("persist acknowledged refresh");
        assert!(!app.chatgpt_connector_refresh_required);
        let acknowledged =
            AppConfig::load_from_path(&config_path).expect("load acknowledged config");
        assert_eq!(
            acknowledged.chatgpt_connector_revision,
            Some(CURRENT_CHATGPT_CONNECTOR_REVISION)
        );

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(workspace);
    }

    #[test]
    fn returning_user_on_current_connector_revision_does_not_require_refresh() {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let workspace =
            std::env::temp_dir().join(format!("catdesk-current-connector-revision-{unique}"));
        std::fs::create_dir_all(&workspace).expect("create temp workspace");
        let config_path = workspace.join(APP_CONFIG_FILE_NAME);
        AppConfig {
            mcp_slug: Some("existing-secret-slug".into()),
            ngrok_domain: Some("catdesk-example.ngrok.app".into()),
            chatgpt_connector_revision: Some(CURRENT_CHATGPT_CONNECTOR_REVISION),
            ..AppConfig::default()
        }
        .save_to_path(&config_path)
        .expect("save current config");

        let app = AppState::from_config_path(
            8787,
            workspace.to_string_lossy().into_owned(),
            config_path.clone(),
        )
        .expect("load returning user");
        assert!(app.is_returning_user);
        assert!(!app.chatgpt_connector_refresh_required);
        assert_eq!(
            app.chatgpt_connector_revision,
            Some(CURRENT_CHATGPT_CONNECTOR_REVISION)
        );

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(workspace);
    }

    #[test]
    fn app_state_loads_persisted_config_file() {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let workspace = std::env::temp_dir().join(format!("catdesk-config-load-{unique}"));
        std::fs::create_dir_all(&workspace).expect("create temp workspace");
        let config_path = workspace.join(APP_CONFIG_FILE_NAME);
        std::fs::write(&config_path, LEGACY_CONFIG_FIXTURE).expect("write legacy config fixture");

        let app = AppState::from_config_path(
            8787,
            workspace.to_string_lossy().into_owned(),
            config_path.clone(),
        )
        .expect("load app state");

        assert_eq!(app.mode, Mode::Computer);
        assert_eq!(app.tool_mode, ToolMode::ReadOnly);
        assert!(matches!(app.show_detail_mode, ShowDetailMode::Collapsed));
        assert!(app.set_catdesk_as_co_author);
        assert!(!app.handoff_enabled);
        assert!(app.sandbox_enabled);
        assert_eq!(
            app.partner_binagotchy_seed.as_deref(),
            Some("00000000000000ff")
        );
        let all_time_usage = app.all_time_usage_totals();
        assert_eq!(all_time_usage.tool_input_tokens, 120);
        assert_eq!(all_time_usage.tool_output_tokens, 34);
        assert_eq!(all_time_usage.total_tokens, 154);
        assert_eq!(all_time_usage.tool_call_count, 7);
        assert_eq!(app.session_usage.totals, UsageTotals::default());

        let migrated = std::fs::read_to_string(&config_path).expect("read migrated config");
        assert!(!migrated.contains("[usageTotals]"));
        let migrated_config: toml::Value = toml::from_str(&migrated).unwrap();
        assert!(migrated_config.get("theme").is_none());
        assert!(migrated.contains("[usageByModel.\"through-gpt-5.6\"]"));
        assert!(migrated.contains("toolInputTokens = 120"));
        assert!(migrated.contains("toolOutputTokens = 34"));

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir(workspace);
    }

    #[test]
    fn app_config_rejects_legacy_and_new_usage_formats_together() {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let workspace =
            std::env::temp_dir().join(format!("catdesk-config-usage-conflict-{unique}"));
        std::fs::create_dir_all(&workspace).expect("create temp workspace");
        let config_path = workspace.join(APP_CONFIG_FILE_NAME);
        std::fs::write(
            &config_path,
            r#"mode = "both"
toolMode = "multiTools"

[usageTotals]
inputTokens = 1
outputTokens = 2
totalTokens = 3
toolCallCount = 1

[usageByModel."through-gpt-5.6"]
toolInputTokens = 1
toolOutputTokens = 2
totalTokens = 3
toolCallCount = 1
"#,
        )
        .expect("write conflicting config");

        let error = match AppConfig::load_from_path(&config_path) {
            Ok(_) => panic!("expected usage migration conflict"),
            Err(error) => error,
        };
        assert!(
            error
                .to_string()
                .contains("both legacy usageTotals and usageByModel")
        );

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir(workspace);
    }

    #[test]
    fn persist_state_writes_single_config_file() {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let workspace = std::env::temp_dir().join(format!("catdesk-config-save-{unique}"));
        std::fs::create_dir_all(&workspace).expect("create temp workspace");
        let config_path = workspace.join(APP_CONFIG_FILE_NAME);

        let mut app = AppState::from_config_path(
            8787,
            workspace.to_string_lossy().into_owned(),
            config_path.clone(),
        )
        .expect("create app state");
        app.mode = Mode::Both;
        app.tool_mode = ToolMode::MultiTools;
        app.handoff_enabled = true;
        app.usage_by_model
            .entry(LEGACY_USAGE_BUCKET.to_string())
            .or_default()
            .accumulate(12, 8, 3);
        app.session_usage =
            UsageSummary::for_call(token_pricing::rate_for_model("gpt-6.2-astra"), 100, 200);
        app.persist_state().expect("persist state");

        let saved = AppConfig::load_from_path(&config_path).expect("load config file");
        assert!(saved.handoff_enabled);
        let saved_usage = saved
            .usage_by_model
            .get(LEGACY_USAGE_BUCKET)
            .expect("saved current usage bucket");
        assert_eq!(saved_usage.tool_input_tokens, 12);
        assert_eq!(saved_usage.tool_output_tokens, 8);
        assert_eq!(saved_usage.total_tokens, 20);
        assert_eq!(saved_usage.tool_call_count, 3);

        let reloaded = AppState::from_config_path(
            8787,
            workspace.to_string_lossy().into_owned(),
            config_path.clone(),
        )
        .expect("reload app state");
        assert_eq!(reloaded.all_time_usage_totals().total_tokens, 20);
        assert_eq!(reloaded.mode, Mode::Computer);
        assert_eq!(reloaded.tool_mode, ToolMode::ReadOnly);
        assert!(reloaded.handoff_enabled);
        assert_eq!(reloaded.session_usage.totals, UsageTotals::default());
        assert_eq!(reloaded.session_usage.estimate, UsageEstimate::default());
        assert!((reloaded.all_time_usage().estimate.usd - 0.0004).abs() < 1e-12);

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir(workspace);
    }

    #[test]
    fn shared_config_merges_usage_from_multiple_workspace_processes() {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let workspace = std::env::temp_dir().join(format!("catdesk-worker-config-{unique}"));
        std::fs::create_dir_all(&workspace).expect("create temp workspace");
        let router_config_path = workspace.join(APP_CONFIG_FILE_NAME);

        let mut router_config = AppConfig::default();
        router_config
            .usage_by_model
            .entry(LEGACY_USAGE_BUCKET.to_string())
            .or_default()
            .accumulate(10, 5, 1);
        router_config
            .save_to_path(&router_config_path)
            .expect("save router config");

        let mut first_worker = AppState::from_config_path(
            8787,
            workspace.to_string_lossy().into_owned(),
            router_config_path.clone(),
        )
        .expect("create first worker state");
        let mut second_worker = AppState::from_config_path(
            8788,
            workspace.to_string_lossy().into_owned(),
            router_config_path.clone(),
        )
        .expect("create second worker state");

        first_worker.record_turn_usage(token_pricing::rate_for_model("gpt-6.2-astra"), 100, 50);
        second_worker.record_turn_usage(token_pricing::rate_for_model("gpt-6-luna"), 40, 10);
        second_worker.record_turn_usage(None, 3, 4);
        first_worker.persist_state().expect("persist first worker");
        second_worker
            .persist_state()
            .expect("persist second worker");

        let shared_config =
            AppConfig::load_from_path(&router_config_path).expect("reload shared config");
        assert_eq!(
            shared_config.usage_by_model[LEGACY_USAGE_BUCKET].total_tokens,
            15
        );
        assert_eq!(
            shared_config.usage_by_model["gpt-6.2-astra"].total_tokens,
            150
        );
        assert_eq!(shared_config.usage_by_model["gpt-6-luna"].total_tokens, 50);
        assert_eq!(
            shared_config.usage_by_model[UNPRICED_USAGE_BUCKET].total_tokens,
            7
        );
        let summary = second_worker.all_time_usage();
        assert_eq!(summary.totals.total_tokens, 222);
        assert_eq!(summary.totals.tool_call_count, 4);
        assert!((summary.estimate.usd - 0.004746).abs() < 1e-12);
        assert_eq!(summary.estimate.unpriced_tokens, 7);
        assert_eq!(first_worker.session_usage.totals.total_tokens, 150);
        assert_eq!(second_worker.session_usage.totals.total_tokens, 57);

        let _ = std::fs::remove_file(router_config_path);
        let _ = std::fs::remove_dir_all(workspace);
    }

    #[test]
    fn reset_token_billing_invalidates_other_workers_stale_usage() {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("catdesk-reset-multi-{unique}"));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join(APP_CONFIG_FILE_NAME);
        let mut first =
            AppState::from_config_path(8787, root.to_string_lossy().into_owned(), path.clone())
                .unwrap();
        let mut second =
            AppState::from_config_path(8788, root.to_string_lossy().into_owned(), path.clone())
                .unwrap();
        first.record_turn_usage(token_pricing::rate_for_model("gpt-6.2-astra"), 100, 50);
        first.persist_state().unwrap();
        second.record_turn_usage(token_pricing::rate_for_model("gpt-6-luna"), 20, 10);
        second.persist_state().unwrap();
        first.reset_token_billing();
        first.persist_state().unwrap();
        assert!(
            AppConfig::load_from_path(&path)
                .unwrap()
                .usage_by_model
                .is_empty()
        );
        second.record_turn_usage(None, 1, 2);
        second.persist_state().unwrap();
        let config = AppConfig::load_from_path(&path).unwrap();
        assert_eq!(
            config
                .usage_by_model
                .values()
                .map(|u| u.total_tokens)
                .sum::<u64>(),
            3
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reset_token_billing_clears_persisted_usage_and_survives_reload() {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("catdesk-reset-usage-{unique}"));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join(APP_CONFIG_FILE_NAME);
        let mut app =
            AppState::from_config_path(8787, root.to_string_lossy().into_owned(), path.clone())
                .unwrap();
        app.record_turn_usage(None, 100, 70);
        app.persist_state().unwrap();
        assert!(app.all_time_usage_totals().total_tokens > 0);
        app.reset_token_billing();
        app.persist_state().unwrap();
        assert_eq!(app.all_time_usage_totals().total_tokens, 0);
        let mut reloaded =
            AppState::from_config_path(8787, root.to_string_lossy().into_owned(), path.clone())
                .unwrap();
        assert_eq!(reloaded.all_time_usage_totals().total_tokens, 0);
        reloaded.record_turn_usage(None, 2, 3);
        reloaded.persist_state().unwrap();
        assert_eq!(
            AppConfig::load_from_path(&path)
                .unwrap()
                .usage_by_model
                .values()
                .map(|usage| usage.total_tokens)
                .sum::<u64>(),
            5
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn launch_choices_are_not_saved_or_reloaded() {
        let (mut first, root, config_path) = test_app("catdesk-launch-choices");
        first.mode = Mode::Both;
        first.tool_mode = ToolMode::MultiTools;
        first.persist_state().unwrap();

        let open = || {
            AppState::from_config_path(
                8788,
                root.to_string_lossy().into_owned(),
                config_path.clone(),
            )
            .unwrap()
        };
        let mut second = open();
        assert_eq!(
            (second.mode, second.tool_mode),
            (Mode::Computer, ToolMode::ReadOnly)
        );
        second.mode = Mode::Browser;
        second.persist_state().unwrap();

        first.server_running = true;
        first.record_turn_usage(None, 3, 4);
        first.persist_state().unwrap();
        assert_eq!(
            (first.mode, first.tool_mode),
            (Mode::Both, ToolMode::MultiTools)
        );
        assert_eq!(
            (second.mode, second.tool_mode),
            (Mode::Browser, ToolMode::ReadOnly)
        );
        let reloaded = open();
        assert_eq!(
            (reloaded.mode, reloaded.tool_mode),
            (Mode::Computer, ToolMode::ReadOnly)
        );

        let config: toml::Value =
            toml::from_str(&fs::read_to_string(&config_path).unwrap()).unwrap();
        for key in ["mode", "toolMode", "workspaces"] {
            assert!(config.get(key).is_none(), "{key} must not be persisted");
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn shared_config_does_not_restore_stale_workspace_settings() {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let workspace = std::env::temp_dir().join(format!("catdesk-shared-settings-{unique}"));
        std::fs::create_dir_all(&workspace).expect("create temp workspace");
        let config_path = workspace.join(APP_CONFIG_FILE_NAME);

        AppConfig::default()
            .save_to_path(&config_path)
            .expect("save initial config");

        let mut workspace_a = AppState::from_config_path(
            8787,
            workspace.to_string_lossy().into_owned(),
            config_path.clone(),
        )
        .expect("create workspace A");
        let mut workspace_b = AppState::from_config_path(
            8788,
            workspace.to_string_lossy().into_owned(),
            config_path.clone(),
        )
        .expect("create workspace B");

        workspace_b.ui_language = UiLanguage::TraditionalChinese;
        workspace_b
            .persist_state()
            .expect("persist workspace B language");

        workspace_a.record_turn_usage(None, 10, 5);
        workspace_a
            .persist_state()
            .expect("persist workspace A usage");
        assert_eq!(workspace_a.ui_language, UiLanguage::TraditionalChinese);

        workspace_a.record_turn_usage(None, 3, 2);
        workspace_a
            .persist_state()
            .expect("persist workspace A usage again");

        let saved = AppConfig::load_from_path(&config_path).expect("reload shared config");
        assert_eq!(saved.ui_language, UiLanguage::TraditionalChinese);

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(workspace);
    }

    #[test]
    fn tunnel_provider_defaults_to_ngrok_and_cloudflare_settings_round_trip() {
        let root = std::env::temp_dir().join(format!("catdesk-tunnel-config-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("config.toml");
        fs::write(&path, "ngrokAuthtoken = 'test-ngrok'\nngrokDomain = 'my.ngrok.example'\n").unwrap();

        let mut config = AppConfig::load_from_path(&path).unwrap();
        assert_eq!(config.tunnel_provider, TunnelProvider::Ngrok);
        assert!(config.cloudflare_hostname.is_none());
        assert!(config.cloudflare_tunnel_token.is_none());
        config.tunnel_provider = TunnelProvider::Cloudflare;
        config.cloudflare_hostname = Some("catdesk.example.com".into());
        config.cloudflare_tunnel_token = Some("test-cloudflare-token".into());
        config.save_to_path(&path).unwrap();

        let config = AppConfig::load_from_path(&path).unwrap();
        assert_eq!(config.tunnel_provider, TunnelProvider::Cloudflare);
        assert_eq!(config.cloudflare_hostname.as_deref(), Some("catdesk.example.com"));
        assert_eq!(config.cloudflare_tunnel_token.as_deref(), Some("test-cloudflare-token"));
        assert_eq!(config.ngrok_authtoken.as_deref(), Some("test-ngrok"));
        assert_eq!(config.ngrok_domain.as_deref(), Some("my.ngrok.example"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }

        fs::write(&path, "cloudflareTunnelToken = ['test-cloudflare-token']\n").unwrap();
        let error = AppConfig::load_from_path(&path).err().unwrap().to_string();
        assert_eq!(error, "Invalid CatDesk config.toml (line 1)");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn app_config_round_trips_ngrok_authtoken() {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let workspace = std::env::temp_dir().join(format!("catdesk-config-token-{unique}"));
        std::fs::create_dir_all(&workspace).expect("create temp config dir");
        let config_path = workspace.join(APP_CONFIG_FILE_NAME);

        let config = AppConfig {
            ngrok_authtoken: Some("test-token-123".into()),
            ..AppConfig::default()
        };
        config.save_to_path(&config_path).expect("save config");

        let saved = AppConfig::load_from_path(&config_path).expect("load config");
        assert_eq!(saved.ngrok_authtoken.as_deref(), Some("test-token-123"));

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir(workspace);
    }

    #[test]
    fn app_config_round_trips_agents_path_mode() {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let workspace = std::env::temp_dir().join(format!("catdesk-config-agents-mode-{unique}"));
        std::fs::create_dir_all(&workspace).expect("create temp config dir");
        let config_path = workspace.join(APP_CONFIG_FILE_NAME);

        let config = AppConfig {
            agents_path_mode: AgentsPathMode::Codex,
            ..AppConfig::default()
        };
        config.save_to_path(&config_path).expect("save config");

        let saved = AppConfig::load_from_path(&config_path).expect("load config");
        assert!(matches!(saved.agents_path_mode, AgentsPathMode::Codex));

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir(workspace);
    }

    #[test]
    fn app_config_round_trips_token_stats_layout() {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let workspace = std::env::temp_dir().join(format!("catdesk-config-token-layout-{unique}"));
        std::fs::create_dir_all(&workspace).expect("create temp config dir");
        let config_path = workspace.join(APP_CONFIG_FILE_NAME);

        let config = AppConfig {
            token_stats_layout: TokenStatsLayout::Bottom,
            ..AppConfig::default()
        };
        config.save_to_path(&config_path).expect("save config");

        let saved = AppConfig::load_from_path(&config_path).expect("load config");
        assert!(matches!(saved.token_stats_layout, TokenStatsLayout::Bottom));

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir(workspace);
    }

    #[test]
    fn app_config_round_trips_ui_language() {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let workspace = std::env::temp_dir().join(format!("catdesk-config-ui-language-{unique}"));
        std::fs::create_dir_all(&workspace).expect("create temp config dir");
        let config_path = workspace.join(APP_CONFIG_FILE_NAME);

        let config = AppConfig {
            ui_language: UiLanguage::TraditionalChinese,
            ..AppConfig::default()
        };
        config.save_to_path(&config_path).expect("save config");

        let saved = AppConfig::load_from_path(&config_path).expect("load config");
        assert_eq!(saved.ui_language, UiLanguage::TraditionalChinese);

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir(workspace);
    }

    #[test]
    fn app_config_round_trips_dashboard_layout_without_default_entries() {
        let dir = std::env::temp_dir().join(format!("catdesk-dashboard-config-{}", Uuid::new_v4()));
        let path = dir.join("config.toml");
        let mut config = AppConfig {
            ngrok_domain: Some("fixture.example.com".to_string()),
            ..AppConfig::default()
        };
        config.save_to_path(&path).unwrap();
        assert!(!std::fs::read_to_string(&path).unwrap().contains("dashboardLayout"));

        let layout = DashboardPreference::Tiled(crate::dashboard_layout::DashboardLayout::stacked());
        config.dashboard_layout = Some(layout.clone());
        config.save_to_path(&path).unwrap();
        let reloaded = AppConfig::load_from_path(&path).unwrap();
        assert_eq!(reloaded.dashboard_layout, Some(layout));
        assert_eq!(reloaded.ngrok_domain, config.ngrok_domain);

        config.dashboard_layout = None;
        config.save_to_path(&path).unwrap();
        assert!(AppConfig::load_from_path(&path).unwrap().dashboard_layout.is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn app_config_round_trips_show_detail_mode() {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let workspace = std::env::temp_dir().join(format!("catdesk-config-show-detail-{unique}"));
        std::fs::create_dir_all(&workspace).expect("create temp config dir");
        let config_path = workspace.join(APP_CONFIG_FILE_NAME);

        let config = AppConfig {
            show_detail_mode: ShowDetailMode::Collapsed,
            ..AppConfig::default()
        };
        config.save_to_path(&config_path).expect("save config");

        let saved = AppConfig::load_from_path(&config_path).expect("load config");
        assert!(matches!(saved.show_detail_mode, ShowDetailMode::Collapsed));

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir(workspace);
    }

    #[test]
    fn app_config_round_trips_disabled_sandbox() {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let workspace = std::env::temp_dir().join(format!("catdesk-config-sandbox-{unique}"));
        std::fs::create_dir_all(&workspace).expect("create temp config dir");
        let config_path = workspace.join(APP_CONFIG_FILE_NAME);

        let config = AppConfig {
            sandbox_enabled: false,
            ..AppConfig::default()
        };
        config.save_to_path(&config_path).expect("save config");

        let saved = AppConfig::load_from_path(&config_path).expect("load config");
        assert!(!saved.sandbox_enabled);

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir(workspace);
    }

    #[test]
    fn app_config_round_trips_macos_terminal_profile_preference() {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let workspace =
            std::env::temp_dir().join(format!("catdesk-config-terminal-profile-{unique}"));
        std::fs::create_dir_all(&workspace).expect("create temp config dir");
        let config_path = workspace.join(APP_CONFIG_FILE_NAME);

        let config = AppConfig {
            macos_terminal_profile: Some(false),
            ..AppConfig::default()
        };
        config.save_to_path(&config_path).expect("save config");

        let saved = AppConfig::load_from_path(&config_path).expect("load config");
        assert_eq!(saved.macos_terminal_profile, Some(false));

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir(workspace);
    }

    #[test]
    fn app_state_loads_partner_binagotchy_seed() {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let workspace = std::env::temp_dir().join(format!("catdesk-config-partner-{unique}"));
        std::fs::create_dir_all(&workspace).expect("create temp workspace");
        let config_path = workspace.join(APP_CONFIG_FILE_NAME);

        std::fs::write(
            &config_path,
            r#"
mode = "both"
toolMode = "multiTools"
partnerBinagotchySeed = "00000000000000ff"

[usageTotals]
inputTokens = 0
outputTokens = 0
totalTokens = 0
toolCallCount = 0
"#,
        )
        .expect("write config file");

        let app = AppState::from_config_path(
            8787,
            workspace.to_string_lossy().into_owned(),
            config_path.clone(),
        )
        .expect("load app state");

        assert_eq!(
            app.partner_binagotchy_seed.as_deref(),
            Some("00000000000000ff")
        );
        assert_eq!(app.mascot_seed, 0xff);

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir(workspace);
    }

    #[test]
    fn flow_anim_lit_count_interpolates_between_endpoints() {
        let duration_ms = move_segment_duration_ms(
            FlowDirection::Forward,
            derive_flow_step_ms(),
            0,
            FLOW_ANIM_CELLS,
        );
        let seg = FlowAnimSegment {
            kind: FlowAnimKind::Move,
            direction: FlowDirection::Forward,
            started_ms: 100,
            ends_ms: 100 + duration_ms,
            step_ms: derive_flow_step_ms(),
            start_cells: 0,
            end_cells: FLOW_ANIM_CELLS,
        };

        assert_eq!(flow_anim_lit_count(seg, 100), 0);
        assert!(flow_anim_lit_count(seg, 100 + duration_ms / 2) > 0);
        assert!(flow_anim_lit_count(seg, 100 + duration_ms / 2) < FLOW_ANIM_CELLS);
        assert_eq!(flow_anim_lit_count(seg, 100 + duration_ms), FLOW_ANIM_CELLS);
    }

    #[test]
    fn backward_move_uses_longer_duration() {
        let forward = move_segment_duration_ms(
            FlowDirection::Forward,
            derive_flow_step_ms(),
            0,
            FLOW_ANIM_CELLS,
        );
        let backward = move_segment_duration_ms(
            FlowDirection::Backward,
            derive_flow_step_ms(),
            0,
            FLOW_ANIM_CELLS,
        );

        assert_eq!(forward, FLOW_FORWARD_ANIMATION_DURATION_MS as u128);
        assert_eq!(backward, FLOW_BACKWARD_ANIMATION_DURATION_MS as u128);
    }

    #[test]
    fn enqueue_flow_segment_preempts_inflight_move() {
        let mut queue = VecDeque::new();
        let step_ms = derive_flow_step_ms();
        enqueue_flow_segment(&mut queue, FlowDirection::Forward, 0, step_ms);
        assert_eq!(queue.len(), 1);

        enqueue_flow_segment(&mut queue, FlowDirection::Backward, 40, step_ms);
        assert_eq!(queue.len(), 2);
        assert!(matches!(queue[0].kind, FlowAnimKind::Turn));
        assert!(queue[0].direction == FlowDirection::Forward);
        assert!(queue[0].start_cells > 0);
        assert_eq!(queue[0].end_cells, 0);
        assert!(matches!(queue[1].kind, FlowAnimKind::Move));
        assert!(queue[1].direction == FlowDirection::Backward);
        assert_eq!(queue[1].start_cells, 0);
        assert_eq!(queue[1].end_cells, FLOW_ANIM_CELLS);
    }

    #[test]
    fn record_flow_tool_call_does_not_activate_bootstrap_status() {
        let (mut app, workspace, config_path) = test_app("catdesk-flow-tool-call");

        assert!(app.last_tool_call_ms.is_none());
        app.record_flow(
            "stateless",
            &["tools/call:run_command".to_string()],
            FlowDirection::Forward,
        );
        assert!(app.last_tool_call_ms.is_some());

        let flow = app.flows.first().expect("missing flow");
        assert!(!flow.bootstrap_status_active);
        assert_eq!(flow.bootstrap_progress, FlowBootstrapProgress::default());

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(workspace);
    }

    #[test]
    fn flow_turn_usage_tracks_latest_call_and_clears_on_next_call() {
        let (mut app, workspace, config_path) = test_app("catdesk-flow-turn-usage");

        app.record_flow(
            "stateless",
            &["tools/call:read".to_string()],
            FlowDirection::Forward,
        );
        app.apply_server_ui_event(ServerUiEvent::RecordFlow {
            flow_id: "stateless".into(),
            dashboard_session: None,
            events: vec!["tools/call:read".into()],
            direction: FlowDirection::Backward,
            turn_usage: Some(UsageSummary::for_call(None, 123, 45)),
        });

        let usage = app
            .flows
            .first()
            .and_then(|flow| flow.turn_usage.as_ref())
            .expect("missing turn usage");
        assert_eq!(usage.totals.tool_input_tokens, 123);
        assert_eq!(usage.totals.tool_output_tokens, 45);
        assert_eq!(usage.totals.total_tokens, 168);
        assert_eq!(usage.totals.tool_call_count, 1);
        assert_eq!(usage.estimate.unpriced_tokens, 168);

        app.record_flow(
            "stateless",
            &["tools/call:search".to_string()],
            FlowDirection::Forward,
        );
        assert!(
            app.flows
                .first()
                .expect("missing flow")
                .turn_usage
                .is_none()
        );

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(workspace);
    }

    #[test]
    fn record_flow_server_discover_activates_bootstrap_status() {
        let (mut app, workspace, config_path) = test_app("catdesk-flow-server-discover");

        app.record_flow(
            "stateless",
            &["server/discover".to_string()],
            FlowDirection::Forward,
        );

        let flow = app.flows.first().expect("missing flow");
        assert!(flow.bootstrap_status_active);
        assert_eq!(flow.bootstrap_progress, FlowBootstrapProgress::default());

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(workspace);
    }

    #[test]
    fn record_flow_bootstrap_event_keeps_bootstrap_status_active() {
        let (mut app, workspace, config_path) = test_app("catdesk-flow-bootstrap-event");

        app.record_flow(
            "stateless",
            &["server/discover".to_string()],
            FlowDirection::Forward,
        );
        app.record_flow(
            "stateless",
            &["server/discover".to_string()],
            FlowDirection::Backward,
        );
        app.record_flow(
            "stateless",
            &["tools/list".to_string()],
            FlowDirection::Forward,
        );

        let flow = app.flows.first().expect("missing flow");
        assert!(flow.bootstrap_status_active);

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(workspace);
    }

    fn bootstrap_widget(tool_name: &str) -> FlowBootstrapWidget {
        FlowBootstrapWidget {
            uri: format!("ui://widget/catdesk-dashboard.html?toolName={tool_name}"),
            tool_name: tool_name.to_string(),
            label: if tool_name == "catdesk_instruction" {
                "instruction".to_string()
            } else {
                tool_name.to_string()
            },
        }
    }

    fn record_successful_bootstrap_handshake(
        app: &mut AppState,
        widgets: Vec<FlowBootstrapWidget>,
    ) {
        app.record_flow(
            "stateless",
            &["server/discover".to_string()],
            FlowDirection::Forward,
        );
        app.record_bootstrap_discover_response("stateless", true);
        app.record_flow(
            "stateless",
            &["server/discover".to_string()],
            FlowDirection::Backward,
        );
        app.record_flow(
            "stateless",
            &["tools/list".to_string()],
            FlowDirection::Forward,
        );
        app.record_bootstrap_tools_list_response("stateless", true, widgets);
        app.record_flow(
            "stateless",
            &["tools/list".to_string()],
            FlowDirection::Backward,
        );
    }

    #[test]
    fn bootstrap_completes_from_runtime_advertised_widgets() {
        let (mut app, workspace, config_path) = test_app("catdesk-flow-bootstrap-widgets");
        let widgets = [
            "run_command",
            "start_command",
            "poll_command",
            "cancel_command",
            "catdesk_instruction",
            "read",
            "search",
            "write",
            "edit",
            "create_handoff",
            "delete",
        ]
        .map(bootstrap_widget)
        .to_vec();
        record_successful_bootstrap_handshake(&mut app, widgets.clone());

        for widget in &widgets {
            let event = format!("resources/read:{}", widget.tool_name);
            app.record_flow("stateless", &[event.clone()], FlowDirection::Forward);
            app.record_bootstrap_widget_read_response("stateless", &widget.tool_name, true);
            app.record_flow("stateless", &[event], FlowDirection::Backward);
        }

        let flow = app.flows.first().expect("missing flow");
        assert!(flow.bootstrap_status_active);
        assert!(flow.bootstrap_progress.is_complete());
        assert_eq!(flow.bootstrap_progress.expected_widgets, widgets);
        assert_eq!(flow.bootstrap_progress.loaded_widget_tool_names.len(), 11);

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(workspace);
    }

    #[test]
    fn bootstrap_widget_reads_can_complete_out_of_order() {
        let (mut app, workspace, config_path) = test_app("catdesk-flow-bootstrap-out-of-order");
        let widgets = ["read", "search", "edit"].map(bootstrap_widget).to_vec();
        record_successful_bootstrap_handshake(&mut app, widgets.clone());

        for widget in widgets.iter().rev() {
            app.record_bootstrap_widget_read_response("stateless", &widget.tool_name, true);
        }

        let flow = app.flows.first().expect("missing flow");
        assert!(flow.bootstrap_progress.is_complete());

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(workspace);
    }

    #[test]
    fn bootstrap_ignores_optional_rediscover_without_resetting_widgets() {
        let (mut app, workspace, config_path) =
            test_app("catdesk-flow-bootstrap-optional-rediscover");
        let widgets = ["run_command", "read"].map(bootstrap_widget).to_vec();
        record_successful_bootstrap_handshake(&mut app, widgets.clone());

        app.record_flow(
            "stateless",
            &["server/discover".to_string()],
            FlowDirection::Forward,
        );
        app.record_bootstrap_discover_response("stateless", true);
        app.record_flow(
            "stateless",
            &["server/discover".to_string()],
            FlowDirection::Backward,
        );

        let flow = app.flows.first().expect("missing flow");
        assert_eq!(flow.bootstrap_progress.expected_widgets, widgets);
        assert!(flow.bootstrap_progress.tools_list_complete);

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(workspace);
    }

    #[test]
    fn failed_widget_read_requires_successful_retry() {
        let (mut app, workspace, config_path) = test_app("catdesk-flow-bootstrap-read-retry");
        let widget = bootstrap_widget("read");
        record_successful_bootstrap_handshake(&mut app, vec![widget.clone()]);

        app.record_bootstrap_widget_read_response("stateless", &widget.tool_name, false);
        assert!(
            !app.flows
                .first()
                .expect("missing flow")
                .bootstrap_progress
                .is_complete()
        );

        app.record_bootstrap_widget_read_response("stateless", &widget.tool_name, true);
        assert!(
            app.flows
                .first()
                .expect("missing flow")
                .bootstrap_progress
                .is_complete()
        );

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(workspace);
    }

    #[test]
    fn widget_completion_uses_tool_name_identity_even_if_widget_uri_changes() {
        let (mut app, workspace, config_path) = test_app("catdesk-flow-bootstrap-tool-name");
        let mut widget = bootstrap_widget("read");
        widget.uri = "ui://widget/catdesk-dashboard.html?widgetRevision=2&tokenStatsLayout=right&toolName=read".to_string();
        record_successful_bootstrap_handshake(&mut app, vec![widget]);

        app.record_bootstrap_widget_read_response("stateless", "read", true);

        let flow = app.flows.first().expect("missing flow");
        assert!(flow.bootstrap_progress.is_complete());
        assert!(
            flow.bootstrap_progress
                .loaded_widget_tool_names
                .contains("read")
        );

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(workspace);
    }

    #[test]
    fn different_tool_name_does_not_complete_expected_widget() {
        let (mut app, workspace, config_path) = test_app("catdesk-flow-bootstrap-wrong-tool");
        let widget = bootstrap_widget("read");
        record_successful_bootstrap_handshake(&mut app, vec![widget]);

        app.record_bootstrap_widget_read_response("stateless", "search", true);

        let flow = app.flows.first().expect("missing flow");
        assert!(!flow.bootstrap_progress.is_complete());
        assert!(
            flow.bootstrap_progress
                .loaded_widget_tool_names
                .contains("search")
        );

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(workspace);
    }

    #[test]
    fn repeated_tools_list_drops_loaded_tools_that_are_no_longer_expected() {
        let (mut app, workspace, config_path) = test_app("catdesk-flow-bootstrap-refresh-tools");
        let widgets = ["read", "search"].map(bootstrap_widget).to_vec();
        record_successful_bootstrap_handshake(&mut app, widgets);
        app.record_bootstrap_widget_read_response("stateless", "search", true);

        app.record_bootstrap_tools_list_response("stateless", true, vec![bootstrap_widget("read")]);

        let flow = app.flows.first().expect("missing flow");
        assert_eq!(flow.bootstrap_progress.expected_widgets.len(), 1);
        assert!(flow.bootstrap_progress.loaded_widget_tool_names.is_empty());
        assert!(!flow.bootstrap_progress.is_complete());

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(workspace);
    }

    #[test]
    fn bootstrap_without_advertised_widgets_completes_after_tools_list() {
        let (mut app, workspace, config_path) = test_app("catdesk-flow-bootstrap-no-widgets");
        record_successful_bootstrap_handshake(&mut app, Vec::new());

        let flow = app.flows.first().expect("missing flow");
        assert!(flow.bootstrap_status_active);
        assert!(flow.bootstrap_progress.is_complete());
        assert!(flow.bootstrap_progress.expected_widgets.is_empty());

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(workspace);
    }

    #[test]
    fn record_flow_tool_call_after_discover_deactivates_bootstrap_status() {
        let (mut app, workspace, config_path) = test_app("catdesk-flow-tool-after-discover");

        app.record_flow(
            "stateless",
            &["server/discover".to_string()],
            FlowDirection::Forward,
        );
        app.record_flow(
            "stateless",
            &["tools/call:catdesk_instruction".to_string()],
            FlowDirection::Forward,
        );

        let flow = app.flows.first().expect("missing flow");
        assert!(!flow.bootstrap_status_active);
        assert!(flow.bootstrap_status_close_deadline_ms.is_none());

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(workspace);
    }

    #[test]
    fn record_flow_tool_call_after_close_does_not_reactivate_bootstrap_status() {
        let (mut app, workspace, config_path) = test_app("catdesk-flow-after-close");

        app.record_flow(
            "stateless",
            &["server/discover".to_string()],
            FlowDirection::Forward,
        );
        app.begin_flow_close("stateless");
        app.record_flow(
            "stateless",
            &["tools/call:run_command".to_string()],
            FlowDirection::Forward,
        );

        let flow = app.flows.first().expect("missing flow");
        assert!(!flow.bootstrap_status_active);

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(workspace);
    }
}
