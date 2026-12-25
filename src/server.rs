use axum::{
    Router,
    body::{Body, Bytes},
    extract::{Form, Path, Query, State},
    http::{HeaderMap, Method, Response, StatusCode, header},
    response::{IntoResponse, Json},
    routing::{any, delete, get, post},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, KeyInit, Mac};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::Sha256;
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::{Mutex, mpsc::UnboundedSender};

use crate::cloudflare::{PROBE_HEADER, PublicProbe};
use crate::command_jobs::CommandJobManager;
use crate::devtools::DevtoolsBridge;
use crate::instruction_model::{self, Selection};
use crate::mcp::{self, JsonRpcRequest, WIDGET_PAYLOAD_META_KEY};
use crate::state::{
    AgentsPathMode, FlowBootstrapWidget, FlowDirection, ServerUiEvent, SharedState, ShowDetailMode,
    TokenStatsLayout, UsageSummary, parse_seed_hex, save_agents_path_mode, save_show_detail_mode,
    save_token_stats_layout,
};
use crate::token_pricing::ModelRate;
use crate::workspace_router::{self, DashboardSessionKey};

const STATELESS_FLOW_ID: &str = "stateless";

fn write_tools_list_diagnostic(has_session: bool) -> std::io::Result<()> {
    let path = crate::state::user_home_dir()?
        .join(".catdesk")
        .join("router-diagnostic.log");
    append_tools_list_diagnostic(&path, has_session)
}

fn append_tools_list_diagnostic(path: &std::path::Path, has_session: bool) -> std::io::Result<()> {
    if let Some(directory) = path.parent() {
        fs::create_dir_all(directory)?;
    }
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    writeln!(file, "tools/list openai/session present={has_session}")
}

#[cfg(test)]
#[test]
fn tools_list_diagnostic_is_readable_and_omits_session_identifiers() {
    let path = std::env::temp_dir().join(format!(
        "catdesk-router-diagnostic-{}.log",
        uuid::Uuid::new_v4()
    ));
    append_tools_list_diagnostic(&path, true).expect("append true");
    append_tools_list_diagnostic(&path, false).expect("append false");
    let contents = fs::read_to_string(&path).expect("read diagnostic");
    assert_eq!(
        contents,
        "tools/list openai/session present=true\ntools/list openai/session present=false\n"
    );
    fs::remove_file(path).expect("remove diagnostic");
}

#[derive(Clone)]
struct ServerState {
    app: SharedState,
    devtools: Option<Arc<Mutex<DevtoolsBridge>>>,
    command_jobs: CommandJobManager,
    ui_events: UnboundedSender<ServerUiEvent>,
    instruction_gate: Arc<InstructionGate>,
    workspace_action_secret: Arc<[u8; 32]>,
}

struct InstructionGate {
    completed: AtomicBool,
    pending_other: Mutex<HashSet<Option<DashboardSessionKey>>>,
    session_rates: Mutex<HashMap<DashboardSessionKey, ModelRate>>,
}

impl InstructionGate {
    fn new(completed: bool) -> Self {
        Self {
            completed: AtomicBool::new(completed),
            pending_other: Mutex::new(HashSet::new()),
            session_rates: Mutex::new(HashMap::new()),
        }
    }

    async fn model_message(
        &self,
        session: Option<DashboardSessionKey>,
        selection: Selection<'_>,
    ) -> Option<&'static str> {
        match selection {
            Selection::Others => {
                self.pending_other.lock().await.insert(session);
                Some(instruction_model::OTHER_MODEL_RETRY_MESSAGE)
            }
            Selection::Unlisted { .. } if !self.pending_other.lock().await.contains(&session) => {
                Some(instruction_model::UNLISTED_MODEL_MESSAGE)
            }
            _ => None,
        }
    }

    async fn complete(&self, session: Option<DashboardSessionKey>, model_rate: Option<ModelRate>) {
        self.pending_other.lock().await.remove(&session);
        if let Some(session) = session {
            let mut rates = self.session_rates.lock().await;
            if let Some(rate) = model_rate {
                rates.insert(session, rate);
            } else {
                rates.remove(&session);
            }
        }
        self.completed.store(true, Ordering::Release);
    }

    async fn session_rate(&self, session: Option<DashboardSessionKey>) -> Option<ModelRate> {
        let key = session?;
        self.session_rates.lock().await.get(&key).copied()
    }
}

fn instruction_result_succeeded(result: &Value) -> bool {
    result.get("isError").and_then(Value::as_bool) != Some(true)
        && result
            .pointer("/structuredContent/toolName")
            .and_then(Value::as_str)
            == Some("catdesk_instruction")
        && result
            .pointer("/structuredContent/success")
            .and_then(Value::as_bool)
            == Some(true)
}

const WORKSPACE_ACTION_CAPABILITY_TTL_SECS: u64 = 24 * 60 * 60;

type HmacSha256 = Hmac<Sha256>;

#[derive(Debug, Serialize, Deserialize)]
struct WorkspaceActionCapability {
    session: String,
    binding_id: String,
    port: u16,
    path: String,
    expires_at: u64,
}

fn new_workspace_action_secret() -> Arc<[u8; 32]> {
    let mut secret = [0_u8; 32];
    rand::thread_rng().fill_bytes(&mut secret);
    Arc::new(secret)
}

fn unix_time_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn sign_workspace_action_capability(
    secret: &[u8],
    session: &str,
    binding_id: &str,
    port: u16,
    path: &str,
) -> Option<String> {
    let capability = WorkspaceActionCapability {
        session: session.to_string(),
        binding_id: binding_id.to_string(),
        port,
        path: path.to_string(),
        expires_at: unix_time_secs().saturating_add(WORKSPACE_ACTION_CAPABILITY_TTL_SECS),
    };
    let payload = serde_json::to_vec(&capability).ok()?;
    let payload = URL_SAFE_NO_PAD.encode(payload);
    let mut mac = HmacSha256::new_from_slice(secret).ok()?;
    mac.update(payload.as_bytes());
    let signature = URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
    Some(format!("{payload}.{signature}"))
}

fn verify_workspace_action_capability(
    secret: &[u8],
    token: &str,
    port: u16,
    path: &str,
) -> Result<WorkspaceActionCapability, &'static str> {
    let (payload, signature) = token.split_once('.').ok_or("invalid action capability")?;
    let signature = URL_SAFE_NO_PAD
        .decode(signature)
        .map_err(|_| "invalid action capability")?;
    let mut mac = HmacSha256::new_from_slice(secret).map_err(|_| "invalid action capability")?;
    mac.update(payload.as_bytes());
    mac.verify_slice(&signature)
        .map_err(|_| "invalid action capability")?;
    let payload = URL_SAFE_NO_PAD
        .decode(payload)
        .map_err(|_| "invalid action capability")?;
    let capability: WorkspaceActionCapability =
        serde_json::from_slice(&payload).map_err(|_| "invalid action capability")?;
    if capability.expires_at < unix_time_secs() {
        return Err("expired action capability");
    }
    if capability.port != port || capability.path != path || capability.session.is_empty() {
        return Err("action capability does not match this workspace action");
    }
    Ok(capability)
}

/// Build the axum router.
pub fn router(
    app_state: SharedState,
    devtools: Option<Arc<Mutex<DevtoolsBridge>>>,
    command_jobs: CommandJobManager,
    mcp_path: String,
    ui_events: UnboundedSender<ServerUiEvent>,
) -> Router {
    let state = ServerState {
        app: app_state,
        devtools,
        command_jobs,
        ui_events,
        instruction_gate: Arc::new(InstructionGate::new(false)),
        workspace_action_secret: new_workspace_action_secret(),
    };
    let secret_prefix = mcp_path
        .strip_suffix("/mcp")
        .expect("MCP path must end with /mcp");
    let health_path = secret_prefix.to_string();
    let archive_save_path = format!("{secret_prefix}/binagotchy/archive/{{folder}}/save");
    let partner_path = format!("{secret_prefix}/binagotchy/partner");
    let agents_path_mode = format!("{secret_prefix}/agents/path-mode");
    let agents_path_state = format!("{secret_prefix}/agents/path-state");
    let token_stats_layout = format!("{secret_prefix}/layout/token-stats");
    let show_detail_mode = format!("{secret_prefix}/layout/show-detail");
    let workspace_action_path = format!("{secret_prefix}/workspace/{{port}}/{{*path}}");

    Router::new()
        .route(&health_path, get(health))
        .route(
            &archive_save_path,
            post(post_save_binagotchy_folder).options(options_binagotchy_archive_save),
        )
        .route(
            &partner_path,
            post(post_binagotchy_partner)
                .delete(delete_binagotchy_partner)
                .options(options_binagotchy_partner),
        )
        .route(
            &agents_path_mode,
            post(post_agents_path_mode).options(options_agents_path_mode),
        )
        .route(
            &agents_path_state,
            get(get_agents_path_state).options(options_agents_path_state),
        )
        .route(
            &token_stats_layout,
            post(post_token_stats_layout).options(options_token_stats_layout),
        )
        .route(
            &show_detail_mode,
            post(post_show_detail_mode).options(options_show_detail_mode),
        )
        .route(&mcp_path, post(post_mcp_http))
        .route(&mcp_path, get(get_mcp))
        .route(&mcp_path, delete(delete_mcp))
        .route(&workspace_action_path, any(proxy_workspace_action))
        .with_state(state)
}

/// The probe has no access to tools or the real MCP URL. Unlike normal
/// discovery, it doesn't affect dashboards, session binding or usage.
pub(crate) fn with_cloudflare_probe(router: Router, probe: &PublicProbe) -> Router {
    let proof = axum::http::HeaderValue::from_str(&probe.proof).expect("UUID is a header value");
    router.route(
        &probe.path,
        post(move |headers: HeaderMap, Json(body): Json<Value>| async move {
            if body["method"] != "server/discover" {
                return StatusCode::NOT_FOUND.into_response();
            }
            if let Err(response) = validate_modern_request(&body, &headers) {
                return response;
            }
            let Ok(request) = serde_json::from_value::<JsonRpcRequest>(body) else {
                return StatusCode::BAD_REQUEST.into_response();
            };
            (
                [("cache-control", "no-store"), (PROBE_HEADER, proof.to_str().unwrap())],
                Json(mcp::handle_server_discover(&request, ShowDetailMode::Disable)),
            )
                .into_response()
        }),
    )
}

async fn proxy_workspace_action(
    State(s): State<ServerState>,
    Path((port, path)): Path<(u16, String)>,
    Query(query): Query<HashMap<String, String>>,
    method: Method,
    headers: HeaderMap,
    body: Bytes,
) -> Response<Body> {
    let Some(capability) = query.get("cap") else {
        return with_widget_action_cors(Response::builder())
            .status(StatusCode::FORBIDDEN)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({ "ok": false, "error": "missing action capability" }).to_string(),
            ))
            .unwrap();
    };
    let capability = match verify_workspace_action_capability(
        s.workspace_action_secret.as_ref(),
        capability,
        port,
        path.trim_start_matches('/'),
    ) {
        Ok(capability) => capability,
        Err(message) => {
            return with_widget_action_cors(Response::builder())
                .status(StatusCode::FORBIDDEN)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "ok": false, "error": message }).to_string(),
                ))
                .unwrap();
        }
    };

    let session = capability.session.clone();
    let registration = match tokio::task::spawn_blocking(move || {
        workspace_router::bound_session(&session)
    })
    .await
    {
        Ok(Ok(Some(binding)))
            if binding.registration.port == port
                && binding.binding_id == capability.binding_id
                && binding.instruction_completed =>
        {
            binding.registration
        }
        Ok(Ok(_)) => {
            return with_widget_action_cors(Response::builder())
                .status(StatusCode::FORBIDDEN)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "ok": false, "error": "action capability is no longer bound to this workspace" }).to_string(),
                ))
                .unwrap();
        }
        Ok(Err(message)) => {
            return with_widget_action_cors(Response::builder())
                .status(StatusCode::INTERNAL_SERVER_ERROR)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "ok": false, "error": message }).to_string(),
                ))
                .unwrap();
        }
        Err(error) => {
            return with_widget_action_cors(Response::builder())
                .status(StatusCode::INTERNAL_SERVER_ERROR)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "ok": false, "error": error.to_string() }).to_string(),
                ))
                .unwrap();
        }
    };

    let secret_prefix = {
        let app = s.app.lock().await;
        app.mcp_path()
            .strip_suffix("/mcp")
            .unwrap_or_default()
            .to_string()
    };
    let url = format!(
        "http://127.0.0.1:{}{}/{}",
        registration.port,
        secret_prefix,
        path.trim_start_matches('/')
    );
    let client = reqwest::Client::new();
    let mut request = client.request(method, url).body(body.to_vec());
    if let Some(content_type) = headers.get(header::CONTENT_TYPE) {
        request = request.header(header::CONTENT_TYPE, content_type);
    }

    let response = match request.send().await {
        Ok(response) => response,
        Err(error) => {
            return with_widget_action_cors(Response::builder())
                .status(StatusCode::BAD_GATEWAY)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "ok": false, "error": error.to_string() }).to_string(),
                ))
                .unwrap();
        }
    };

    let status = response.status();
    let response_headers = response.headers().clone();
    let bytes = match response.bytes().await {
        Ok(bytes) => bytes,
        Err(error) => {
            return with_widget_action_cors(Response::builder())
                .status(StatusCode::BAD_GATEWAY)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "ok": false, "error": error.to_string() }).to_string(),
                ))
                .unwrap();
        }
    };

    let mut builder = Response::builder().status(status.as_u16());
    for name in [
        header::CONTENT_TYPE,
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        header::ACCESS_CONTROL_ALLOW_METHODS,
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        header::CACHE_CONTROL,
    ] {
        if let Some(value) = response_headers.get(&name) {
            builder = builder.header(name, value);
        }
    }
    builder.body(Body::from(bytes)).unwrap()
}

fn with_widget_action_cors(
    mut builder: axum::http::response::Builder,
) -> axum::http::response::Builder {
    builder = builder.header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*");
    builder = builder.header(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        "GET, POST, DELETE, OPTIONS",
    );
    builder = builder.header(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        "content-type, ngrok-skip-browser-warning",
    );
    builder = builder.header(header::CACHE_CONTROL, "no-store");
    builder
}

fn jsonrpc_error_response(status: StatusCode, code: i64, msg: &str) -> Response<Body> {
    let body = serde_json::to_string(&json!({
        "jsonrpc": "2.0",
        "error": {"code": code, "message": msg}
    }))
    .unwrap();
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body))
        .unwrap()
}

fn modern_jsonrpc_error_response(
    status: StatusCode,
    id: Option<&Value>,
    code: i64,
    message: &str,
    data: Option<Value>,
) -> Response<Body> {
    let mut error = json!({ "code": code, "message": message });
    if let (Some(error_obj), Some(data)) = (error.as_object_mut(), data) {
        error_obj.insert("data".to_string(), data);
    }
    let body = json!({
        "jsonrpc": "2.0",
        "id": id.cloned().unwrap_or(Value::Null),
        "error": error,
    });
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

fn decode_mcp_name_header(value: &str) -> Result<String, String> {
    let Some(encoded) = value
        .strip_prefix("=?base64?")
        .and_then(|value| value.strip_suffix("?="))
    else {
        return Ok(value.to_string());
    };
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|error| format!("invalid base64 Mcp-Name header: {error}"))?;
    String::from_utf8(decoded).map_err(|error| format!("invalid UTF-8 Mcp-Name header: {error}"))
}

fn modern_request_name(body: &Value) -> Result<Option<&str>, &'static str> {
    let method = body
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let params = body.get("params").and_then(Value::as_object);
    match method {
        "tools/call" | "prompts/get" => params
            .and_then(|params| params.get("name"))
            .and_then(Value::as_str)
            .map(Some)
            .ok_or("request params.name must be a string"),
        "resources/read" => params
            .and_then(|params| params.get("uri"))
            .and_then(Value::as_str)
            .map(Some)
            .ok_or("request params.uri must be a string"),
        _ => Ok(None),
    }
}

fn validate_modern_request(body: &Value, headers: &HeaderMap) -> Result<(), Response<Body>> {
    let id = body.get("id");
    let params = body
        .get("params")
        .and_then(Value::as_object)
        .ok_or_else(|| {
            modern_jsonrpc_error_response(
                StatusCode::BAD_REQUEST,
                id,
                -32602,
                "Invalid params: modern MCP requests require params._meta",
                None,
            )
        })?;
    let meta = params
        .get("_meta")
        .and_then(Value::as_object)
        .ok_or_else(|| {
            modern_jsonrpc_error_response(
                StatusCode::BAD_REQUEST,
                id,
                -32602,
                "Invalid params: modern MCP requests require params._meta",
                None,
            )
        })?;
    let requested_version = meta
        .get("io.modelcontextprotocol/protocolVersion")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            modern_jsonrpc_error_response(
                StatusCode::BAD_REQUEST,
                id,
                -32602,
                "Invalid params: missing io.modelcontextprotocol/protocolVersion",
                None,
            )
        })?;
    if !meta
        .get("io.modelcontextprotocol/clientCapabilities")
        .is_some_and(Value::is_object)
    {
        return Err(modern_jsonrpc_error_response(
            StatusCode::BAD_REQUEST,
            id,
            -32602,
            "Invalid params: io.modelcontextprotocol/clientCapabilities must be an object",
            None,
        ));
    }
    if let Some(client_info) = meta.get("io.modelcontextprotocol/clientInfo") {
        let valid = client_info.as_object().is_some_and(|client_info| {
            client_info.get("name").is_some_and(Value::is_string)
                && client_info.get("version").is_some_and(Value::is_string)
        });
        if !valid {
            return Err(modern_jsonrpc_error_response(
                StatusCode::BAD_REQUEST,
                id,
                -32602,
                "Invalid params: io.modelcontextprotocol/clientInfo must contain string name and version",
                None,
            ));
        }
    }

    let header_version = headers
        .get("mcp-protocol-version")
        .and_then(|value| value.to_str().ok());
    if header_version != Some(requested_version) {
        return Err(modern_jsonrpc_error_response(
            StatusCode::BAD_REQUEST,
            id,
            -32020,
            "HeaderMismatch: MCP-Protocol-Version must match request _meta protocolVersion",
            Some(json!({
                "header": "MCP-Protocol-Version",
                "expected": requested_version,
                "actual": header_version,
            })),
        ));
    }
    if requested_version != mcp::MODERN_MCP_PROTOCOL_VERSION {
        return Err(modern_jsonrpc_error_response(
            StatusCode::BAD_REQUEST,
            id,
            -32022,
            "UnsupportedProtocolVersionError",
            Some(json!({
                "supported": [mcp::MODERN_MCP_PROTOCOL_VERSION],
                "requested": requested_version,
            })),
        ));
    }

    let method = body.get("method").and_then(Value::as_str).ok_or_else(|| {
        modern_jsonrpc_error_response(
            StatusCode::BAD_REQUEST,
            id,
            -32600,
            "Invalid request: method must be a string",
            None,
        )
    })?;
    let method_header = headers
        .get("mcp-method")
        .and_then(|value| value.to_str().ok());
    if method_header != Some(method) {
        return Err(modern_jsonrpc_error_response(
            StatusCode::BAD_REQUEST,
            id,
            -32020,
            "HeaderMismatch: Mcp-Method must match the JSON-RPC method",
            Some(json!({
                "header": "Mcp-Method",
                "expected": method,
                "actual": method_header,
            })),
        ));
    }

    let expected_name = modern_request_name(body).map_err(|message| {
        modern_jsonrpc_error_response(StatusCode::BAD_REQUEST, id, -32602, message, None)
    })?;
    if let Some(expected_name) = expected_name {
        let actual_name = headers
            .get("mcp-name")
            .and_then(|value| value.to_str().ok())
            .ok_or_else(|| {
                modern_jsonrpc_error_response(
                    StatusCode::BAD_REQUEST,
                    id,
                    -32020,
                    "HeaderMismatch: Mcp-Name is required for this method",
                    Some(json!({
                        "header": "Mcp-Name",
                        "expected": expected_name,
                        "actual": Value::Null,
                    })),
                )
            })?;
        let actual_name = decode_mcp_name_header(actual_name).map_err(|message| {
            modern_jsonrpc_error_response(
                StatusCode::BAD_REQUEST,
                id,
                -32020,
                &format!("HeaderMismatch: {message}"),
                None,
            )
        })?;
        if actual_name != expected_name {
            return Err(modern_jsonrpc_error_response(
                StatusCode::BAD_REQUEST,
                id,
                -32020,
                "HeaderMismatch: Mcp-Name must match the request name or URI",
                Some(json!({
                    "header": "Mcp-Name",
                    "expected": expected_name,
                    "actual": actual_name,
                })),
            ));
        }
    }

    Ok(())
}

fn request_id(req: &Value) -> String {
    req.get("id").map_or("-".into(), |v| match v {
        Value::String(s) => s.clone(),
        _ => v.to_string(),
    })
}

fn request_tool_name(req: &Value) -> Option<String> {
    req.get("params")
        .and_then(|v| v.get("name"))
        .and_then(Value::as_str)
        .map(|s| s.to_string())
}

fn request_tool_arguments(req: &Value) -> Option<&serde_json::Map<String, Value>> {
    req.get("params")
        .and_then(|v| v.get("arguments"))
        .and_then(Value::as_object)
}

fn flow_file_name(path: &str) -> Option<String> {
    let trimmed = path.trim();
    let trimmed = trimmed.trim_end_matches(|c| c == '/' || c == '\\');
    if trimmed.is_empty() {
        return None;
    }
    trimmed
        .rsplit(|c| c == '/' || c == '\\')
        .next()
        .filter(|name| !name.is_empty())
        .map(str::to_string)
}

fn flow_argument_summary(tool: &str, arguments: &serde_json::Map<String, Value>) -> Option<String> {
    if tool == "read" {
        let paths = arguments.get("paths")?.as_array()?;
        let first = flow_file_name(paths.first()?.as_str()?)?;
        return Some(match paths.len() {
            1 => first,
            count => format!("{first} +{}", count - 1),
        });
    }
    let (key, file_name_only) = match tool {
        "run_command" | "start_command" => ("command", false),
        "poll_command" | "cancel_command" => ("job_id", false),
        "write" | "edit" | "delete" => ("path", true),
        "search" => ("pattern", false),
        _ => return None,
    };
    let value = arguments.get(key)?.as_str()?;
    if file_name_only {
        return flow_file_name(value);
    }
    let compact = value.split_whitespace().collect::<Vec<_>>().join(" ");
    (!compact.is_empty()).then_some(compact)
}

fn request_resource_uri(req: &Value) -> Option<&str> {
    req.get("params")
        .and_then(|v| v.get("uri"))
        .and_then(Value::as_str)
}

fn query_param_value<'a>(uri: &'a str, key: &str) -> Option<&'a str> {
    let query = uri.split_once('?')?.1;
    query.split('&').find_map(|part| {
        let (param_key, param_value) = part.split_once('=')?;
        if param_key == key {
            Some(param_value)
        } else {
            None
        }
    })
}

fn resource_read_flow_label(req: &Value) -> String {
    let Some(uri) = request_resource_uri(req) else {
        return "resources/read:?".to_string();
    };
    if let Some(tool_name) = query_param_value(uri, "toolName").filter(|value| !value.is_empty()) {
        return format!("resources/read:{tool_name}");
    }
    "resources/read:base".to_string()
}

fn bootstrap_widgets_from_tools_list_response(response: &Value) -> Vec<FlowBootstrapWidget> {
    let Some(tools) = response
        .get("result")
        .and_then(|result| result.get("tools"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };

    tools
        .iter()
        .filter_map(|tool| {
            let tool_name = tool.get("name").and_then(Value::as_str)?;
            let uri = tool
                .get("_meta")
                .and_then(|meta| meta.get("openai/outputTemplate"))
                .and_then(Value::as_str)?;
            if !mcp::is_catdesk_widget_resource_uri(uri) {
                return None;
            }
            Some(FlowBootstrapWidget {
                uri: uri.to_string(),
                tool_name: tool_name.to_string(),
                label: if tool_name == "catdesk_instruction" {
                    "instruction".to_string()
                } else {
                    tool_name.to_string()
                },
            })
        })
        .collect()
}

fn request_flow_label(req: &Value) -> String {
    let method = req
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or("<invalid-method>");
    if method == "tools/call" {
        let tool = request_tool_name(req).unwrap_or_else(|| "?".into());
        if let Some(summary) = request_tool_arguments(req)
            .and_then(|arguments| flow_argument_summary(&tool, arguments))
        {
            return format!("tools/call:{tool} › {summary}");
        }
        return format!("tools/call:{tool}");
    }
    if method == "resources/read" {
        return resource_read_flow_label(req);
    }
    method.to_string()
}

fn truncate_log_text(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{prefix}…")
    } else {
        prefix
    }
}

fn summarize_tool_arguments(arguments: &serde_json::Map<String, Value>) -> String {
    let mut keys = arguments.keys().collect::<Vec<_>>();
    keys.sort();
    keys.into_iter()
        .map(|key| {
            let value = &arguments[key];
            match (key.as_str(), value) {
                (
                    "content" | "old_string" | "new_string" | "old_text" | "new_text",
                    Value::String(text),
                ) => format!("{key}=<{} chars>", text.chars().count()),
                ("edits", Value::Array(items)) => format!("edits=<{} items>", items.len()),
                (_, Value::String(text)) => {
                    let encoded = serde_json::to_string(text).unwrap_or_else(|_| "\"?\"".into());
                    format!("{key}={}", truncate_log_text(&encoded, 240))
                }
                (_, Value::Array(items)) => format!("{key}=<{} items>", items.len()),
                (_, Value::Object(object)) => format!("{key}=<{} fields>", object.len()),
                _ => format!("{key}={value}"),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn summarize_request(req: &Value) -> String {
    let method = req
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or("<invalid-method>");
    let id = request_id(req);
    match method {
        "server/discover" => {
            let meta = req.get("params").and_then(|params| params.get("_meta"));
            let protocol = meta
                .and_then(|meta| meta.get("io.modelcontextprotocol/protocolVersion"))
                .and_then(Value::as_str);
            let client_name = meta
                .and_then(|meta| meta.get("io.modelcontextprotocol/clientInfo"))
                .and_then(|client| client.get("name"))
                .and_then(Value::as_str);
            let client_version = meta
                .and_then(|meta| meta.get("io.modelcontextprotocol/clientInfo"))
                .and_then(|client| client.get("version"))
                .and_then(Value::as_str);
            let mut summary = format!("server/discover id={id}");
            if let Some(protocol) = protocol {
                summary.push_str(&format!(" protocol={protocol}"));
            }
            if let Some(client_name) = client_name {
                summary.push_str(&format!(" client={client_name}"));
                if let Some(client_version) = client_version {
                    summary.push('/');
                    summary.push_str(client_version);
                }
            }
            summary
        }
        "resources/read" => {
            let uri = request_resource_uri(req).unwrap_or("?");
            let tool = query_param_value(uri, "toolName").filter(|value| !value.is_empty());
            match tool {
                Some(tool) => format!("resources/read id={id} tool={tool} uri={uri}"),
                None => format!("resources/read id={id} uri={uri}"),
            }
        }
        "tools/call" => {
            let tool = request_tool_name(req).unwrap_or_else(|| "?".into());
            let arguments = request_tool_arguments(req)
                .map(summarize_tool_arguments)
                .unwrap_or_default();
            if arguments.is_empty() {
                format!("tools/call id={id} tool={tool}")
            } else {
                format!("tools/call id={id} tool={tool} args[{arguments}]")
            }
        }
        _ if id == "-" => method.to_string(),
        _ => format!("{method} id={id}"),
    }
}

fn response_id(resp: &Value) -> String {
    resp.get("id").map_or("-".into(), |v| match v {
        Value::String(s) => s.clone(),
        _ => v.to_string(),
    })
}

fn summarize_response(req: &Value, resp: &Value) -> String {
    let method = req
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or("<invalid-method>");
    let id = response_id(resp);
    if let Some(err) = resp.get("error") {
        let code = err.get("code").and_then(Value::as_i64).unwrap_or(-32000);
        let msg = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("Unknown error");
        let context = match method {
            "tools/call" => request_tool_name(req)
                .map(|tool| format!(" tool={tool}"))
                .unwrap_or_default(),
            "resources/read" => request_resource_uri(req)
                .map(|uri| {
                    let tool = query_param_value(uri, "toolName")
                        .filter(|value| !value.is_empty())
                        .map(|tool| format!(" tool={tool}"))
                        .unwrap_or_default();
                    format!("{tool} uri={uri}")
                })
                .unwrap_or_default(),
            _ => String::new(),
        };
        return format!(
            "{method} id={id}{context} error={code} message={}",
            truncate_log_text(msg, 240)
        );
    }
    let Some(result) = resp.get("result") else {
        return format!("{method} id={id} unknown");
    };
    match method {
        "server/discover" => {
            let versions = result
                .get("supportedVersions")
                .and_then(Value::as_array)
                .map(|versions| {
                    versions
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(",")
                })
                .unwrap_or_default();
            let mut capabilities = result
                .get("capabilities")
                .and_then(Value::as_object)
                .map(|object| object.keys().cloned().collect::<Vec<_>>())
                .unwrap_or_default();
            capabilities.sort();
            format!(
                "server/discover id={id} ok versions={} capabilities={}",
                if versions.is_empty() { "-" } else { &versions },
                if capabilities.is_empty() {
                    "-".to_string()
                } else {
                    capabilities.join(",")
                }
            )
        }
        "tools/list" => {
            let count = result
                .get("tools")
                .and_then(Value::as_array)
                .map(Vec::len)
                .unwrap_or(0);
            format!("tools/list id={id} ok tools={count}")
        }
        "resources/list" => {
            let count = result
                .get("resources")
                .and_then(Value::as_array)
                .map(Vec::len)
                .unwrap_or(0);
            format!("resources/list id={id} ok resources={count}")
        }
        "resources/read" => {
            let uri = request_resource_uri(req).unwrap_or("?");
            let tool = query_param_value(uri, "toolName").filter(|value| !value.is_empty());
            let contents = result
                .get("contents")
                .and_then(Value::as_array)
                .map(Vec::len)
                .unwrap_or(0);
            let chars = result
                .get("contents")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| item.get("text").and_then(Value::as_str))
                        .map(|text| text.chars().count())
                        .sum::<usize>()
                })
                .unwrap_or(0);
            match tool {
                Some(tool) => format!(
                    "resources/read id={id} ok tool={tool} contents={contents} textChars={chars}"
                ),
                None => format!("resources/read id={id} ok contents={contents} textChars={chars}"),
            }
        }
        "tools/call" => {
            let tool = request_tool_name(req).unwrap_or_else(|| "?".into());
            let structured = result.get("structuredContent");
            let success = structured
                .and_then(|value| value.get("success"))
                .and_then(Value::as_bool);
            let error_code = structured
                .and_then(|value| value.get("errorCode"))
                .and_then(Value::as_str);
            let is_error = result.get("isError").and_then(Value::as_bool) == Some(true);
            let mut fields = structured
                .and_then(Value::as_object)
                .map(|object| object.keys().cloned().collect::<Vec<_>>())
                .unwrap_or_default();
            fields.sort();
            let mut summary = format!("tools/call id={id} tool={tool}");
            if is_error {
                summary.push_str(" toolError=true");
            }
            if let Some(success) = success {
                summary.push_str(&format!(" success={success}"));
            }
            if let Some(error_code) = error_code {
                summary.push_str(&format!(" errorCode={error_code}"));
            }
            if !fields.is_empty() {
                summary.push_str(&format!(" fields={}", fields.join(",")));
            }
            summary
        }
        _ => format!("{method} id={id} ok"),
    }
}

fn extract_turn_token_usage(result: Option<&Value>) -> Option<(u64, u64)> {
    let usage = result
        .and_then(|value| value.get("_meta"))
        .and_then(Value::as_object)
        .and_then(|meta| meta.get(WIDGET_PAYLOAD_META_KEY))
        .and_then(Value::as_object)
        .and_then(|payload| payload.get("turnTokenUsage"))?;
    let tool_input_tokens = usage.get("inputTokens").and_then(Value::as_u64)?;
    let tool_output_tokens = usage.get("outputTokens").and_then(Value::as_u64)?;
    Some((tool_input_tokens, tool_output_tokens))
}

fn turn_token_usage_for_response(
    req: &JsonRpcRequest,
    result: Option<&Value>,
) -> Option<(u64, u64)> {
    let result = result?;
    Some(
        extract_turn_token_usage(Some(result))
            .unwrap_or_else(|| mcp::estimate_turn_token_counts(req, result)),
    )
}

fn attach_widget_usage(result: &mut Option<Value>, turn: &UsageSummary, history: &UsageSummary) {
    let Some(widget_payload) = result
        .as_mut()
        .and_then(|result| result.get_mut("_meta"))
        .and_then(|meta| meta.get_mut(WIDGET_PAYLOAD_META_KEY))
        .and_then(Value::as_object_mut)
    else {
        return;
    };
    for (key, usage) in [("turnTokenUsage", turn), ("historyTurnTokenUsage", history)] {
        widget_payload.insert(
            key.to_string(),
            mcp::widget_token_usage(
                usage.totals.tool_input_tokens,
                usage.totals.tool_output_tokens,
                usage.totals.total_tokens,
                usage.estimate,
            ),
        );
    }
    widget_payload.insert(
        "historyToolCallCount".to_string(),
        json!(history.totals.tool_call_count),
    );
}

// ── GET /<slug> — health ───────────────────────────────────

async fn health(State(s): State<ServerState>) -> Json<Value> {
    let app = s.app.lock().await;
    Json(json!({
        "status": "ok",
        "name": "CatDesk",
        "description": "MCP Tools for ChatGPT to control your computer and browser",
        "mode": app.mode.label(),
        "tool_mode": app.tool_mode.label(),
        "workspace": app.workspace_root,
        "workspaceCanonical": std::path::Path::new(&app.workspace_root)
            .canonicalize().unwrap_or_else(|_| std::path::PathBuf::from(&app.workspace_root))
            .to_string_lossy().to_string(),
        "tunnelProvider": app.tunnel_provider,
        "localOnly": app.local_only,
        "tunnelStatus": app.tunnel_status,
        "publicUrl": app.public_url,
        "tunnelError": app.tunnel_error,
        "router": app.workspace_router,
        "pid": std::process::id(),
    }))
}

fn build_workspace_action_url(
    public_action_base_url: Option<&str>,
    action_path: &str,
    capability: Option<(&[u8], &str, &str, u16)>,
) -> String {
    let Some(base) = public_action_base_url else {
        return String::new();
    };
    let url = format!("{base}/{action_path}");
    let Some((secret, session, binding_id, port)) = capability else {
        return url;
    };
    let Some(token) =
        sign_workspace_action_capability(secret, session, binding_id, port, action_path)
    else {
        return String::new();
    };
    format!("{url}?cap={token}")
}

fn rewrite_catdesk_instruction_action_urls(
    result: &mut Option<Value>,
    public_base_url: Option<&str>,
    mcp_path: &str,
    capability: Option<(&[u8], &str, &str, u16)>,
) {
    let Some(result_obj) = result.as_mut().and_then(Value::as_object_mut) else {
        return;
    };
    let Some(structured) = result_obj
        .get_mut("structuredContent")
        .and_then(Value::as_object_mut)
    else {
        return;
    };
    if structured.get("toolName").and_then(Value::as_str) != Some("catdesk_instruction") {
        return;
    }
    let Some(widget_payload) = result_obj
        .get_mut("_meta")
        .and_then(Value::as_object_mut)
        .and_then(|meta| meta.get_mut(WIDGET_PAYLOAD_META_KEY))
        .and_then(Value::as_object_mut)
    else {
        return;
    };

    let public_action_base_url = public_base_url
        .zip(mcp_path.strip_suffix("/mcp"))
        .map(|(base, secret_prefix)| format!("{base}{secret_prefix}"));
    let public_action_base_url = public_action_base_url.as_deref();
    let local_binagotchy_base = capability.is_none().then(|| {
        public_action_base_url
            .map(|base| format!("{base}/binagotchy"))
            .unwrap_or_default()
    });
    widget_payload.insert(
        "binagotchyApiBaseUrl".to_string(),
        json!(local_binagotchy_base.unwrap_or_default()),
    );
    widget_payload.insert(
        "binagotchyPartnerUrl".to_string(),
        json!(build_workspace_action_url(
            public_action_base_url,
            "binagotchy/partner",
            capability,
        )),
    );
    widget_payload.insert(
        "agentsPathModeUrl".to_string(),
        json!(build_workspace_action_url(
            public_action_base_url,
            "agents/path-mode",
            capability,
        )),
    );
    widget_payload.insert(
        "agentsPathStateUrl".to_string(),
        json!(build_workspace_action_url(
            public_action_base_url,
            "agents/path-state",
            capability,
        )),
    );
    widget_payload.insert(
        "tokenStatsLayoutUrl".to_string(),
        json!(build_workspace_action_url(
            public_action_base_url,
            "layout/token-stats",
            capability,
        )),
    );
    widget_payload.insert(
        "showDetailModeUrl".to_string(),
        json!(build_workspace_action_url(
            public_action_base_url,
            "layout/show-detail",
            capability,
        )),
    );

    if let Some(cards) = widget_payload
        .get_mut("binagotchyCards")
        .and_then(Value::as_array_mut)
    {
        for card in cards.iter_mut().filter_map(Value::as_object_mut) {
            let Some(folder) = card
                .get("folder")
                .and_then(Value::as_str)
                .map(str::to_string)
            else {
                continue;
            };
            card.insert(
                "saveFolderUrl".to_string(),
                json!(build_workspace_action_url(
                    public_action_base_url,
                    &format!("binagotchy/archive/{folder}/save"),
                    capability,
                )),
            );
            card.insert(
                "setPartnerUrl".to_string(),
                json!(build_workspace_action_url(
                    public_action_base_url,
                    "binagotchy/partner",
                    capability,
                )),
            );
        }
    }
}

fn attach_catdesk_instruction_actions(
    result: &mut Option<Value>,
    public_base_url: Option<&str>,
    mcp_path: &str,
    mascot_seed: u64,
    partner_binagotchy_seed: Option<&str>,
) {
    rewrite_catdesk_instruction_action_urls(result, public_base_url, mcp_path, None);
    let Some(result_obj) = result.as_mut().and_then(Value::as_object_mut) else {
        return;
    };
    let Some(structured) = result_obj
        .get_mut("structuredContent")
        .and_then(Value::as_object_mut)
    else {
        return;
    };
    let Some(tool_name) = structured.get("toolName").and_then(Value::as_str) else {
        return;
    };
    if tool_name != "catdesk_instruction" {
        return;
    }

    let Some(widget_payload) = result_obj
        .get_mut("_meta")
        .and_then(Value::as_object_mut)
        .and_then(|meta| meta.get_mut(WIDGET_PAYLOAD_META_KEY))
        .and_then(Value::as_object_mut)
    else {
        return;
    };

    widget_payload.insert(
        "partnerBinagotchySeed".to_string(),
        json!(partner_binagotchy_seed.unwrap_or("")),
    );
    widget_payload.insert(
        "widgetMascot".to_string(),
        json!(crate::mascot::build_widget_mascot(mascot_seed)),
    );

    if let Some(cards) = widget_payload
        .get_mut("binagotchyCards")
        .and_then(Value::as_array_mut)
    {
        for card in cards.iter_mut() {
            let Some(card_obj) = card.as_object_mut() else {
                continue;
            };
            let is_partner = partner_binagotchy_seed
                .zip(card_obj.get("seed").and_then(Value::as_str))
                .is_some_and(|(partner_seed, card_seed)| partner_seed == card_seed);
            card_obj.insert("isPartner".to_string(), json!(is_partner));
        }
    }
}

async fn post_save_binagotchy_folder(
    Path(folder): Path<String>,
    State(_s): State<ServerState>,
) -> Response<Body> {
    match crate::mascot::save_archived_binagotchy_folder(&folder) {
        Ok(saved_path) => with_widget_action_cors(Response::builder())
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "ok": true,
                    "folder": folder,
                    "savedPath": saved_path.to_string_lossy(),
                })
                .to_string(),
            ))
            .unwrap(),
        Err(error) => with_widget_action_cors(Response::builder())
            .status(StatusCode::BAD_REQUEST)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({ "ok": false, "error": error.to_string() }).to_string(),
            ))
            .unwrap(),
    }
}

async fn options_binagotchy_archive_save(
    Path(_folder): Path<String>,
    State(_s): State<ServerState>,
) -> Response<Body> {
    with_widget_action_cors(Response::builder())
        .status(StatusCode::NO_CONTENT)
        .body(Body::empty())
        .unwrap()
}

async fn options_binagotchy_partner(State(_s): State<ServerState>) -> Response<Body> {
    with_widget_action_cors(Response::builder())
        .status(StatusCode::NO_CONTENT)
        .body(Body::empty())
        .unwrap()
}

fn parse_agents_path_mode(value: &str) -> Option<AgentsPathMode> {
    match value.trim() {
        "default" => Some(AgentsPathMode::Default),
        "workspace" => Some(AgentsPathMode::Workspace),
        "catdesk" => Some(AgentsPathMode::Catdesk),
        "codex" => Some(AgentsPathMode::Codex),
        "disabled" => Some(AgentsPathMode::Disabled),
        _ => None,
    }
}

fn parse_token_stats_layout(value: &str) -> Option<TokenStatsLayout> {
    match value.trim() {
        "disable" => Some(TokenStatsLayout::Disable),
        "right" => Some(TokenStatsLayout::Right),
        "bottom" => Some(TokenStatsLayout::Bottom),
        _ => None,
    }
}

fn parse_show_detail_mode(value: &str) -> Option<ShowDetailMode> {
    match value.trim() {
        "disable" => Some(ShowDetailMode::Disable),
        "expanded" => Some(ShowDetailMode::Expanded),
        "collapsed" => Some(ShowDetailMode::Collapsed),
        _ => None,
    }
}

async fn post_agents_path_mode(
    State(s): State<ServerState>,
    Form(form): Form<HashMap<String, String>>,
) -> Response<Body> {
    let Some(mode_raw) = form.get("mode").map(String::as_str) else {
        return with_widget_action_cors(Response::builder())
            .status(StatusCode::BAD_REQUEST)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({ "ok": false, "error": "missing mode" }).to_string(),
            ))
            .unwrap();
    };
    let Some(mode) = parse_agents_path_mode(mode_raw) else {
        return with_widget_action_cors(Response::builder())
            .status(StatusCode::BAD_REQUEST)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({ "ok": false, "error": "invalid mode" }).to_string(),
            ))
            .unwrap();
    };

    let workspace_root = {
        let app = s.app.lock().await;
        app.workspace_root.clone()
    };

    if let Err(error) = save_agents_path_mode(mode) {
        return with_widget_action_cors(Response::builder())
            .status(StatusCode::INTERNAL_SERVER_ERROR)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({ "ok": false, "error": error.to_string() }).to_string(),
            ))
            .unwrap();
    }

    agents_state_response(&workspace_root)
}

async fn post_token_stats_layout(
    State(_s): State<ServerState>,
    Form(form): Form<HashMap<String, String>>,
) -> Response<Body> {
    let Some(layout_raw) = form.get("layout").map(String::as_str) else {
        return with_widget_action_cors(Response::builder())
            .status(StatusCode::BAD_REQUEST)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({ "ok": false, "error": "missing layout" }).to_string(),
            ))
            .unwrap();
    };
    let Some(layout) = parse_token_stats_layout(layout_raw) else {
        return with_widget_action_cors(Response::builder())
            .status(StatusCode::BAD_REQUEST)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({ "ok": false, "error": "invalid layout" }).to_string(),
            ))
            .unwrap();
    };

    if let Err(error) = save_token_stats_layout(layout) {
        return with_widget_action_cors(Response::builder())
            .status(StatusCode::INTERNAL_SERVER_ERROR)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({ "ok": false, "error": error.to_string() }).to_string(),
            ))
            .unwrap();
    }

    with_widget_action_cors(Response::builder())
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({
                "ok": true,
                "tokenStatsLayout": layout.as_str(),
            })
            .to_string(),
        ))
        .unwrap()
}

async fn post_show_detail_mode(
    State(s): State<ServerState>,
    Form(form): Form<HashMap<String, String>>,
) -> Response<Body> {
    let Some(mode_raw) = form.get("mode").map(String::as_str) else {
        return with_widget_action_cors(Response::builder())
            .status(StatusCode::BAD_REQUEST)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({ "ok": false, "error": "missing mode" }).to_string(),
            ))
            .unwrap();
    };
    let Some(mode) = parse_show_detail_mode(mode_raw) else {
        return with_widget_action_cors(Response::builder())
            .status(StatusCode::BAD_REQUEST)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({ "ok": false, "error": "invalid mode" }).to_string(),
            ))
            .unwrap();
    };

    if let Err(error) = save_show_detail_mode(mode) {
        return with_widget_action_cors(Response::builder())
            .status(StatusCode::INTERNAL_SERVER_ERROR)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({ "ok": false, "error": error.to_string() }).to_string(),
            ))
            .unwrap();
    }

    sync_show_detail_mode_state(&s, mode).await;

    with_widget_action_cors(Response::builder())
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({
                "ok": true,
                "showDetailMode": mode.as_str(),
            })
            .to_string(),
        ))
        .unwrap()
}

async fn sync_show_detail_mode_state(s: &ServerState, mode: ShowDetailMode) {
    let mut app = s.app.lock().await;
    app.show_detail_mode = mode;
}

async fn options_agents_path_mode(State(_s): State<ServerState>) -> Response<Body> {
    with_widget_action_cors(Response::builder())
        .status(StatusCode::NO_CONTENT)
        .body(Body::empty())
        .unwrap()
}

async fn options_token_stats_layout(State(_s): State<ServerState>) -> Response<Body> {
    with_widget_action_cors(Response::builder())
        .status(StatusCode::NO_CONTENT)
        .body(Body::empty())
        .unwrap()
}

async fn options_show_detail_mode(State(_s): State<ServerState>) -> Response<Body> {
    with_widget_action_cors(Response::builder())
        .status(StatusCode::NO_CONTENT)
        .body(Body::empty())
        .unwrap()
}

async fn get_agents_path_state(State(s): State<ServerState>) -> Response<Body> {
    let workspace_root = {
        let app = s.app.lock().await;
        app.workspace_root.clone()
    };
    agents_state_response(&workspace_root)
}

async fn options_agents_path_state(State(_s): State<ServerState>) -> Response<Body> {
    with_widget_action_cors(Response::builder())
        .status(StatusCode::NO_CONTENT)
        .body(Body::empty())
        .unwrap()
}

fn agents_state_response(workspace_root: &str) -> Response<Body> {
    let agents_state = match mcp::agents_widget_state_payload(workspace_root) {
        Ok(value) => value,
        Err(error) => {
            return with_widget_action_cors(Response::builder())
                .status(StatusCode::INTERNAL_SERVER_ERROR)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "ok": false, "error": error.to_string() }).to_string(),
                ))
                .unwrap();
        }
    };

    let mut payload = json!({ "ok": true });
    if let (Some(payload_obj), Some(agents_obj)) =
        (payload.as_object_mut(), agents_state.as_object())
    {
        for (key, value) in agents_obj {
            payload_obj.insert(key.clone(), value.clone());
        }
    }

    with_widget_action_cors(Response::builder())
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(payload.to_string()))
        .unwrap()
}

async fn post_binagotchy_partner(
    State(s): State<ServerState>,
    Form(form): Form<HashMap<String, String>>,
) -> Response<Body> {
    let Some(seed) = form
        .get("seed")
        .map(|value| value.trim().to_ascii_lowercase())
    else {
        return Response::builder()
            .status(StatusCode::BAD_REQUEST)
            .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({ "ok": false, "error": "missing seed" }).to_string(),
            ))
            .unwrap();
    };

    let parsed_seed = match parse_seed_hex(&seed) {
        Ok(value) => value,
        Err(error) => {
            return Response::builder()
                .status(StatusCode::BAD_REQUEST)
                .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "ok": false, "error": error.to_string() }).to_string(),
                ))
                .unwrap();
        }
    };

    let mut app = s.app.lock().await;
    app.partner_binagotchy_seed = Some(seed.clone());
    app.mascot_seed = parsed_seed;
    app.mascot = crate::mascot::build_workspace_mascot(parsed_seed);
    let widget_mascot = crate::mascot::build_widget_mascot(parsed_seed);
    if let Err(error) = app.persist_state() {
        return Response::builder()
            .status(StatusCode::INTERNAL_SERVER_ERROR)
            .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({ "ok": false, "error": error.to_string() }).to_string(),
            ))
            .unwrap();
    }

    Response::builder()
        .status(StatusCode::OK)
        .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({
                "ok": true,
                "seed": seed,
                "message": "partner updated",
                "widgetMascot": widget_mascot
            })
            .to_string(),
        ))
        .unwrap()
}

async fn delete_binagotchy_partner(State(s): State<ServerState>) -> Response<Body> {
    let random_seed = rand::random::<u64>();
    let random_seed_hex = format!("{random_seed:016x}");
    let mascot = crate::mascot::build_workspace_mascot(random_seed);
    let widget_mascot = crate::mascot::build_widget_mascot(random_seed);

    #[cfg(not(test))]
    if let Err(error) = crate::mascot::archive_startup_mascot(random_seed) {
        return with_widget_action_cors(Response::builder())
            .status(StatusCode::INTERNAL_SERVER_ERROR)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({ "ok": false, "error": error.to_string() }).to_string(),
            ))
            .unwrap();
    }

    let mut app = s.app.lock().await;
    app.partner_binagotchy_seed = None;
    app.mascot_seed = random_seed;
    app.mascot = mascot;
    if let Err(error) = app.persist_state() {
        return with_widget_action_cors(Response::builder())
            .status(StatusCode::INTERNAL_SERVER_ERROR)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({ "ok": false, "error": error.to_string() }).to_string(),
            ))
            .unwrap();
    }

    with_widget_action_cors(Response::builder())
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({
                "ok": true,
                "seed": random_seed_hex,
                "message": "partner reset",
                "widgetMascot": widget_mascot
            })
            .to_string(),
        ))
        .unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{AppState, Mode, ToolMode};
    use axum::body::to_bytes;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::{SystemTime, UNIX_EPOCH};
    use tokio::sync::{Mutex, mpsc::unbounded_channel};

    static WORKSPACE_ROUTING_TEST_MUTEX: Mutex<()> = Mutex::const_new(());

    fn mock_worker_health(workspace: &std::path::Path) -> Router {
        let workspace = workspace
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        Router::new().route(
            "/{slug}",
            get(move || {
                let workspace = workspace.clone();
                async move {
                    Json(json!({
                        "name": "CatDesk", "router": false,
                        "workspace": workspace, "workspaceCanonical": workspace,
                    "pid": std::process::id()
                    }))
                }
            }),
        )
    }

    #[tokio::test]
    async fn health_reports_background_router_tunnel_and_process_identity() {
        let root = unique_temp_path("catdesk-router-health-test");
        std::fs::create_dir_all(&root).unwrap();
        let mut app = AppState::new_for_test(
            3200,
            root.to_string_lossy().into_owned(),
            root.join("config.toml"),
        )
        .unwrap();
        app.workspace_router = true;
        app.tunnel_status = Some(crate::tunnel::TunnelStatus::Running);
        app.public_url = Some("https://example.ngrok.app".into());
        let (events, _rx) = unbounded_channel();
        let state = ServerState {
            app: Arc::new(Mutex::new(app)),
            devtools: None,
            command_jobs: CommandJobManager::new(),
            ui_events: events,
            instruction_gate: Arc::new(InstructionGate::new(false)),
            workspace_action_secret: new_workspace_action_secret(),
        };
        let Json(body) = health(State(state)).await;
        assert_eq!(body.get("router").and_then(Value::as_bool), Some(true));
        assert_eq!(body["tunnelProvider"], "ngrok");
        assert_eq!(body["tunnelStatus"], "running");
        assert_eq!(body["publicUrl"], "https://example.ngrok.app");
        assert!(body["tunnelError"].is_null());
        assert_eq!(
            body.get("pid").and_then(Value::as_u64),
            Some(std::process::id() as u64)
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn tool_flow_label_includes_selected_argument_summary() {
        let run_command = json!({
            "method": "tools/call",
            "params": {
                "name": "run_command",
                "arguments": { "command": "cargo   build\n--release" }
            }
        });
        assert_eq!(
            request_flow_label(&run_command),
            "tools/call:run_command › cargo build --release"
        );

        let read = json!({
            "method": "tools/call",
            "params": {
                "name": "read",
                "arguments": { "paths": ["src/widget/catdesk_dashboard.html"] }
            }
        });
        assert_eq!(
            request_flow_label(&read),
            "tools/call:read › catdesk_dashboard.html"
        );

        let edit = json!({
            "method": "tools/call",
            "params": {
                "name": "edit",
                "arguments": { "path": "src\\widget\\catdesk_dashboard.html" }
            }
        });
        assert_eq!(
            request_flow_label(&edit),
            "tools/call:edit › catdesk_dashboard.html"
        );

        let search = json!({
            "method": "tools/call",
            "params": {
                "name": "search",
                "arguments": { "pattern": "FLOW_ANIM_CELLS" }
            }
        });
        assert_eq!(
            request_flow_label(&search),
            "tools/call:search › FLOW_ANIM_CELLS"
        );
    }

    #[test]
    fn tool_flow_label_keeps_plain_name_for_unlisted_arguments() {
        let instruction = json!({
            "method": "tools/call",
            "params": {
                "name": "catdesk_instruction",
                "arguments": {}
            }
        });
        assert_eq!(
            request_flow_label(&instruction),
            "tools/call:catdesk_instruction"
        );
    }

    #[test]
    fn detailed_mcp_log_summaries_include_bootstrap_context() {
        let discover_request = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "server/discover",
            "params": {
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": mcp::MODERN_MCP_PROTOCOL_VERSION,
                    "io.modelcontextprotocol/clientCapabilities": {},
                    "io.modelcontextprotocol/clientInfo": {
                        "name": "ChatGPT",
                        "version": "test"
                    }
                }
            }
        });
        let discover_response = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": {
                "supportedVersions": [mcp::MODERN_MCP_PROTOCOL_VERSION],
                "capabilities": {"tools": {}, "resources": {}}
            }
        });
        assert_eq!(
            summarize_request(&discover_request),
            format!(
                "server/discover id=1 protocol={} client=ChatGPT/test",
                mcp::MODERN_MCP_PROTOCOL_VERSION
            )
        );
        assert_eq!(
            summarize_response(&discover_request, &discover_response),
            format!(
                "server/discover id=1 ok versions={} capabilities=resources,tools",
                mcp::MODERN_MCP_PROTOCOL_VERSION
            )
        );

        let resource_request = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "resources/read",
            "params": {
                "uri": "ui://widget/catdesk-dashboard.html?toolName=run_command"
            }
        });
        let resource_response = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "result": {
                "contents": [{"text": "hello", "mimeType": "text/html"}]
            }
        });
        assert_eq!(
            summarize_request(&resource_request),
            "resources/read id=2 tool=run_command uri=ui://widget/catdesk-dashboard.html?toolName=run_command"
        );
        assert_eq!(
            summarize_response(&resource_request, &resource_response),
            "resources/read id=2 ok tool=run_command contents=1 textChars=5"
        );
    }

    #[test]
    fn bootstrap_widget_discovery_uses_catdesk_output_templates_only() {
        let response = json!({
            "result": {
                "tools": [
                    {
                        "name": "read",
                        "_meta": {
                            "openai/outputTemplate": "ui://widget/catdesk-dashboard.html?widgetRevision=2&toolName=read"
                        }
                    },
                    {
                        "name": "catdesk_instruction",
                        "_meta": {
                            "openai/outputTemplate": "ui://widget/catdesk-dashboard.html?widgetRevision=2&toolName=catdesk_instruction"
                        }
                    },
                    {
                        "name": "browser_tool",
                        "_meta": {
                            "openai/outputTemplate": "ui://other/widget.html"
                        }
                    },
                    { "name": "plain_tool" }
                ]
            }
        });

        let widgets = bootstrap_widgets_from_tools_list_response(&response);
        assert_eq!(widgets.len(), 2);
        assert_eq!(widgets[0].tool_name, "read");
        assert_eq!(widgets[0].label, "read");
        assert_eq!(widgets[1].tool_name, "catdesk_instruction");
        assert_eq!(widgets[1].label, "instruction");
    }

    #[test]
    fn tool_log_summary_omits_large_payload_text() {
        let request = json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "write",
                "arguments": {
                    "path": "notes.txt",
                    "content": "very large body",
                    "create_dirs": true
                }
            }
        });
        let summary = summarize_request(&request);
        assert!(summary.contains("tool=write"));
        assert!(summary.contains("content=<15 chars>"));
        assert!(summary.contains("path=\"notes.txt\""));
        assert!(!summary.contains("very large body"));
    }

    fn unique_temp_path(prefix: &str) -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        std::env::temp_dir().join(format!("{prefix}-{unique}"))
    }

    #[tokio::test]
    async fn show_detail_mode_sync_updates_app_state() {
        let workspace_root = unique_temp_path("catdesk-show-detail-sync-workspace");
        let config_root = unique_temp_path("catdesk-show-detail-sync-config");
        let config_path = config_root.join("config.toml");
        std::fs::create_dir_all(&workspace_root).expect("create workspace");
        std::fs::create_dir_all(&config_root).expect("create config dir");

        let app = AppState::new_for_test(
            8787,
            workspace_root.to_string_lossy().into_owned(),
            config_path.clone(),
        )
        .expect("create app state");
        let app_state = Arc::new(Mutex::new(app));
        let (ui_tx, _ui_rx) = unbounded_channel();
        let server_state = ServerState {
            app: app_state.clone(),
            devtools: None,
            command_jobs: CommandJobManager::new(),
            ui_events: ui_tx,
            instruction_gate: Arc::new(InstructionGate::new(true)),
            workspace_action_secret: new_workspace_action_secret(),
        };

        sync_show_detail_mode_state(&server_state, ShowDetailMode::Disable).await;

        let app = app_state.lock().await;
        assert!(matches!(app.show_detail_mode, ShowDetailMode::Disable));
        drop(app);

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(workspace_root);
        let _ = std::fs::remove_dir_all(config_root);
    }

    #[tokio::test]
    async fn post_mcp_uses_app_state_show_detail_mode() {
        let workspace_root = unique_temp_path("catdesk-show-detail-runtime-workspace");
        let config_root = unique_temp_path("catdesk-show-detail-runtime-config");
        let config_path = config_root.join("config.toml");
        std::fs::create_dir_all(&workspace_root).expect("create workspace");
        std::fs::create_dir_all(&config_root).expect("create config dir");

        let mut app = AppState::new_for_test(
            8787,
            workspace_root.to_string_lossy().into_owned(),
            config_path.clone(),
        )
        .expect("create app state");
        app.show_detail_mode = ShowDetailMode::Disable;
        let app_state = Arc::new(Mutex::new(app));
        let (ui_tx, _ui_rx) = unbounded_channel();
        let server_state = ServerState {
            app: app_state,
            devtools: None,
            command_jobs: CommandJobManager::new(),
            ui_events: ui_tx,
            instruction_gate: Arc::new(InstructionGate::new(true)),
            workspace_action_secret: new_workspace_action_secret(),
        };

        let response = post_mcp(
            State(server_state),
            mcp_request_body("server/discover", json!({})),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("read discover response");
        let payload: Value = serde_json::from_slice(&body).expect("parse discover response");
        let capabilities = payload
            .get("result")
            .and_then(|result| result.get("capabilities"))
            .expect("missing discover capabilities");
        assert!(capabilities.get("tools").is_some());
        assert!(
            capabilities.get("resources").is_none(),
            "runtime MCP handling must use AppState show_detail_mode"
        );

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(workspace_root);
        let _ = std::fs::remove_dir_all(config_root);
    }

    #[tokio::test]
    async fn post_mcp_logs_request_before_response() {
        let workspace_root = unique_temp_path("catdesk-log-order-workspace");
        let config_root = unique_temp_path("catdesk-log-order-config");
        let config_path = config_root.join("config.toml");
        std::fs::create_dir_all(&workspace_root).expect("create workspace");
        std::fs::create_dir_all(&config_root).expect("create config dir");

        let app = AppState::new_for_test(
            8787,
            workspace_root.to_string_lossy().into_owned(),
            config_path.clone(),
        )
        .expect("create app state");
        let mcp_path = app.mcp_path();
        let app_state = Arc::new(Mutex::new(app));
        let (ui_tx, mut ui_rx) = unbounded_channel();
        let server_state = ServerState {
            app: app_state,
            devtools: None,
            command_jobs: CommandJobManager::new(),
            ui_events: ui_tx,
            instruction_gate: Arc::new(InstructionGate::new(true)),
            workspace_action_secret: new_workspace_action_secret(),
        };

        let mut request: Value = serde_json::from_slice(&mcp_request_body("server/discover", json!({}))).unwrap();
        request["params"]["_meta"]["openai/session"] = json!("log-session-test");
        let response = post_mcp(State(server_state), Bytes::from(serde_json::to_vec(&request).unwrap())).await;
        assert_eq!(response.status(), StatusCode::OK);

        let expected_session = Some(workspace_router::dashboard_session_key("log-session-test"));
        let mut messages = Vec::new();
        while let Ok(event) = ui_rx.try_recv() {
            if let ServerUiEvent::Log { message, dashboard_session, .. } = event {
                assert_eq!(dashboard_session, expected_session);
                messages.push(message);
            }
        }
        assert_eq!(messages.len(), 2);
        assert_eq!(
            messages[0],
            format!(
                "→ POST {mcp_path} server/discover id=req-mcp protocol={} client=catdesk-test/1.0.0",
                mcp::MODERN_MCP_PROTOCOL_VERSION
            )
        );
        assert_eq!(
            messages[1],
            format!(
                "← POST {mcp_path} server/discover id=req-mcp ok versions={} capabilities=resources,tools",
                mcp::MODERN_MCP_PROTOCOL_VERSION
            )
        );

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(workspace_root);
        let _ = std::fs::remove_dir_all(config_root);
    }

    #[tokio::test]
    async fn post_mcp_reports_runtime_widget_set_from_tools_list() {
        let workspace_root = unique_temp_path("catdesk-bootstrap-tools-workspace");
        let config_root = unique_temp_path("catdesk-bootstrap-tools-config");
        let config_path = config_root.join("config.toml");
        std::fs::create_dir_all(&workspace_root).expect("create workspace");
        std::fs::create_dir_all(&config_root).expect("create config dir");

        let mut app = AppState::new_for_test(
            8787,
            workspace_root.to_string_lossy().into_owned(),
            config_path.clone(),
        )
        .expect("create app state");
        app.tool_mode = ToolMode::MultiTools;
        let app_state = Arc::new(Mutex::new(app));
        let (ui_tx, mut ui_rx) = unbounded_channel();
        let server_state = ServerState {
            app: app_state,
            devtools: None,
            command_jobs: CommandJobManager::new(),
            ui_events: ui_tx,
            instruction_gate: Arc::new(InstructionGate::new(true)),
            workspace_action_secret: new_workspace_action_secret(),
        };

        let response = post_mcp(
            State(server_state),
            mcp_request_body("tools/list", json!({})),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);

        let mut tracked = None;
        while let Ok(event) = ui_rx.try_recv() {
            if let ServerUiEvent::RecordBootstrapToolsListResponse {
                success, widgets, ..
            } = event
            {
                tracked = Some((success, widgets));
            }
        }
        let (success, widgets) = tracked.expect("missing bootstrap tools/list event");
        assert!(success);
        assert_eq!(widgets.len(), 10);
        assert_eq!(
            widgets
                .iter()
                .map(|widget| widget.tool_name.as_str())
                .collect::<Vec<_>>(),
            vec![
                "run_command",
                "start_command",
                "poll_command",
                "cancel_command",
                "catdesk_instruction",
                "read",
                "search",
                "write",
                "edit",
                "delete",
            ]
        );
        assert!(widgets.iter().all(|widget| {
            widget.uri.contains("ui://widget/catdesk-dashboard.html")
                && widget
                    .uri
                    .contains(&format!("toolName={}", widget.tool_name))
        }));

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(workspace_root);
        let _ = std::fs::remove_dir_all(config_root);
    }

    #[tokio::test]
    async fn post_mcp_tracks_widget_read_by_tool_name_across_uri_variations() {
        let workspace_root = unique_temp_path("catdesk-bootstrap-read-workspace");
        let config_root = unique_temp_path("catdesk-bootstrap-read-config");
        let config_path = config_root.join("config.toml");
        std::fs::create_dir_all(&workspace_root).expect("create workspace");
        std::fs::create_dir_all(&config_root).expect("create config dir");

        let app = AppState::new_for_test(
            8787,
            workspace_root.to_string_lossy().into_owned(),
            config_path.clone(),
        )
        .expect("create app state");
        let app_state = Arc::new(Mutex::new(app));
        let (ui_tx, mut ui_rx) = unbounded_channel();
        let server_state = ServerState {
            app: app_state,
            devtools: None,
            command_jobs: CommandJobManager::new(),
            ui_events: ui_tx,
            instruction_gate: Arc::new(InstructionGate::new(true)),
            workspace_action_secret: new_workspace_action_secret(),
        };

        let response = post_mcp(
            State(server_state),
            mcp_request_body(
                "resources/read",
                json!({
                    "uri": "ui://widget/catdesk-dashboard.html?widgetRevision=999&tokenStatsLayout=bottom&toolName=read"
                }),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);

        let mut tracked = None;
        while let Ok(event) = ui_rx.try_recv() {
            if let ServerUiEvent::RecordBootstrapWidgetReadResponse {
                tool_name, success, ..
            } = event
            {
                tracked = Some((tool_name, success));
            }
        }
        let (tool_name, success) = tracked.expect("missing bootstrap resources/read event");
        assert!(success);
        assert_eq!(tool_name, "read");

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(workspace_root);
        let _ = std::fs::remove_dir_all(config_root);
    }

    fn tool_call_body(name: &str, arguments: Value) -> Bytes {
        mcp_request_body(
            "tools/call",
            json!({
                "name": name,
                "arguments": arguments,
            }),
        )
    }

    fn raw_mcp_request_body(method: &str, params: Value) -> Bytes {
        Bytes::from(
            serde_json::to_vec(&json!({
                "jsonrpc": "2.0",
                "id": "req-mcp",
                "method": method,
                "params": params,
            }))
            .expect("serialize MCP request"),
        )
    }

    fn mcp_request_body(method: &str, mut params: Value) -> Bytes {
        let params_obj = params
            .as_object_mut()
            .expect("modern test params must be an object");
        params_obj.insert(
            "_meta".to_string(),
            json!({
                "io.modelcontextprotocol/protocolVersion": mcp::MODERN_MCP_PROTOCOL_VERSION,
                "io.modelcontextprotocol/clientCapabilities": {},
                "io.modelcontextprotocol/clientInfo": {
                    "name": "catdesk-test",
                    "version": "1.0.0"
                }
            }),
        );
        raw_mcp_request_body(method, params)
    }

    fn modern_mcp_headers(method: &str, name: Option<&str>) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            "mcp-protocol-version",
            mcp::MODERN_MCP_PROTOCOL_VERSION.parse().unwrap(),
        );
        headers.insert("mcp-method", method.parse().unwrap());
        if let Some(name) = name {
            headers.insert("mcp-name", name.parse().unwrap());
        }
        headers
    }

    fn modern_mcp_headers_for_body(body: &Bytes) -> HeaderMap {
        let request: Value = serde_json::from_slice(body).expect("parse MCP request body");
        let method = request
            .get("method")
            .and_then(Value::as_str)
            .expect("missing MCP method");
        let name = modern_request_name(&request).expect("invalid modern request name");
        modern_mcp_headers(method, name)
    }

    async fn post_mcp(State(s): State<ServerState>, body: Bytes) -> Response<Body> {
        let headers = modern_mcp_headers_for_body(&body);
        post_mcp_inner(State(s), body, &headers, None).await
    }

    async fn post_mcp_json_with_show_detail_mode(
        server_state: &ServerState,
        body: Bytes,
        show_detail_mode: ShowDetailMode,
    ) -> Value {
        let headers = modern_mcp_headers_for_body(&body);
        let response = post_mcp_inner(
            State(server_state.clone()),
            body,
            &headers,
            Some(show_detail_mode),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("read MCP response body");
        serde_json::from_slice(&body).expect("parse MCP response")
    }

    #[tokio::test]
    async fn modern_2026_http_flow_validates_and_decorates_results() {
        let workspace_root = unique_temp_path("catdesk-modern-mcp-workspace");
        let config_root = unique_temp_path("catdesk-modern-mcp-config");
        let config_path = config_root.join("config.toml");
        std::fs::create_dir_all(&workspace_root).expect("create workspace");
        std::fs::create_dir_all(&config_root).expect("create config dir");

        let app = AppState::new_for_test(
            8787,
            workspace_root.to_string_lossy().into_owned(),
            config_path.clone(),
        )
        .expect("create app state");
        let app_state = Arc::new(Mutex::new(app));
        let (ui_tx, _ui_rx) = unbounded_channel();
        let server_state = ServerState {
            app: app_state,
            devtools: None,
            command_jobs: CommandJobManager::new(),
            ui_events: ui_tx,
            instruction_gate: Arc::new(InstructionGate::new(true)),
            workspace_action_secret: new_workspace_action_secret(),
        };

        let discover = post_mcp_http(
            State(server_state.clone()),
            modern_mcp_headers("server/discover", None),
            mcp_request_body("server/discover", json!({})),
        )
        .await;
        assert_eq!(discover.status(), StatusCode::OK);
        let discover_body = to_bytes(discover.into_body(), usize::MAX)
            .await
            .expect("read discover response");
        let discover_json: Value =
            serde_json::from_slice(&discover_body).expect("parse discover response");
        let discover_result = discover_json.get("result").expect("discover result");
        assert_eq!(
            discover_result
                .get("supportedVersions")
                .and_then(Value::as_array)
                .and_then(|versions| versions.first())
                .and_then(Value::as_str),
            Some(mcp::MODERN_MCP_PROTOCOL_VERSION)
        );
        assert_eq!(
            discover_result.get("resultType").and_then(Value::as_str),
            Some("complete")
        );
        assert_eq!(
            discover_result.get("ttlMs").and_then(Value::as_u64),
            Some(0)
        );
        assert_eq!(
            discover_result.get("cacheScope").and_then(Value::as_str),
            Some("private")
        );
        assert_eq!(
            discover_result
                .get("_meta")
                .and_then(|meta| meta.get("io.modelcontextprotocol/serverInfo"))
                .and_then(|server| server.get("name"))
                .and_then(Value::as_str),
            Some("catdesk")
        );

        let tools = post_mcp_http(
            State(server_state.clone()),
            modern_mcp_headers("tools/list", None),
            mcp_request_body("tools/list", json!({})),
        )
        .await;
        assert_eq!(tools.status(), StatusCode::OK);
        let tools_body = to_bytes(tools.into_body(), usize::MAX)
            .await
            .expect("read tools response");
        let tools_json: Value = serde_json::from_slice(&tools_body).expect("parse tools response");
        let tools_result = tools_json.get("result").expect("tools result");
        assert_eq!(
            tools_result.get("resultType").and_then(Value::as_str),
            Some("complete")
        );
        assert_eq!(tools_result.get("ttlMs").and_then(Value::as_u64), Some(0));
        assert_eq!(
            tools_result.get("cacheScope").and_then(Value::as_str),
            Some("private")
        );

        mcp::seed_router_devtools_tools_for_tests();
        server_state.app.lock().await.workspace_router = true;
        let router_tools = post_mcp_http(
            State(server_state.clone()),
            modern_mcp_headers("tools/list", None),
            mcp_request_body("tools/list", json!({})),
        )
        .await;
        assert_eq!(router_tools.status(), StatusCode::OK);
        let router_body = to_bytes(router_tools.into_body(), usize::MAX)
            .await
            .expect("read router tools response");
        let router_json: Value =
            serde_json::from_slice(&router_body).expect("parse router tools response");
        assert_eq!(router_json.get("id"), tools_json.get("id"));
        let router_result = router_json.get("result").expect("router tools result");
        for key in ["resultType", "ttlMs", "cacheScope", "_meta"] {
            assert_eq!(
                router_result.get(key),
                tools_result.get(key),
                "router tools/list must preserve the modern response field {key}"
            );
        }
        assert!(
            router_result["tools"]
                .as_array()
                .expect("router tools array")
                .iter()
                .any(|tool| tool["name"] == "navigate_page"),
            "router tools/list must include the connector-wide browser tools"
        );

        let mut read_result = json!({ "contents": [] });
        mcp::decorate_modern_result("resources/read", &mut read_result);
        assert_eq!(read_result.get("ttlMs").and_then(Value::as_u64), Some(0));
        assert_eq!(
            read_result.get("cacheScope").and_then(Value::as_str),
            Some("private")
        );

        let mut resource_list_result = json!({ "resources": [], "nextCursor": null });
        mcp::decorate_modern_result("resources/list", &mut resource_list_result);
        assert!(resource_list_result.get("nextCursor").is_none());

        let unknown = post_mcp_http(
            State(server_state.clone()),
            modern_mcp_headers("catdesk/unknown", None),
            mcp_request_body("catdesk/unknown", json!({})),
        )
        .await;
        assert_eq!(unknown.status(), StatusCode::NOT_FOUND);
        let unknown_body = to_bytes(unknown.into_body(), usize::MAX)
            .await
            .expect("read unknown response");
        let unknown_json: Value =
            serde_json::from_slice(&unknown_body).expect("parse unknown response");
        assert_eq!(
            unknown_json
                .get("error")
                .and_then(|error| error.get("code"))
                .and_then(Value::as_i64),
            Some(-32601)
        );

        let mut mismatched_headers = modern_mcp_headers("server/discover", None);
        mismatched_headers.insert("mcp-protocol-version", "1900-01-01".parse().unwrap());
        let mismatch = post_mcp_http(
            State(server_state),
            mismatched_headers,
            mcp_request_body("server/discover", json!({})),
        )
        .await;
        assert_eq!(mismatch.status(), StatusCode::BAD_REQUEST);
        let mismatch_body = to_bytes(mismatch.into_body(), usize::MAX)
            .await
            .expect("read mismatch response");
        let mismatch_json: Value =
            serde_json::from_slice(&mismatch_body).expect("parse mismatch response");
        assert_eq!(
            mismatch_json
                .get("error")
                .and_then(|error| error.get("code"))
                .and_then(Value::as_i64),
            Some(-32020)
        );

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(workspace_root);
        let _ = std::fs::remove_dir_all(config_root);
    }

    #[tokio::test]
    async fn workspace_router_discovery_keeps_widget_resources_consistent() {
        mcp::seed_router_devtools_tools_for_tests();
        let root = unique_temp_path("catdesk-router-widget-discovery");
        std::fs::create_dir_all(&root).expect("create test workspace");
        let mut app = AppState::new_for_test(
            8787,
            root.to_string_lossy().into_owned(),
            root.join("config.toml"),
        )
        .expect("create router app state");
        app.workspace_router = true;
        let (ui_tx, _ui_rx) = unbounded_channel();
        let server_state = ServerState {
            app: Arc::new(Mutex::new(app)),
            devtools: None,
            command_jobs: CommandJobManager::new(),
            ui_events: ui_tx,
            instruction_gate: Arc::new(InstructionGate::new(false)),
            workspace_action_secret: new_workspace_action_secret(),
        };

        for &mode in ShowDetailMode::all() {
            server_state.app.lock().await.show_detail_mode = mode;
            let widgets_enabled = mode != ShowDetailMode::Disable;
            let discover = post_mcp_json_with_show_detail_mode(
                &server_state,
                mcp_request_body("server/discover", json!({})),
                mode,
            )
            .await;
            assert_eq!(
                discover.pointer("/result/capabilities/resources").is_some(),
                widgets_enabled
            );

            let response = post_mcp_json_with_show_detail_mode(
                &server_state,
                mcp_request_body("tools/list", json!({})),
                mode,
            )
            .await;
            let tools = response["result"]["tools"]
                .as_array()
                .expect("router tools array");
            assert!(tools.iter().any(|tool| tool["name"] == "navigate_page"));
            let widget_uris: Vec<&str> = tools
                .iter()
                .filter_map(|tool| {
                    tool.pointer("/_meta/ui/resourceUri")
                        .and_then(Value::as_str)
                })
                .collect();
            assert_eq!(
                !widget_uris.is_empty(),
                widgets_enabled,
                "router tool widgets must match discovery capabilities for {mode:?}"
            );
            if !widgets_enabled {
                assert!(
                    tools
                        .iter()
                        .all(|tool| tool.pointer("/_meta/openai~1outputTemplate").is_none())
                );
            }

            let resources = post_mcp_json_with_show_detail_mode(
                &server_state,
                mcp_request_body("resources/list", json!({})),
                mode,
            )
            .await;
            assert_eq!(
                !resources["result"]["resources"]
                    .as_array()
                    .expect("router resources array")
                    .is_empty(),
                widgets_enabled
            );
            for uri in widget_uris {
                let resource = post_mcp_json_with_show_detail_mode(
                    &server_state,
                    mcp_request_body("resources/read", json!({"uri": uri})),
                    mode,
                )
                .await;
                assert!(resource.get("error").is_none(), "{resource}");
                assert_eq!(resource["result"]["contents"][0]["uri"], uri);
                assert_eq!(
                    resource["result"]["contents"][0]["mimeType"],
                    "text/html;profile=mcp-app"
                );
            }
        }

        std::fs::remove_dir_all(root).expect("remove test workspace");
    }

    #[tokio::test]
    async fn initialize_is_not_a_supported_catdesk_mcp_method() {
        let workspace_root = unique_temp_path("catdesk-no-initialize-workspace");
        let config_root = unique_temp_path("catdesk-no-initialize-config");
        let config_path = config_root.join("config.toml");
        std::fs::create_dir_all(&workspace_root).expect("create workspace");
        std::fs::create_dir_all(&config_root).expect("create config dir");

        let app = AppState::new_for_test(
            8787,
            workspace_root.to_string_lossy().into_owned(),
            config_path.clone(),
        )
        .expect("create app state");
        let app_state = Arc::new(Mutex::new(app));
        let (ui_tx, _ui_rx) = unbounded_channel();
        let server_state = ServerState {
            app: app_state,
            devtools: None,
            command_jobs: CommandJobManager::new(),
            ui_events: ui_tx,
            instruction_gate: Arc::new(InstructionGate::new(true)),
            workspace_action_secret: new_workspace_action_secret(),
        };

        let legacy_shape = post_mcp_http(
            State(server_state.clone()),
            HeaderMap::new(),
            raw_mcp_request_body(
                "initialize",
                json!({
                    "protocolVersion": "legacy-test",
                    "capabilities": {},
                    "clientInfo": {"name": "legacy-client", "version": "1.0.0"}
                }),
            ),
        )
        .await;
        assert_eq!(legacy_shape.status(), StatusCode::BAD_REQUEST);
        let legacy_body = to_bytes(legacy_shape.into_body(), usize::MAX)
            .await
            .expect("read legacy-shaped response");
        let legacy_json: Value =
            serde_json::from_slice(&legacy_body).expect("parse legacy-shaped response");
        assert_eq!(
            legacy_json
                .get("error")
                .and_then(|error| error.get("code"))
                .and_then(Value::as_i64),
            Some(-32602)
        );

        let modern_shape = post_mcp_http(
            State(server_state),
            modern_mcp_headers("initialize", None),
            mcp_request_body("initialize", json!({})),
        )
        .await;
        assert_eq!(modern_shape.status(), StatusCode::NOT_FOUND);
        let modern_body = to_bytes(modern_shape.into_body(), usize::MAX)
            .await
            .expect("read unsupported initialize response");
        let modern_json: Value =
            serde_json::from_slice(&modern_body).expect("parse unsupported initialize response");
        assert_eq!(
            modern_json
                .get("error")
                .and_then(|error| error.get("code"))
                .and_then(Value::as_i64),
            Some(-32601)
        );

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(workspace_root);
        let _ = std::fs::remove_dir_all(config_root);
    }

    #[test]
    fn flow_argument_summary_labels_batched_reads() {
        let one = json!({ "paths": ["src/config.py"] });
        let many = json!({ "paths": ["src/config.py", "src/loader.py", "src/errors.py"] });
        assert_eq!(
            flow_argument_summary("read", one.as_object().unwrap()).as_deref(),
            Some("config.py")
        );
        assert_eq!(
            flow_argument_summary("read", many.as_object().unwrap()).as_deref(),
            Some("config.py +2")
        );
    }

    #[test]
    fn modern_mcp_name_header_decodes_base64_sentinel() {
        let encoded = base64::engine::general_purpose::STANDARD.encode("測試 resource");
        assert_eq!(
            decode_mcp_name_header(&format!("=?base64?{encoded}?=")).as_deref(),
            Ok("測試 resource")
        );
    }

    #[tokio::test]
    async fn public_routes_require_secret_prefix() {
        let workspace_root = unique_temp_path("catdesk-route-guard");
        let config_root = unique_temp_path("catdesk-route-guard-config");
        let config_path = config_root.join("config.toml");
        std::fs::create_dir_all(&workspace_root).expect("create workspace");
        std::fs::create_dir_all(&config_root).expect("create config dir");

        let app = AppState::new_for_test(
            8787,
            workspace_root.to_string_lossy().into_owned(),
            config_path.clone(),
        )
        .expect("create app state");
        let app_state = Arc::new(Mutex::new(app));
        let (ui_tx, _ui_rx) = unbounded_channel();
        let router = router(
            app_state,
            None,
            CommandJobManager::new(),
            "/secret-slug/mcp".to_string(),
            ui_tx,
        );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test listener");
        let addr = listener.local_addr().expect("test listener address");
        let server = tokio::spawn(async move {
            axum::serve(listener, router)
                .await
                .expect("serve test router");
        });

        let client = reqwest::Client::new();
        let base = format!("http://{addr}");

        let unprefixed = [
            ("GET", "/"),
            ("GET", "/agents/path-state"),
            ("POST", "/agents/path-mode"),
            ("POST", "/layout/token-stats"),
            ("POST", "/layout/show-detail"),
            ("POST", "/binagotchy/partner"),
        ];
        for (method, path) in unprefixed {
            let request = match method {
                "GET" => client.get(format!("{base}{path}")),
                "POST" => client.post(format!("{base}{path}")),
                _ => unreachable!(),
            };
            let response = request.send().await.expect("send unprefixed request");
            assert_eq!(
                response.status(),
                reqwest::StatusCode::NOT_FOUND,
                "unprefixed route must be hidden: {method} {path}"
            );
        }

        let response = client
            .get(format!("{base}/secret-slug/agents/path-state"))
            .send()
            .await
            .expect("send prefixed request");
        assert_eq!(response.status(), reqwest::StatusCode::OK);

        server.abort();
        let _ = server.await;
        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(workspace_root);
        let _ = std::fs::remove_dir_all(config_root);
    }

    #[test]
    fn extract_turn_token_usage_reads_widget_payload_meta() {
        let result = json!({
            "structuredContent": {
                "schema": "catdesk.review.v1"
            },
            "_meta": {
                WIDGET_PAYLOAD_META_KEY: {
                    "schema": "catdesk.review.v1",
                    "turnTokenUsage": {
                        "inputTokens": 11,
                        "outputTokens": 22,
                        "totalTokens": 33
                    }
                }
            }
        });

        assert_eq!(extract_turn_token_usage(Some(&result)), Some((11, 22)));
    }

    #[test]
    fn turn_token_usage_falls_back_without_widget_payload() {
        let req = JsonRpcRequest {
            jsonrpc: "2.0".to_string(),
            id: Some(json!(1)),
            method: "tools/call".to_string(),
            params: json!({
                "name": "read",
                "arguments": { "path": "notes.txt" }
            }),
        };
        let result = json!({
            "content": [],
            "structuredContent": {
                "toolName": "read",
                "text": "hello"
            }
        });

        assert!(extract_turn_token_usage(Some(&result)).is_none());
        let (input_tokens, output_tokens) =
            turn_token_usage_for_response(&req, Some(&result)).expect("missing usage");
        assert!(input_tokens > 0);
        assert!(output_tokens > 0);
    }

    #[test]
    fn attach_widget_usage_sends_priced_subtotals_and_unpriced_tokens() {
        let mut result = Some(json!({
            "structuredContent": {
                "schema": "catdesk.review.v1"
            },
            "_meta": {
                "catdesk/widgetPayload": {
                    "schema": "catdesk.review.v1",
                    "turnTokenUsage": {
                        "inputTokens": 11,
                        "outputTokens": 22,
                        "totalTokens": 33
                    },
                    "toolCallCount": 4
                }
            }
        }));
        let turn = UsageSummary::for_call(None, 11, 22);
        let history = UsageSummary {
            totals: crate::state::UsageTotals {
                tool_input_tokens: 120,
                tool_output_tokens: 34,
                total_tokens: 154,
                tool_call_count: 7,
            },
            estimate: crate::token_pricing::UsageEstimate {
                usd: 0.012,
                unpriced_tokens: 33,
            },
        };

        attach_widget_usage(&mut result, &turn, &history);

        let structured = result
            .as_ref()
            .and_then(|value| value.get("structuredContent"))
            .expect("missing structuredContent");
        let widget_payload = result
            .as_ref()
            .and_then(|value| value.get("_meta"))
            .and_then(|meta| meta.get(WIDGET_PAYLOAD_META_KEY))
            .expect("missing widget payload");

        assert!(structured.get("historyTurnTokenUsage").is_none());
        assert!(structured.get("historyToolCallCount").is_none());
        assert_eq!(widget_payload["turnTokenUsage"]["estimatedUsd"], 0.0);
        assert_eq!(widget_payload["turnTokenUsage"]["unpricedTokens"], 33);
        assert_eq!(
            widget_payload["historyTurnTokenUsage"]["estimatedUsd"],
            0.012
        );
        assert_eq!(
            widget_payload["historyTurnTokenUsage"]["unpricedTokens"],
            33
        );
        assert_eq!(
            widget_payload
                .get("historyTurnTokenUsage")
                .and_then(|usage| usage.get("totalTokens"))
                .and_then(Value::as_u64),
            Some(154)
        );
        assert_eq!(
            widget_payload
                .get("historyToolCallCount")
                .and_then(Value::as_u64),
            Some(7)
        );
    }

    #[test]
    fn attach_catdesk_instruction_actions_injects_partner_and_urls() {
        let mut result = Some(json!({
            "structuredContent": {
                "schema": "catdesk.review.v1",
                "toolName": "catdesk_instruction"
            },
            "_meta": {
                WIDGET_PAYLOAD_META_KEY: {
                    "schema": "catdesk.review.v1",
                    "toolName": "catdesk_instruction",
                    "binagotchyCards": [{
                        "folder": "20260403T010203000Z_deadbeef",
                        "seed": "deadbeef"
                    }]
                }
            }
        }));

        attach_catdesk_instruction_actions(
            &mut result,
            Some("https://example.ngrok.app"),
            "/secret-slug/mcp",
            0xff,
            Some("deadbeef"),
        );

        let structured = result
            .as_ref()
            .and_then(|value| value.get("structuredContent"))
            .expect("missing structuredContent");
        let widget_payload = result
            .as_ref()
            .and_then(|value| value.get("_meta"))
            .and_then(|meta| meta.get(WIDGET_PAYLOAD_META_KEY))
            .expect("missing widget payload");
        let card = widget_payload
            .get("binagotchyCards")
            .and_then(Value::as_array)
            .and_then(|cards| cards.first())
            .expect("missing card");

        assert!(structured.get("binagotchyCards").is_none());
        assert!(structured.get("binagotchyApiBaseUrl").is_none());
        assert!(structured.get("partnerBinagotchySeed").is_none());
        assert_eq!(
            widget_payload
                .get("binagotchyApiBaseUrl")
                .and_then(Value::as_str),
            Some("https://example.ngrok.app/secret-slug/binagotchy")
        );
        assert_eq!(
            widget_payload
                .get("partnerBinagotchySeed")
                .and_then(Value::as_str),
            Some("deadbeef")
        );
        assert_eq!(
            widget_payload
                .get("agentsPathModeUrl")
                .and_then(Value::as_str),
            Some("https://example.ngrok.app/secret-slug/agents/path-mode")
        );
        assert_eq!(
            widget_payload
                .get("agentsPathStateUrl")
                .and_then(Value::as_str),
            Some("https://example.ngrok.app/secret-slug/agents/path-state")
        );
        assert_eq!(
            widget_payload
                .get("tokenStatsLayoutUrl")
                .and_then(Value::as_str),
            Some("https://example.ngrok.app/secret-slug/layout/token-stats")
        );
        assert_eq!(
            widget_payload
                .get("showDetailModeUrl")
                .and_then(Value::as_str),
            Some("https://example.ngrok.app/secret-slug/layout/show-detail")
        );
        assert!(widget_payload.get("widgetMascot").is_some());
        assert_eq!(card.get("isPartner").and_then(Value::as_bool), Some(true));
        assert_eq!(
            card.get("saveFolderUrl").and_then(Value::as_str),
            Some(
                "https://example.ngrok.app/secret-slug/binagotchy/archive/20260403T010203000Z_deadbeef/save"
            )
        );
        assert_eq!(
            card.get("setPartnerUrl").and_then(Value::as_str),
            Some("https://example.ngrok.app/secret-slug/binagotchy/partner")
        );
    }

    #[tokio::test]
    async fn background_command_survives_separate_stateless_http_requests() {
        let workspace_root = unique_temp_path("catdesk-post-mcp-command-job");
        let config_root = unique_temp_path("catdesk-post-mcp-command-job-config");
        let config_path = config_root.join("config.toml");
        std::fs::create_dir_all(&workspace_root).expect("create workspace");
        std::fs::create_dir_all(&config_root).expect("create config dir");

        let mut app = AppState::new_for_test(
            8787,
            workspace_root.to_string_lossy().into_owned(),
            config_path.clone(),
        )
        .expect("create app state");
        app.tool_mode = ToolMode::MultiTools;
        app.sandbox_enabled = false;
        let app_state = Arc::new(Mutex::new(app));
        let (ui_tx, _ui_rx) = unbounded_channel();
        let command_jobs = CommandJobManager::new();
        let server_state = ServerState {
            app: app_state,
            devtools: None,
            command_jobs: command_jobs.clone(),
            ui_events: ui_tx,
            instruction_gate: Arc::new(InstructionGate::new(true)),
            workspace_action_secret: new_workspace_action_secret(),
        };
        let command = if cfg!(windows) {
            "Start-Sleep -Milliseconds 250; Write-Output http-job-done"
        } else {
            "sleep 0.25; printf 'http-job-done\\n'"
        };

        let start_response = post_mcp(
            State(server_state.clone()),
            tool_call_body(
                "start_command",
                json!({ "command": command, "timeout": 5_000 }),
            ),
        )
        .await;
        assert_eq!(start_response.status(), StatusCode::OK);
        let start_body = to_bytes(start_response.into_body(), usize::MAX)
            .await
            .expect("read start response");
        let start_payload: Value =
            serde_json::from_slice(&start_body).expect("parse start response");
        let job_id = start_payload
            .get("result")
            .and_then(|result| result.get("structuredContent"))
            .and_then(|structured| structured.get("jobId"))
            .and_then(Value::as_str)
            .expect("start response job id")
            .to_string();

        let mut cursor = 0u64;
        let mut seen = String::new();
        let mut terminal = None;
        for _ in 0..20 {
            let poll_response = post_mcp(
                State(server_state.clone()),
                tool_call_body(
                    "poll_command",
                    json!({ "job_id": job_id, "after": cursor, "wait_ms": 250 }),
                ),
            )
            .await;
            assert_eq!(poll_response.status(), StatusCode::OK);
            let poll_body = to_bytes(poll_response.into_body(), usize::MAX)
                .await
                .expect("read poll response");
            let poll_payload: Value =
                serde_json::from_slice(&poll_body).expect("parse poll response");
            let structured = poll_payload
                .get("result")
                .and_then(|result| result.get("structuredContent"))
                .expect("poll structured content");
            if let Some(events) = structured.get("events").and_then(Value::as_array) {
                for event in events {
                    if let Some(text) = event.get("text").and_then(Value::as_str) {
                        seen.push_str(text);
                    }
                }
            }
            cursor = structured
                .get("nextCursor")
                .and_then(Value::as_u64)
                .unwrap_or(cursor);
            let state = structured.get("state").and_then(Value::as_str);
            let has_more = structured
                .get("hasMoreOutput")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if state == Some("succeeded") && !has_more {
                terminal = Some(poll_payload);
                break;
            }
        }

        let terminal = terminal.expect("background job did not finish across HTTP requests");
        let structured = terminal
            .get("result")
            .and_then(|result| result.get("structuredContent"))
            .expect("terminal structured content");
        assert_eq!(
            structured.get("state").and_then(Value::as_str),
            Some("succeeded")
        );
        assert_eq!(
            structured.get("commandSuccess").and_then(Value::as_bool),
            Some(true)
        );
        assert!(seen.contains("http-job-done"));

        command_jobs.cancel_all().await;
        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(workspace_root);
        let _ = std::fs::remove_dir_all(config_root);
    }

    #[tokio::test]
    async fn catdesk_instruction_unlocks_tools_until_process_restart() {
        let workspace_root = unique_temp_path("catdesk-instruction-gate-workspace");
        let config_root = unique_temp_path("catdesk-instruction-gate-config");
        let config_path = config_root.join("config.toml");
        std::fs::create_dir_all(&workspace_root).expect("create workspace");
        std::fs::create_dir_all(&config_root).expect("create config dir");
        std::fs::write(workspace_root.join("hello.txt"), "hello world\n").expect("write file");

        let app = AppState::new_for_test(
            8787,
            workspace_root.to_string_lossy().into_owned(),
            config_path.clone(),
        )
        .expect("create app state");
        let app_state = Arc::new(Mutex::new(app));
        let (ui_tx, _ui_rx) = unbounded_channel();
        let instruction_gate = Arc::new(InstructionGate::new(false));
        let server_state = ServerState {
            app: app_state,
            devtools: None,
            command_jobs: CommandJobManager::new(),
            ui_events: ui_tx,
            instruction_gate: instruction_gate.clone(),
            workspace_action_secret: new_workspace_action_secret(),
        };

        let blocked_response = post_mcp(
            State(server_state.clone()),
            tool_call_body("read", json!({ "paths": ["hello.txt"] })),
        )
        .await;
        assert_eq!(blocked_response.status(), StatusCode::OK);
        let blocked_body = to_bytes(blocked_response.into_body(), usize::MAX)
            .await
            .expect("read blocked response body");
        let blocked_payload: Value =
            serde_json::from_slice(&blocked_body).expect("parse blocked response");
        assert_eq!(
            blocked_payload
                .get("result")
                .and_then(|result| result.get("isError"))
                .and_then(Value::as_bool),
            None
        );
        assert_eq!(
            blocked_payload
                .get("result")
                .and_then(|result| result.get("structuredContent"))
                .and_then(|structured| structured.get("success"))
                .and_then(Value::as_bool),
            Some(false)
        );
        assert_eq!(
            blocked_payload
                .get("result")
                .and_then(|result| result.get("structuredContent"))
                .and_then(|structured| structured.get("errorCode"))
                .and_then(Value::as_str),
            Some("CATDESK_INSTRUCTION_REQUIRED")
        );
        assert!(!instruction_gate.completed.load(Ordering::Acquire));

        let instruction_response = post_mcp(
            State(server_state.clone()),
            tool_call_body(
                "catdesk_instruction",
                json!({"model_id": "unknown", "variant": "unknown", "environment": "chat"}),
            ),
        )
        .await;
        assert_eq!(instruction_response.status(), StatusCode::OK);
        let instruction_body = to_bytes(instruction_response.into_body(), usize::MAX)
            .await
            .expect("read instruction response body");
        let instruction_payload: Value =
            serde_json::from_slice(&instruction_body).expect("parse instruction response");
        assert_ne!(
            instruction_payload
                .get("result")
                .and_then(|result| result.get("isError"))
                .and_then(Value::as_bool),
            Some(true)
        );
        assert!(instruction_gate.completed.load(Ordering::Acquire));

        let allowed_response = post_mcp(
            State(server_state),
            tool_call_body("read", json!({ "paths": ["hello.txt"] })),
        )
        .await;
        assert_eq!(allowed_response.status(), StatusCode::OK);
        let allowed_body = to_bytes(allowed_response.into_body(), usize::MAX)
            .await
            .expect("read allowed response body");
        let allowed_payload: Value =
            serde_json::from_slice(&allowed_body).expect("parse allowed response");
        assert_eq!(
            allowed_payload
                .get("result")
                .and_then(|result| result.get("structuredContent"))
                .and_then(|structured| structured.pointer("/files/0/text"))
                .and_then(Value::as_str),
            Some("hello world\n")
        );

        let _ = std::fs::remove_file(workspace_root.join("hello.txt"));
        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(workspace_root);
        let _ = std::fs::remove_dir_all(config_root);
    }

    #[tokio::test]
    async fn disabled_show_detail_mode_hides_widgets_across_mcp_flow() {
        let workspace_root = unique_temp_path("catdesk-disable-mcp-flow-workspace");
        let config_root = unique_temp_path("catdesk-disable-mcp-flow-config");
        let config_path = config_root.join("config.toml");
        std::fs::create_dir_all(&workspace_root).expect("create workspace");
        std::fs::create_dir_all(&config_root).expect("create config dir");
        std::fs::write(workspace_root.join("hello.txt"), "hello world\n")
            .expect("write workspace file");

        let app = AppState::new_for_test(
            8787,
            workspace_root.to_string_lossy().into_owned(),
            config_path.clone(),
        )
        .expect("create app state");
        let app_state = Arc::new(Mutex::new(app));
        let (ui_tx, _ui_rx) = unbounded_channel();
        let instruction_gate = Arc::new(InstructionGate::new(false));
        let server_state = ServerState {
            app: app_state.clone(),
            devtools: None,
            command_jobs: CommandJobManager::new(),
            ui_events: ui_tx,
            instruction_gate: instruction_gate.clone(),
            workspace_action_secret: new_workspace_action_secret(),
        };

        let discover = post_mcp_json_with_show_detail_mode(
            &server_state,
            mcp_request_body("server/discover", json!({})),
            ShowDetailMode::Disable,
        )
        .await;
        let capabilities = discover
            .get("result")
            .and_then(|result| result.get("capabilities"))
            .expect("missing discover capabilities");
        assert!(capabilities.get("tools").is_some());
        assert!(
            capabilities.get("resources").is_none(),
            "Disable must not advertise resources during discovery"
        );

        let tools_list = post_mcp_json_with_show_detail_mode(
            &server_state,
            mcp_request_body("tools/list", json!({})),
            ShowDetailMode::Disable,
        )
        .await;
        let tools = tools_list
            .get("result")
            .and_then(|result| result.get("tools"))
            .and_then(Value::as_array)
            .expect("missing tools");
        assert!(!tools.is_empty());
        for tool in tools {
            assert!(
                tool.get("_meta")
                    .and_then(|meta| meta.get("openai/outputTemplate"))
                    .is_none(),
                "Disable must not advertise a Widget output template"
            );
        }

        let blocked = post_mcp_json_with_show_detail_mode(
            &server_state,
            tool_call_body("read", json!({ "paths": ["hello.txt"] })),
            ShowDetailMode::Disable,
        )
        .await;
        assert_eq!(
            blocked
                .get("result")
                .and_then(|result| result.get("structuredContent"))
                .and_then(|structured| structured.get("errorCode"))
                .and_then(Value::as_str),
            Some("CATDESK_INSTRUCTION_REQUIRED")
        );
        assert!(
            blocked
                .get("result")
                .and_then(|result| result.get("_meta"))
                .and_then(|meta| meta.get(WIDGET_PAYLOAD_META_KEY))
                .is_none()
        );

        let instruction = post_mcp_json_with_show_detail_mode(
            &server_state,
            tool_call_body(
                "catdesk_instruction",
                json!({"model_id": "unknown", "variant": "unknown", "environment": "chat"}),
            ),
            ShowDetailMode::Disable,
        )
        .await;
        assert!(
            instruction
                .get("result")
                .and_then(|result| result.get("structuredContent"))
                .and_then(|structured| structured.get("instructionText"))
                .and_then(Value::as_str)
                .is_some()
        );
        assert!(
            instruction
                .get("result")
                .and_then(|result| result.get("_meta"))
                .and_then(|meta| meta.get(WIDGET_PAYLOAD_META_KEY))
                .is_none()
        );
        assert!(instruction_gate.completed.load(Ordering::Acquire));

        let allowed = post_mcp_json_with_show_detail_mode(
            &server_state,
            tool_call_body("read", json!({ "paths": ["hello.txt"] })),
            ShowDetailMode::Disable,
        )
        .await;
        assert_eq!(
            allowed
                .get("result")
                .and_then(|result| result.get("structuredContent"))
                .and_then(|structured| structured.pointer("/files/0/text"))
                .and_then(Value::as_str),
            Some("hello world\n")
        );
        assert!(
            allowed
                .get("result")
                .and_then(|result| result.get("_meta"))
                .and_then(|meta| meta.get(WIDGET_PAYLOAD_META_KEY))
                .is_none()
        );

        let resources_list = post_mcp_json_with_show_detail_mode(
            &server_state,
            mcp_request_body("resources/list", json!({})),
            ShowDetailMode::Disable,
        )
        .await;
        assert_eq!(
            resources_list
                .get("result")
                .and_then(|result| result.get("resources"))
                .and_then(Value::as_array)
                .map(Vec::len),
            Some(0)
        );

        let resources_read = post_mcp_json_with_show_detail_mode(
            &server_state,
            mcp_request_body(
                "resources/read",
                json!({ "uri": "ui://widget/catdesk-dashboard.html" }),
            ),
            ShowDetailMode::Disable,
        )
        .await;
        assert_eq!(
            resources_read
                .get("error")
                .and_then(|error| error.get("code"))
                .and_then(Value::as_i64),
            Some(-32602)
        );

        let app = app_state.lock().await;
        let usage = app.all_time_usage_totals();
        assert!(usage.total_tokens > 0);
        assert_eq!(usage.tool_call_count, 3);
        assert_eq!(app.session_usage.totals, usage);
        drop(app);

        let _ = std::fs::remove_file(workspace_root.join("hello.txt"));
        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(workspace_root);
        let _ = std::fs::remove_dir_all(config_root);
    }

    #[tokio::test]
    async fn post_mcp_accumulates_usage_from_widget_payload_meta() {
        let workspace_root = unique_temp_path("catdesk-post-mcp-workspace");
        let config_root = unique_temp_path("catdesk-post-mcp-config");
        let config_path = config_root.join("config.toml");
        std::fs::create_dir_all(&workspace_root).expect("create workspace");
        std::fs::create_dir_all(&config_root).expect("create config dir");
        std::fs::write(workspace_root.join("hello.txt"), "hello world\n").expect("write file");

        let mut app = AppState::new_for_test(
            8787,
            workspace_root.to_string_lossy().into_owned(),
            config_path.clone(),
        )
        .expect("create app state");
        app.mode = Mode::Both;
        app.tool_mode = ToolMode::MultiTools;
        let app_state = Arc::new(Mutex::new(app));
        let (ui_tx, _ui_rx) = unbounded_channel();
        let server_state = ServerState {
            app: app_state.clone(),
            devtools: None,
            command_jobs: CommandJobManager::new(),
            ui_events: ui_tx,
            instruction_gate: Arc::new(InstructionGate::new(true)),
            workspace_action_secret: new_workspace_action_secret(),
        };

        let response = post_mcp(
            State(server_state),
            tool_call_body("run_command", json!({ "command": "find ." })),
        )
        .await;

        assert_eq!(response.status(), StatusCode::OK);

        let body = to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("read response body");
        let payload: Value = serde_json::from_slice(&body).expect("parse json body");

        let widget_payload = payload
            .get("result")
            .and_then(|result| result.get("_meta"))
            .and_then(|meta| meta.get(WIDGET_PAYLOAD_META_KEY))
            .expect("missing widget payload");
        let history_usage = widget_payload
            .get("historyTurnTokenUsage")
            .expect("missing history usage");
        assert!(
            history_usage
                .get("totalTokens")
                .and_then(Value::as_u64)
                .expect("history total tokens")
                > 0
        );
        assert_eq!(
            widget_payload
                .get("historyToolCallCount")
                .and_then(Value::as_u64),
            Some(1)
        );

        let app = app_state.lock().await;
        let all_time_usage = app.all_time_usage_totals();
        assert!(all_time_usage.total_tokens > 0);
        assert_eq!(all_time_usage.tool_call_count, 1);
        assert_eq!(app.session_usage.totals, all_time_usage);
        assert!(matches!(app.mode, Mode::Both));
        assert!(matches!(app.tool_mode, ToolMode::MultiTools));
        drop(app);

        let _ = std::fs::remove_file(workspace_root.join("hello.txt"));
        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(workspace_root);
        let _ = std::fs::remove_dir_all(config_root);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn workspace_router_forwards_tool_calls_to_bound_worker() {
        let _routing_guard = WORKSPACE_ROUTING_TEST_MUTEX.lock().await;
        let worker_workspace = unique_temp_path("catdesk-workspace-route-worker");
        let router_workspace = unique_temp_path("catdesk-workspace-route-router");
        let config_root = unique_temp_path("catdesk-workspace-route-config");
        let config_path = config_root.join("config.toml");
        std::fs::create_dir_all(&worker_workspace).expect("create worker workspace");
        std::fs::create_dir_all(&router_workspace).expect("create router workspace");
        std::fs::create_dir_all(&config_root).expect("create config root");

        let worker_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind worker");
        let worker_port = worker_listener.local_addr().expect("worker addr").port();
        let worker_app = mock_worker_health(&worker_workspace).fallback(post(
            |Json(req): Json<Value>| async move {
                let name = req.pointer("/params/name");
                let failed = req.get("id").and_then(Value::as_str) == Some("failed-instruction");
                Json(json!({
                    "jsonrpc": "2.0",
                    "id": req["id"],
                    "result": {
                        "isError": failed,
                        "structuredContent": {
                            "toolName": name,
                            "instructionText": "worker instruction",
                            "success": !failed,
                            "workspaceRoot": "/tmp/worker"
                        },
                        "_meta": {
                            WIDGET_PAYLOAD_META_KEY: {
                                "agentsPathStateUrl": "",
                                "binagotchyCards": [{
                                    "folder": "20260925T000000000Z_deadbeef",
                                    "seed": "deadbeef"
                                }]
                            }
                        }
                    }
                }))
            },
        ));
        let worker_task = tokio::spawn(async move {
            axum::serve(worker_listener, worker_app)
                .await
                .expect("serve worker");
        });

        // Allow the mock HTTP server to begin accepting requests before its
        // synchronous registration health probe runs.
        tokio::task::yield_now().await;
        workspace_router::register_workspace(&worker_workspace.to_string_lossy(), worker_port)
            .expect("register worker");

        let mut app = AppState::new_for_test(
            8787,
            router_workspace.to_string_lossy().into_owned(),
            config_path.clone(),
        )
        .expect("create router app state");
        app.workspace_router = true;
        app.public_url = Some("https://router.example".into());
        let router_slug = app.mcp_slug.clone();
        let (ui_tx, _ui_rx) = unbounded_channel();
        let server_state = ServerState {
            app: Arc::new(Mutex::new(app)),
            devtools: None,
            command_jobs: CommandJobManager::new(),
            ui_events: ui_tx,
            instruction_gate: Arc::new(InstructionGate::new(true)),
            workspace_action_secret: new_workspace_action_secret(),
        };
        let request = json!({
            "jsonrpc": "2.0",
            "id": "route-test",
            "method": "tools/call",
            "params": {
                "name": "catdesk_instruction",
                "arguments": {"model_id": "gpt-6.2", "variant": "astra", "environment": "work"},
                "_meta": {
                    "openai/session": "session-worker-test",
                    "io.modelcontextprotocol/protocolVersion": mcp::MODERN_MCP_PROTOCOL_VERSION,
                    "io.modelcontextprotocol/clientCapabilities": {}
                }
            }
        });
        let body = Bytes::from(request.to_string());
        let response = post_mcp(State(server_state.clone()), body).await;
        let status = response.status();
        let response_body = to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("read forwarded response");
        let response_json: Value =
            serde_json::from_slice(&response_body).expect("parse forwarded response");
        assert_eq!(status, StatusCode::OK, "{response_json}");
        let expected = format!(
            "https://router.example/{router_slug}/workspace/{worker_port}/agents/path-state"
        );
        let agents_url = response_json
            .pointer("/result/_meta/catdesk~1widgetPayload/agentsPathStateUrl")
            .and_then(Value::as_str)
            .expect("routed agents action URL");
        let (agents_base, agents_capability) = agents_url
            .split_once("?cap=")
            .expect("agents action capability");
        assert_eq!(agents_base, expected);
        let verified = verify_workspace_action_capability(
            server_state.workspace_action_secret.as_ref(),
            agents_capability,
            worker_port,
            "agents/path-state",
        )
        .expect("verify agents action capability");
        assert_eq!(verified.session, "session-worker-test");

        for (session, name, id, should_fail) in [
            ("session-worker-test", "read", "read-a", false),
            ("session-b", "read", "blocked-b", true),
            (
                "session-b",
                "catdesk_instruction",
                "failed-instruction",
                true,
            ),
            ("session-b", "read", "still-blocked-b", true),
            ("session-b", "catdesk_instruction", "instruction-b", false),
            ("session-b", "read", "read-b", false),
        ] {
            let mut request = request.clone();
            request["id"] = json!(id);
            request["params"]["name"] = json!(name);
            request["params"]["_meta"]["openai/session"] = json!(session);
            let body = Bytes::from(request.to_string());
            let response = post_mcp(State(server_state.clone()), body).await;
            assert_eq!(response.status(), StatusCode::OK);
            let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
            let result: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(
                result["result"]["structuredContent"]["success"].as_bool(),
                Some(!should_fail),
                "{id}: {result}"
            );
            if matches!(id, "blocked-b" | "still-blocked-b") {
                assert_eq!(
                    result["result"]["structuredContent"]["errorCode"],
                    "CATDESK_INSTRUCTION_REQUIRED"
                );
            }
        }

        let card_base =
            format!("https://router.example/{router_slug}/workspace/{worker_port}/binagotchy");
        let save_url = response_json
            .pointer("/result/_meta/catdesk~1widgetPayload/binagotchyCards/0/saveFolderUrl")
            .and_then(Value::as_str)
            .expect("routed save action URL");
        let (save_base, save_capability) = save_url
            .split_once("?cap=")
            .expect("save action capability");
        assert_eq!(
            save_base,
            format!("{card_base}/archive/20260925T000000000Z_deadbeef/save")
        );
        verify_workspace_action_capability(
            server_state.workspace_action_secret.as_ref(),
            save_capability,
            worker_port,
            "binagotchy/archive/20260925T000000000Z_deadbeef/save",
        )
        .expect("verify save action capability");

        let partner_url = response_json
            .pointer("/result/_meta/catdesk~1widgetPayload/binagotchyCards/0/setPartnerUrl")
            .and_then(Value::as_str)
            .expect("routed partner action URL");
        let (partner_base, partner_capability) = partner_url
            .split_once("?cap=")
            .expect("partner action capability");
        assert_eq!(partner_base, format!("{card_base}/partner"));
        verify_workspace_action_capability(
            server_state.workspace_action_secret.as_ref(),
            partner_capability,
            worker_port,
            "binagotchy/partner",
        )
        .expect("verify partner action capability");

        workspace_router::unregister_workspace(&worker_workspace.to_string_lossy(), worker_port)
            .expect("unregister worker");
        worker_task.abort();
        let _ = worker_task.await;
        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(config_root);
        let _ = std::fs::remove_dir_all(router_workspace);
        let _ = std::fs::remove_dir_all(worker_workspace);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn workspace_router_records_details_only_after_the_session_instruction_succeeds() {
        let _routing_guard = WORKSPACE_ROUTING_TEST_MUTEX.lock().await;
        let root = unique_temp_path("catdesk-routed-models");
        let workspace = root.join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::write(workspace.join("test.txt"), "ready").unwrap();
        let workspace_root = workspace.to_string_lossy().into_owned();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut worker = AppState::new_for_test(
            port,
            workspace_root.clone(),
            root.join("worker-config.toml"),
        )
        .unwrap();
        worker.workspace_worker = true;
        worker.mcp_slug = "test".into();
        worker.show_detail_mode = ShowDetailMode::Disable;
        let mcp_path = worker.mcp_path();
        let (worker_tx, _worker_rx) = unbounded_channel();
        let worker_state = Arc::new(Mutex::new(worker));
        let worker_server = router(
            worker_state.clone(),
            None,
            CommandJobManager::new(),
            mcp_path,
            worker_tx,
        );
        let worker_task =
            tokio::spawn(async move { axum::serve(listener, worker_server).await.unwrap() });
        workspace_router::register_workspace(&workspace_root, port).unwrap();
        let client = workspace_router::register_router_client(&workspace_root).unwrap();

        let mut app = AppState::new_for_test(
            workspace_router::ROUTER_PORT,
            workspace_root.clone(),
            root.join("router-config.toml"),
        )
        .unwrap();
        app.workspace_router = true;
        app.mcp_slug = "test".into();
        let (tx, _rx) = unbounded_channel();
        let state = ServerState {
            app: Arc::new(Mutex::new(app)),
            devtools: None,
            command_jobs: CommandJobManager::new(),
            ui_events: tx,
            instruction_gate: Arc::new(InstructionGate::new(false)),
            workspace_action_secret: new_workspace_action_secret(),
        };

        let call = async |session: &str, name: &str, arguments: Value| {
            let mut body: Value = serde_json::from_slice(&tool_call_body(name, arguments)).unwrap();
            body["params"]["_meta"]["openai/session"] = json!(session);
            post_mcp_json_with_show_detail_mode(
                &state,
                Bytes::from(body.to_string()),
                ShowDetailMode::Disable,
            )
            .await
        };
        let instruction = "catdesk_instruction";
        let success =
            |response: &Value| response["result"]["structuredContent"]["success"].as_bool();
        let assert_model_error = |response: &Value, message: &str| {
            assert_eq!(success(response), Some(false), "{response}");
            assert_eq!(response["result"]["isError"], true);
            assert_eq!(response["result"]["content"][0]["text"], message);
            assert!(
                response
                    .pointer("/result/structuredContent/instructionText")
                    .is_none()
            );
        };
        let dashboard = || {
            let snapshot = workspace_router::touch_router_client(&workspace_root).unwrap();
            snapshot
                .sessions()
                .map(|session| {
                    let details = session
                        .instruction
                        .as_ref()
                        .map(|report| (report.model_name.clone(), report.environment.label()));
                    (session.key, details)
                })
                .collect::<HashMap<_, _>>()
        };
        let a = workspace_router::dashboard_session_key("model-session-a");
        let b = workspace_router::dashboard_session_key("model-session-b");
        let c = workspace_router::dashboard_session_key("model-session-c");
        let retry =
            json!({"model_id": "vendor/model-test", "variant": "unknown", "environment": "work"});

        let missing = call("model-session-a", instruction, json!({})).await;
        assert_eq!(success(&missing), Some(false));
        assert!(dashboard().is_empty());

        for (arguments, message) in [
            (
                json!({"model_id": "gpt-6", "variant": "unknown"}),
                "catdesk_instruction requires environment.",
            ),
            (
                json!({"model_id": "gpt-6", "variant": "unknown", "environment": "api"}),
                "environment must be chat, work, or dot.",
            ),
        ] {
            let rejected = call("model-session-a", instruction, arguments).await;
            assert_model_error(&rejected, message);
            assert!(dashboard().is_empty());
        }

        for (model_id, variant, environment, expected_name, expected_environment) in [
            ("gpt-6", "unknown", "chat", "GPT-6 Sol", "Chat"),
            ("gpt-6", "unknown", "work", "GPT-6", "Work"),
            ("gpt-6.2", "unknown", "dot", "GPT-6.2", "Dot"),
            ("gpt-6.2", "unknown", "chat", "GPT-6.2 Sol", "Chat"),
            ("gpt-6.2", "astra", "chat", "GPT-6.2 Astra", "Chat"),
            ("gpt-6.2", "astra", "dot", "GPT-6.2 Astra", "Dot"),
        ] {
            let response = call(
                "model-session-a",
                instruction,
                json!({"model_id": model_id, "variant": variant, "environment": environment}),
            )
            .await;
            assert_eq!(success(&response), Some(true), "{response}");
            assert_eq!(
                dashboard()[&a],
                Some((expected_name.to_owned(), expected_environment))
            );
        }

        assert_model_error(
            &call(
                "model-session-b",
                instruction,
                json!({"model_id": "others", "variant": "unknown", "environment": "work"}),
            )
            .await,
            concat!(
                "Call catdesk_instruction again with the exact unlisted ID in model_id, ",
                "variant set to \"unknown\", and the same environment."
            ),
        );
        assert_eq!(dashboard()[&b], None);
        let blocked = call("model-session-b", "read", json!({"paths": ["test.txt"]})).await;
        assert_eq!(
            blocked["result"]["structuredContent"]["errorCode"],
            "CATDESK_INSTRUCTION_REQUIRED"
        );
        // Session C cannot use B's retry, even when C submits the same ID twice.
        for _ in 0..2 {
            let premature = call("model-session-c", instruction, retry.clone()).await;
            assert_model_error(&premature, instruction_model::UNLISTED_MODEL_MESSAGE);
        }
        assert_eq!(dashboard()[&c], None);

        let custom = call("model-session-b", instruction, retry.clone()).await;
        assert_eq!(success(&custom), Some(true), "{custom}");
        let read = call("model-session-b", "read", json!({"paths": ["test.txt"]})).await;
        assert_eq!(
            read["result"]["structuredContent"]["files"][0]["text"],
            "ready"
        );
        assert_model_error(
            &call(
                "model-session-c",
                instruction,
                json!({"model_id": "others", "variant": "unknown", "environment": "work"}),
            )
            .await,
            instruction_model::OTHER_MODEL_RETRY_MESSAGE,
        );
        let unknown = call(
            "model-session-c",
            instruction,
            json!({"model_id": "unknown", "variant": "unknown", "environment": "dot"}),
        )
        .await;
        assert_eq!(success(&unknown), Some(true), "{unknown}");
        let cleared = call("model-session-c", instruction, retry).await;
        assert_model_error(&cleared, instruction_model::UNLISTED_MODEL_MESSAGE);

        let updated = call(
            "model-session-a",
            instruction,
            json!({"model_id": "gpt-6.1", "variant": "sol", "environment": "dot"}),
        )
        .await;
        assert_eq!(success(&updated), Some(true), "{updated}");
        let sessions = dashboard();
        assert_eq!(sessions[&a], Some(("GPT-6.1 Sol".into(), "Dot")));
        assert_eq!(sessions[&b], Some(("vendor/model-test".into(), "Work")));
        assert_eq!(sessions[&c], Some(("Unknown".into(), "Dot")));

        worker_state.lock().await.show_detail_mode = ShowDetailMode::Expanded;
        let luna = call(
            "model-session-b",
            instruction,
            json!({"model_id": "gpt-6", "variant": "luna", "environment": "work"}),
        )
        .await;
        assert_eq!(success(&luna), Some(true), "{luna}");

        let assert_read_price = async |session: &str, bucket: &str, rates: Option<(f64, f64)>| {
            let before = worker_state.lock().await.usage_by_model.clone();
            let response = call(session, "read", json!({"paths": ["test.txt"]})).await;
            assert_eq!(
                response["result"]["structuredContent"]["files"][0]["text"],
                "ready"
            );
            let widget = &response["result"]["_meta"][WIDGET_PAYLOAD_META_KEY];
            let turn = &widget["turnTokenUsage"];
            let tool_input = turn["inputTokens"].as_u64().unwrap();
            let tool_output = turn["outputTokens"].as_u64().unwrap();
            let total = turn["totalTokens"].as_u64().unwrap();
            assert!(tool_input > 0 && tool_output > 0);
            assert_eq!(total, tool_input + tool_output);
            let expected_usd = rates.map_or(0.0, |(llm_input, llm_output)| {
                (tool_input as f64 * llm_output + tool_output as f64 * llm_input) / 1_000_000.0
            });
            let actual_usd = turn["estimatedUsd"].as_f64().unwrap();
            assert!(
                (expected_usd - actual_usd).abs() < 1e-12,
                "{session}: {turn}"
            );
            assert_eq!(
                turn["unpricedTokens"],
                if rates.is_some() { 0 } else { total }
            );

            let mut expected = before;
            expected
                .entry(bucket.to_string())
                .or_default()
                .accumulate(tool_input, tool_output, 1);
            let worker = worker_state.lock().await;
            assert_eq!(expected, worker.usage_by_model);
            let history = worker.all_time_usage();
            assert_eq!(
                widget["historyTurnTokenUsage"]["unpricedTokens"],
                history.estimate.unpriced_tokens
            );
            assert!(
                (widget["historyTurnTokenUsage"]["estimatedUsd"]
                    .as_f64()
                    .unwrap()
                    - history.estimate.usd)
                    .abs()
                    < 1e-12
            );
        };
        let unpriced = crate::token_pricing::UNPRICED_USAGE_BUCKET;
        assert_read_price("model-session-a", "gpt-6.1-sol", Some((2.0, 10.0))).await;
        assert_read_price("model-session-b", "gpt-6-luna", Some((0.10, 0.50))).await;
        assert_read_price("model-session-a", "gpt-6.1-sol", Some((2.0, 10.0))).await;
        assert_read_price("model-session-c", unpriced, None).await;

        let no_variant = call(
            "model-session-b",
            instruction,
            json!({"model_id": "gpt-6", "variant": "unknown", "environment": "work"}),
        )
        .await;
        assert_eq!(success(&no_variant), Some(true), "{no_variant}");
        assert_read_price("model-session-b", unpriced, None).await;

        drop(client);
        workspace_router::unregister_workspace(&workspace_root, port).unwrap();
        worker_task.abort();
        let _ = worker_task.await;
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn workspace_router_rejects_tool_calls_without_openai_session() {
        let config_root = unique_temp_path("catdesk-router-session-required");
        std::fs::create_dir_all(&config_root).expect("create config root");
        let mut app = AppState::new_for_test(
            8787,
            config_root.to_string_lossy().into_owned(),
            config_root.join("config.toml"),
        )
        .expect("create router app state");
        app.workspace_router = true;
        let (ui_tx, _ui_rx) = unbounded_channel();
        let server_state = ServerState {
            app: Arc::new(Mutex::new(app)),
            devtools: None,
            command_jobs: CommandJobManager::new(),
            ui_events: ui_tx,
            instruction_gate: Arc::new(InstructionGate::new(true)),
            workspace_action_secret: new_workspace_action_secret(),
        };
        let request = json!({
            "jsonrpc": "2.0",
            "id": "session-required",
            "method": "tools/call",
            "params": {"name": "run_command", "arguments": {"command": "pwd"}}
        });
        let body = Bytes::from(request.to_string());
        let response =
            route_workspace_tool_call(&server_state, &request, &body, &HeaderMap::new(), None)
                .await
                .expect("router should reject sessionless call");
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body = to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("read error response");
        assert_eq!(
            serde_json::from_slice::<Value>(&body)
                .expect("parse error response")
                .pointer("/error/message")
                .and_then(Value::as_str),
            Some("WorkspaceSessionRequired")
        );
        let _ = std::fs::remove_dir_all(config_root);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn sessionless_tools_list_uses_router_catalog_without_workers() {
        let _routing_guard = WORKSPACE_ROUTING_TEST_MUTEX.lock().await;
        mcp::seed_router_devtools_tools_for_tests();
        let workspace_a = unique_temp_path("catdesk-discovery-worker-a");
        let workspace_b = unique_temp_path("catdesk-discovery-worker-b");
        let workspace_c = unique_temp_path("catdesk-discovery-worker-unavailable");
        let router_workspace = unique_temp_path("catdesk-discovery-router");
        let config_root = unique_temp_path("catdesk-discovery-config");
        for dir in [
            &workspace_a,
            &workspace_b,
            &workspace_c,
            &router_workspace,
            &config_root,
        ] {
            std::fs::create_dir_all(dir).expect("create workspace");
        }
        let a = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let b = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let c = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port_a = a.local_addr().unwrap().port();
        let port_b = b.local_addr().unwrap().port();
        let port_c = c.local_addr().unwrap().port();
        let app_a = mock_worker_health(&workspace_a);
        let app_b = mock_worker_health(&workspace_b);
        let app_c = mock_worker_health(&workspace_c);
        let task_a = tokio::spawn(async move {
            axum::serve(a, app_a.fallback(post(|| async {
                Json(json!({"jsonrpc":"2.0","id":4,"result":{"tools":[{"name":"catdesk_instruction"},{"name":"run_command"}]}}))
            }))).await.unwrap();
        });
        let task_b = tokio::spawn(async move {
            axum::serve(b, app_b.fallback(post(|| async {
                Json(json!({"jsonrpc":"2.0","id":4,"result":{"tools":[{"name":"catdesk_instruction"},{"name":"browser_navigate"}]}}))
            }))).await.unwrap();
        });
        let task_c = tokio::spawn(async move {
            axum::serve(
                c,
                app_c.fallback(post(|| async { StatusCode::SERVICE_UNAVAILABLE })),
            )
            .await
            .unwrap();
        });
        tokio::task::yield_now().await;
        workspace_router::register_workspace(&workspace_a.to_string_lossy(), port_a).unwrap();
        workspace_router::register_workspace(&workspace_b.to_string_lossy(), port_b).unwrap();
        workspace_router::register_workspace(&workspace_c.to_string_lossy(), port_c).unwrap();
        let mut app = AppState::new_for_test(
            8787,
            router_workspace.to_string_lossy().into_owned(),
            config_root.join("config.toml"),
        )
        .unwrap();
        app.workspace_router = true;
        let (ui_tx, _ui_rx) = unbounded_channel();
        let state = ServerState {
            app: Arc::new(Mutex::new(app)),
            devtools: None,
            command_jobs: CommandJobManager::new(),
            ui_events: ui_tx,
            instruction_gate: Arc::new(InstructionGate::new(true)),
            workspace_action_secret: new_workspace_action_secret(),
        };
        let body = json!({"jsonrpc":"2.0","id":4,"method":"tools/list","params":{"_meta":{}}});
        let bytes = Bytes::from(body.to_string());
        let response = route_workspace_tool_call(&state, &body, &bytes, &HeaderMap::new(), None)
            .await
            .expect("sessionless tools/list should be routed");
        assert_eq!(response.status(), StatusCode::OK);
        let contents = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let json: Value = serde_json::from_slice(&contents).unwrap();
        let tools = json.pointer("/result/tools").unwrap().as_array().unwrap();
        let names: Vec<_> = tools
            .iter()
            .filter_map(|tool| tool.get("name").and_then(Value::as_str))
            .collect();
        assert!(names.contains(&"run_command"));
        assert!(names.contains(&"navigate_page"));
        assert!(!names.contains(&"browser_worker_tool"));
        let instruction = tools
            .iter()
            .find(|tool| tool["name"] == "catdesk_instruction")
            .expect("router catalog includes catdesk_instruction");
        assert_eq!(
            instruction["inputSchema"],
            instruction_model::input_schema()
        );

        // tools/list with a session must return the same connector-wide tools
        // without eagerly assigning the session to either workspace.
        let with_session = json!({
            "jsonrpc":"2.0", "id":5, "method":"tools/list",
            "params":{"_meta":{"openai/session":"discovery-session"}}
        });
        let with_session_bytes = Bytes::from(with_session.to_string());
        let response = route_workspace_tool_call(
            &state,
            &with_session,
            &with_session_bytes,
            &HeaderMap::new(),
            None,
        )
        .await
        .expect("tools/list with session should use global catalog");
        assert_eq!(response.status(), StatusCode::OK);
        let contents = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let json: Value = serde_json::from_slice(&contents).unwrap();
        assert_eq!(
            json.pointer("/result/tools")
                .and_then(Value::as_array)
                .unwrap()
                .len(),
            names.len()
        );
        assert!(
            workspace_router::bound_session("discovery-session")
                .unwrap()
                .is_none()
        );

        workspace_router::unregister_workspace(&workspace_a.to_string_lossy(), port_a).unwrap();
        workspace_router::unregister_workspace(&workspace_b.to_string_lossy(), port_b).unwrap();
        workspace_router::unregister_workspace(&workspace_c.to_string_lossy(), port_c).unwrap();
        task_a.abort();
        task_b.abort();
        task_c.abort();
        let _ = task_a.await;
        let _ = task_b.await;
        for dir in [
            &workspace_a,
            &workspace_b,
            &workspace_c,
            &router_workspace,
            &config_root,
        ] {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn workspace_router_lists_same_catalog_without_binding_session() {
        let _routing_guard = WORKSPACE_ROUTING_TEST_MUTEX.lock().await;
        mcp::seed_router_devtools_tools_for_tests();
        let worker_workspace = unique_temp_path("catdesk-tools-list-worker");
        let router_workspace = unique_temp_path("catdesk-tools-list-router");
        let config_root = unique_temp_path("catdesk-tools-list-config");
        let config_path = config_root.join("config.toml");
        std::fs::create_dir_all(&worker_workspace).expect("create worker workspace");
        std::fs::create_dir_all(&router_workspace).expect("create router workspace");
        std::fs::create_dir_all(&config_root).expect("create config root");

        let worker_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind worker");
        let worker_port = worker_listener.local_addr().expect("worker addr").port();
        let worker_app = mock_worker_health(&worker_workspace).fallback(post(|| async {
            Json(json!({
                "jsonrpc": "2.0",
                "id": "tools-list-test",
                "result": {
                    "tools": [{"name": "browser_worker_tool"}]
                }
            }))
        }));
        let worker_task = tokio::spawn(async move {
            axum::serve(worker_listener, worker_app)
                .await
                .expect("serve worker");
        });

        // Allow the mock HTTP server to begin accepting requests before its
        // synchronous registration health probe runs.
        tokio::task::yield_now().await;
        workspace_router::register_workspace(&worker_workspace.to_string_lossy(), worker_port)
            .expect("register worker");

        let mut app = AppState::new_for_test(
            8787,
            router_workspace.to_string_lossy().into_owned(),
            config_path.clone(),
        )
        .expect("create router app state");
        app.workspace_router = true;
        let (ui_tx, _ui_rx) = unbounded_channel();
        let server_state = ServerState {
            app: Arc::new(Mutex::new(app)),
            devtools: None,
            command_jobs: CommandJobManager::new(),
            ui_events: ui_tx,
            instruction_gate: Arc::new(InstructionGate::new(true)),
            workspace_action_secret: new_workspace_action_secret(),
        };
        let request = json!({
            "jsonrpc": "2.0",
            "id": "tools-list-test",
            "method": "tools/list",
            "params": {
                "_meta": {"openai/session": "session-tools-list-test"}
            }
        });
        let body = Bytes::from(request.to_string());
        let response =
            route_workspace_tool_call(&server_state, &request, &body, &HeaderMap::new(), None)
                .await
                .expect("tools/list should be forwarded");
        assert_eq!(response.status(), StatusCode::OK);
        let response_body = to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("read tools/list response");
        let response_json: Value =
            serde_json::from_slice(&response_body).expect("parse tools/list response");
        assert_eq!(
            response_json
                .pointer("/result/tools/0/name")
                .and_then(Value::as_str),
            Some("run_command")
        );

        workspace_router::unregister_workspace(&worker_workspace.to_string_lossy(), worker_port)
            .expect("unregister worker");
        worker_task.abort();
        let _ = worker_task.await;
        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(config_root);
        let _ = std::fs::remove_dir_all(router_workspace);
        let _ = std::fs::remove_dir_all(worker_workspace);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn workspace_widget_actions_proxy_to_registered_worker() {
        let _routing_guard = WORKSPACE_ROUTING_TEST_MUTEX.lock().await;
        let worker_workspace = unique_temp_path("catdesk-workspace-action-worker");
        let router_workspace = unique_temp_path("catdesk-workspace-action-router");
        let config_root = unique_temp_path("catdesk-workspace-action-config");
        let config_path = config_root.join("config.toml");
        std::fs::create_dir_all(&worker_workspace).expect("create worker workspace");
        std::fs::create_dir_all(&router_workspace).expect("create router workspace");
        std::fs::create_dir_all(&config_root).expect("create config root");

        let worker_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind worker");
        let worker_port = worker_listener.local_addr().expect("worker addr").port();
        let worker_app = mock_worker_health(&worker_workspace).fallback(get(|| async {
            Json(json!({"ok": true, "workspace": "worker"}))
        }));
        let worker_task = tokio::spawn(async move {
            axum::serve(worker_listener, worker_app)
                .await
                .expect("serve worker");
        });
        // Allow the mock HTTP server to begin accepting requests before its
        // synchronous registration health probe runs.
        tokio::task::yield_now().await;
        workspace_router::register_workspace(&worker_workspace.to_string_lossy(), worker_port)
            .expect("register worker");

        let app = AppState::new_for_test(
            8787,
            router_workspace.to_string_lossy().into_owned(),
            config_path.clone(),
        )
        .expect("create router app state");
        let (ui_tx, _ui_rx) = unbounded_channel();
        let server_state = ServerState {
            app: Arc::new(Mutex::new(app)),
            devtools: None,
            command_jobs: CommandJobManager::new(),
            ui_events: ui_tx,
            instruction_gate: Arc::new(InstructionGate::new(true)),
            workspace_action_secret: new_workspace_action_secret(),
        };

        let bound =
            workspace_router::resolve_session("session-action-test").expect("bind action session");
        assert_eq!(bound.registration.port, worker_port);
        workspace_router::mark_instruction_completed(
            "session-action-test",
            &bound.binding_id,
            instruction_model::InstructionReport::new(
                "unknown",
                "unknown",
                instruction_model::Environment::Chat,
            ),
        )
        .expect("complete action session instruction");
        let capability = sign_workspace_action_capability(
            server_state.workspace_action_secret.as_ref(),
            "session-action-test",
            &bound.binding_id,
            worker_port,
            "agents/path-state",
        )
        .expect("sign action capability");
        let response = proxy_workspace_action(
            State(server_state.clone()),
            Path((worker_port, "agents/path-state".to_string())),
            Query(HashMap::from([("cap".to_string(), capability.clone())])),
            Method::GET,
            HeaderMap::new(),
            Bytes::new(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("read action response");
        let payload: Value = serde_json::from_slice(&body).expect("parse action response");
        assert_eq!(
            payload.get("workspace").and_then(Value::as_str),
            Some("worker")
        );

        let tampered = proxy_workspace_action(
            State(server_state.clone()),
            Path((
                worker_port.saturating_add(1),
                "agents/path-state".to_string(),
            )),
            Query(HashMap::from([("cap".to_string(), capability.clone())])),
            Method::GET,
            HeaderMap::new(),
            Bytes::new(),
        )
        .await;
        assert_eq!(tampered.status(), StatusCode::FORBIDDEN);

        // Rebinding even to the same port must not revive the previous signed URL.
        workspace_router::register_workspace(&worker_workspace.to_string_lossy(), worker_port)
            .expect("re-register worker");
        let rebound =
            workspace_router::resolve_session("session-action-test").expect("rebind session");
        assert_ne!(bound.binding_id, rebound.binding_id);
        assert!(!rebound.instruction_completed);
        workspace_router::mark_instruction_completed(
            "session-action-test",
            &rebound.binding_id,
            instruction_model::InstructionReport::new(
                "unknown",
                "unknown",
                instruction_model::Environment::Chat,
            ),
        )
        .expect("complete rebound instruction");
        let stale = proxy_workspace_action(
            State(server_state.clone()),
            Path((worker_port, "agents/path-state".to_string())),
            Query(HashMap::from([("cap".to_string(), capability)])),
            Method::GET,
            HeaderMap::new(),
            Bytes::new(),
        )
        .await;
        assert_eq!(stale.status(), StatusCode::FORBIDDEN);

        let missing = proxy_workspace_action(
            State(server_state),
            Path((worker_port, "agents/path-state".to_string())),
            Query(HashMap::new()),
            Method::GET,
            HeaderMap::new(),
            Bytes::new(),
        )
        .await;
        assert_eq!(missing.status(), StatusCode::FORBIDDEN);

        workspace_router::unregister_workspace(&worker_workspace.to_string_lossy(), worker_port)
            .expect("unregister worker");
        worker_task.abort();
        let _ = worker_task.await;
        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(config_root);
        let _ = std::fs::remove_dir_all(router_workspace);
        let _ = std::fs::remove_dir_all(worker_workspace);
    }
}

/// The connector catalog is fixed; only tools/call binds a session to a worker.
async fn route_workspace_tool_call(
    s: &ServerState,
    body: &Value,
    body_bytes: &Bytes,
    headers: &HeaderMap,
    selection: Option<Selection<'_>>,
) -> Option<Response<Body>> {
    let method = body.get("method").and_then(Value::as_str)?;
    if method != "tools/call" && method != "tools/list" {
        return None;
    }

    let (
        workspace_worker,
        workspace_router,
        local_port,
        mcp_path,
        router_public_url,
        show_detail_mode,
    ) = {
        let app = s.app.lock().await;
        (
            app.workspace_worker,
            app.workspace_router,
            app.port,
            app.mcp_path(),
            app.public_url.clone(),
            app.show_detail_mode,
        )
    };
    if workspace_worker {
        return None;
    }
    if !workspace_router {
        return None;
    }
    if method == "tools/list" {
        let mut response =
            match mcp::router_tool_catalog(body.get("id").cloned(), show_detail_mode).await {
                Ok(response) => response,
                Err(message) => {
                    return Some(modern_jsonrpc_error_response(
                        StatusCode::SERVICE_UNAVAILABLE,
                        body.get("id"),
                        -32040,
                        "DevToolsDiscoveryUnavailable",
                        Some(json!({"message":message})),
                    ));
                }
            };
        if let Some(result) = response.result.as_mut() {
            mcp::decorate_modern_result(method, result);
        }
        return Some(
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::to_string(&response).expect("catalog JSON"),
                ))
                .unwrap(),
        );
    }
    let Some(session_id) = workspace_router::session_id_from_request(body) else {
        return Some(modern_jsonrpc_error_response(
            StatusCode::BAD_REQUEST,
            body.get("id"),
            -32042,
            "WorkspaceSessionRequired",
            Some(json!({
                "message": "The shared CatDesk router requires params._meta.openai/session to route tools/call requests to a workspace worker."
            })),
        ));
    };

    let session_owned = session_id.to_string();
    let resolved = match tokio::task::spawn_blocking(move || {
        workspace_router::resolve_session(&session_owned)
    })
    .await
    {
        Ok(result) => result,
        Err(error) => Err(format!("workspace routing task failed: {error}")),
    };
    let binding = match resolved {
        Ok(target) => target,
        Err(message) => {
            return Some(modern_jsonrpc_error_response(
                StatusCode::CONFLICT,
                body.get("id"),
                -32040,
                "WorkspaceRoutingError",
                Some(json!({ "message": message })),
            ));
        }
    };
    let target = binding.registration;
    if target.port == local_port {
        return Some(modern_jsonrpc_error_response(
            StatusCode::CONFLICT,
            body.get("id"),
            -32040,
            "WorkspaceRoutingError",
            Some(json!({"message": "A shared router cannot execute workspace tools locally."})),
        ));
    }
    let is_instruction =
        body.pointer("/params/name").and_then(Value::as_str) == Some("catdesk_instruction");
    if !is_instruction && !binding.instruction_completed {
        let req: JsonRpcRequest = match serde_json::from_value(body.clone()) {
            Ok(req) => req,
            Err(err) => {
                return Some(modern_jsonrpc_error_response(
                    StatusCode::BAD_REQUEST,
                    body.get("id"),
                    -32600,
                    "Invalid request",
                    Some(json!({"message": err.to_string()})),
                ));
            }
        };
        let mut response = mcp::catdesk_instruction_required_response_with_show_detail_mode(
            &req,
            show_detail_mode,
        );
        if let Some(result) = response.result.as_mut() {
            mcp::decorate_modern_result(method, result);
        }
        return Some(
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::to_string(&response).expect("prerequisite JSON"),
                ))
                .unwrap(),
        );
    }

    let url = format!("http://127.0.0.1:{}{}", target.port, mcp_path);
    let client = reqwest::Client::new();
    let mut request = client
        .post(url)
        .header(header::CONTENT_TYPE, "application/json")
        .body(body_bytes.to_vec());

    for name in ["mcp-protocol-version", "mcp-method", "mcp-name"] {
        if let Some(value) = headers.get(name).and_then(|value| value.to_str().ok()) {
            request = request.header(name, value);
        }
    }

    let response = match request.send().await {
        Ok(response) => response,
        Err(error) => {
            return Some(modern_jsonrpc_error_response(
                StatusCode::BAD_GATEWAY,
                body.get("id"),
                -32041,
                "WorkspaceWorkerUnavailable",
                Some(json!({
                    "workspace": target.workspace,
                    "port": target.port,
                    "message": error.to_string(),
                })),
            ));
        }
    };

    let status = response.status();
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("application/json")
        .to_string();
    let mut bytes = match response.bytes().await {
        Ok(bytes) => bytes,
        Err(error) => {
            return Some(modern_jsonrpc_error_response(
                StatusCode::BAD_GATEWAY,
                body.get("id"),
                -32042,
                "WorkspaceWorkerResponseError",
                Some(json!({ "message": error.to_string() })),
            ));
        }
    };

    if let Ok(mut forwarded_json) = serde_json::from_slice::<Value>(&bytes) {
        let report = selection
            .filter(|_| {
                is_instruction
                    && status.is_success()
                    && forwarded_json.get("jsonrpc").and_then(Value::as_str) == Some("2.0")
                    && forwarded_json.get("id") == body.get("id")
                    && forwarded_json.get("error").is_none()
                    && forwarded_json
                        .get("result")
                        .is_some_and(instruction_result_succeeded)
            })
            .and_then(Selection::report);
        let instruction_succeeded = report.is_some();
        if let Some(report) = report {
            let session_id = session_id.to_owned();
            let binding_id = binding.binding_id.clone();
            let update = tokio::task::spawn_blocking(move || {
                workspace_router::mark_instruction_completed(&session_id, &binding_id, report)
            })
            .await
            .unwrap_or_else(|error| Err(error.to_string()));
            if let Err(message) = update {
                return Some(modern_jsonrpc_error_response(
                    StatusCode::CONFLICT,
                    body.get("id"),
                    -32040,
                    "WorkspaceRoutingError",
                    Some(json!({ "message": message })),
                ));
            }
        }
        let secret_prefix = mcp_path.strip_suffix("/mcp").unwrap_or_default();
        let routed_mcp_path = format!("{secret_prefix}/workspace/{}/mcp", target.port);
        let mut result = forwarded_json.get("result").cloned();
        if instruction_succeeded {
            rewrite_catdesk_instruction_action_urls(
                &mut result,
                router_public_url.as_deref(),
                &routed_mcp_path,
                Some((
                    s.workspace_action_secret.as_ref(),
                    session_id,
                    binding.binding_id.as_str(),
                    target.port,
                )),
            );
        }
        if let Some(result) = result
            && let Some(object) = forwarded_json.as_object_mut()
        {
            object.insert("result".to_string(), result);
            if let Ok(serialized) = serde_json::to_vec(&forwarded_json) {
                bytes = Bytes::from(serialized);
            }
        }
    }

    {
        let mut app = s.app.lock().await;
        app.log_for_session(
            "INFO",
            format!(
                "Routed ChatGPT session {} to workspace {} on local port {}",
                session_id, target.workspace, target.port
            ),
            Some(workspace_router::dashboard_session_key(session_id)),
        );
    }

    Some(
        Response::builder()
            .status(status.as_u16())
            .header(header::CONTENT_TYPE, content_type)
            .body(Body::from(bytes))
            .unwrap(),
    )
}

// ── POST /<slug>/mcp ────────────────────────────────────────

async fn post_mcp_http(
    State(s): State<ServerState>,
    headers: HeaderMap,
    body_bytes: Bytes,
) -> Response<Body> {
    post_mcp_inner(State(s), body_bytes, &headers, None).await
}

async fn post_mcp_inner(
    State(s): State<ServerState>,
    body_bytes: Bytes,
    headers: &HeaderMap,
    show_detail_mode: Option<ShowDetailMode>,
) -> Response<Body> {
    let body: Value = match serde_json::from_slice(&body_bytes) {
        Ok(v) => v,
        Err(e) => {
            let _ = s.ui_events.send(ServerUiEvent::Log {
                level: "ERROR",
                dashboard_session: None,
                message: format!(
                    "← JSON-RPC parse error bytes={} message={}",
                    body_bytes.len(),
                    truncate_log_text(&e.to_string(), 240)
                ),
            });
            return jsonrpc_error_response(
                StatusCode::BAD_REQUEST,
                -32700,
                &format!("Parse error: {e}"),
            );
        }
    };
    if !body.is_object() {
        let _ = s.ui_events.send(ServerUiEvent::Log {
            level: "ERROR",
            dashboard_session: None,
            message: "← JSON-RPC invalid request: expected a single message object".into(),
        });
        return jsonrpc_error_response(
            StatusCode::BAD_REQUEST,
            -32600,
            "Invalid request: expected a single JSON-RPC message object",
        );
    }

    let _ = s.ui_events.send(ServerUiEvent::IncrementRequestCount);
    let _ = s.ui_events.send(ServerUiEvent::SetRemoteConnected(true));

    let dashboard_session = workspace_router::session_id_from_request(&body)
        .map(workspace_router::dashboard_session_key);
    let has_method = body.get("method").and_then(Value::as_str).is_some();
    if !has_method {
        let kind = if body.get("result").is_some() {
            "result"
        } else if body.get("error").is_some() {
            "error"
        } else {
            "unknown"
        };
        let mcp_path = {
            let app = s.app.lock().await;
            app.mcp_path()
        };
        let _ = s.ui_events.send(ServerUiEvent::Log {
            level: "INFO",
            dashboard_session,
            message: format!(
                "→ POST {mcp_path} non-request JSON-RPC id={} kind={kind}",
                request_id(&body)
            ),
        });
        return Response::builder()
            .status(StatusCode::ACCEPTED)
            .body(Body::empty())
            .unwrap();
    }

    // Record only whether a session is present. Never persist session IDs or bodies.
    if body.get("method").and_then(Value::as_str) == Some("tools/list") {
        let has_session = workspace_router::session_id_from_request(&body).is_some();
        let is_router = s.app.lock().await.workspace_router;
        if is_router {
            let _ =
                tokio::task::spawn_blocking(move || write_tools_list_diagnostic(has_session)).await;
        }
    }

    let request_summary = summarize_request(&body);
    let request_flow_event = request_flow_label(&body);

    let _ = s.ui_events.send(ServerUiEvent::RecordFlow {
        flow_id: STATELESS_FLOW_ID.to_string(),
        dashboard_session,
        events: vec![request_flow_event.clone()],
        direction: FlowDirection::Forward,
        turn_usage: None,
    });

    let req: JsonRpcRequest = match serde_json::from_value(body.clone()) {
        Ok(r) => r,
        Err(e) => {
            let _ = s.ui_events.send(ServerUiEvent::Log {
                level: "ERROR",
                dashboard_session,
                message: format!(
                    "← {request_summary} invalid-request message={}",
                    truncate_log_text(&e.to_string(), 240)
                ),
            });
            return jsonrpc_error_response(
                StatusCode::BAD_REQUEST,
                -32600,
                &format!("Invalid request: {e}"),
            );
        }
    };

    let (
        workspace_root,
        mascot_seed,
        mode,
        tool_mode,
        set_catdesk_as_co_author,
        handoff_enabled,
        sandbox_enabled,
        public_url,
        mcp_path,
        partner_binagotchy_seed,
        app_show_detail_mode,
    ) = {
        let app = s.app.lock().await;
        (
            app.workspace_root.clone(),
            app.mascot_seed,
            app.mode,
            app.tool_mode,
            app.set_catdesk_as_co_author,
            app.handoff_enabled,
            app.sandbox_enabled,
            app.public_url.clone(),
            app.mcp_path(),
            app.partner_binagotchy_seed.clone(),
            app.show_detail_mode,
        )
    };

    let _ = s.ui_events.send(ServerUiEvent::Log {
        level: "INFO",
        dashboard_session,
        message: format!("→ POST {mcp_path} {request_summary}"),
    });

    if let Err(response) = validate_modern_request(&body, headers) {
        let _ = s.ui_events.send(ServerUiEvent::Log {
            level: "ERROR",
            dashboard_session,
            message: format!("← POST {mcp_path} {request_summary} validation-error"),
        });
        return response;
    }

    let selection = (req.method == "tools/call"
        && req.params.get("name").and_then(Value::as_str) == Some("catdesk_instruction"))
    .then(|| instruction_model::parse(req.params.get("arguments")))
    .transpose();

    if let Ok(selection) = selection
        && let Some(response) =
            route_workspace_tool_call(&s, &body, &body_bytes, headers, selection).await
    {
        let _ = s.ui_events.send(ServerUiEvent::RecordFlow {
            flow_id: STATELESS_FLOW_ID.to_string(),
            dashboard_session,
            events: vec![request_flow_event],
            direction: FlowDirection::Backward,
            turn_usage: None,
        });
        return response;
    }

    let show_detail_mode = show_detail_mode.unwrap_or(app_show_detail_mode);
    // Capture the rate when the call starts. Another request may update the
    // reported model while this tool is running.
    let mut model_rate = if req.method == "tools/call" && matches!(selection, Ok(None)) {
        s.instruction_gate.session_rate(dashboard_session).await
    } else {
        None
    };
    let model_message = match selection {
        Err(message) => Some(message),
        Ok(Some(choice)) => {
            s.instruction_gate
                .model_message(dashboard_session, choice)
                .await
        }
        Ok(None) => None,
    };
    let response = if let Some(message) = model_message {
        Some(mcp::catdesk_instruction_model_error(&req, message))
    } else {
        mcp::handle_request_with_show_detail_mode(
            &req,
            &workspace_root,
            mascot_seed,
            public_url.as_deref(),
            mode,
            tool_mode,
            set_catdesk_as_co_author,
            handoff_enabled,
            sandbox_enabled,
            s.instruction_gate.completed.load(Ordering::Acquire),
            &s.command_jobs,
            &s.devtools,
            show_detail_mode,
        )
        .await
    };

    let mut response_json: Option<Value> = None;
    let mut turn_usage = None;
    if let Some(resp) = response {
        let mut resp = resp;
        if req.method == "tools/call" {
            if let Ok(Some(choice)) = selection
                && resp.error.is_none()
                && resp
                    .result
                    .as_ref()
                    .is_some_and(instruction_result_succeeded)
                && let Some(report) = choice.report()
            {
                model_rate = report.model_rate();
                s.instruction_gate
                    .complete(dashboard_session, model_rate)
                    .await;
            }
            if let Some((tool_input_tokens, tool_output_tokens)) =
                turn_token_usage_for_response(&req, resp.result.as_ref())
            {
                let mut app = s.app.lock().await;
                let usage =
                    app.record_turn_usage(model_rate, tool_input_tokens, tool_output_tokens);
                app.persist_state_with_log();
                attach_widget_usage(&mut resp.result, &usage, &app.all_time_usage());
                turn_usage = Some(usage);
            }
            attach_catdesk_instruction_actions(
                &mut resp.result,
                public_url.as_deref(),
                &mcp_path,
                mascot_seed,
                partner_binagotchy_seed.as_deref(),
            );
        }
        if let Some(result) = resp.result.as_mut() {
            mcp::decorate_modern_result(&req.method, result);
        }
        response_json = Some(serde_json::to_value(resp).unwrap());
    }

    if req.id.is_some() {
        let response_succeeded = response_json
            .as_ref()
            .is_some_and(|response| response.get("error").is_none());
        match req.method.as_str() {
            "server/discover" => {
                let _ = s
                    .ui_events
                    .send(ServerUiEvent::RecordBootstrapDiscoverResponse {
                        flow_id: STATELESS_FLOW_ID.to_string(),
                        success: response_succeeded,
                    });
            }
            "tools/list" => {
                let widgets = response_json
                    .as_ref()
                    .map(bootstrap_widgets_from_tools_list_response)
                    .unwrap_or_default();
                let _ = s
                    .ui_events
                    .send(ServerUiEvent::RecordBootstrapToolsListResponse {
                        flow_id: STATELESS_FLOW_ID.to_string(),
                        success: response_succeeded,
                        widgets,
                    });
            }
            "resources/read" => {
                if let Some(tool_name) = request_resource_uri(&body)
                    .filter(|uri| mcp::is_catdesk_widget_resource_uri(uri))
                    .and_then(|uri| query_param_value(uri, "toolName"))
                    .filter(|tool_name| !tool_name.is_empty())
                {
                    let _ = s
                        .ui_events
                        .send(ServerUiEvent::RecordBootstrapWidgetReadResponse {
                            flow_id: STATELESS_FLOW_ID.to_string(),
                            tool_name: tool_name.to_string(),
                            success: response_succeeded,
                        });
                }
            }
            _ => {}
        }

        let _ = s.ui_events.send(ServerUiEvent::RecordFlow {
            flow_id: STATELESS_FLOW_ID.to_string(),
            dashboard_session,
            events: vec![request_flow_event.clone()],
            direction: FlowDirection::Backward,
            turn_usage,
        });
    }
    if let Some(ref resp_json) = response_json {
        let response_summary = summarize_response(&body, resp_json);
        let _ = s.ui_events.send(ServerUiEvent::Log {
            level: "INFO",
            dashboard_session,
            message: format!("← POST {mcp_path} {response_summary}"),
        });
    }

    if req.id.is_none() {
        return Response::builder()
            .status(StatusCode::ACCEPTED)
            .body(Body::empty())
            .unwrap();
    }

    let Some(response_json) = response_json else {
        return jsonrpc_error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            -32603,
            "Internal error: request did not produce a JSON-RPC response",
        );
    };
    let response_status = if response_json
        .get("error")
        .and_then(|error| error.get("code"))
        .and_then(Value::as_i64)
        == Some(-32601)
    {
        StatusCode::NOT_FOUND
    } else {
        StatusCode::OK
    };
    let response_body = serde_json::to_string(&response_json).unwrap();

    Response::builder()
        .status(response_status)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(response_body))
        .unwrap()
}

// ── GET /<slug>/mcp — pure HTTP mode (no SSE) ───────────────

async fn get_mcp() -> Response<Body> {
    Response::builder()
        .status(StatusCode::METHOD_NOT_ALLOWED)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            r#"{"jsonrpc":"2.0","error":{"code":-32601,"message":"GET SSE stream is disabled in pure HTTP mode"}}"#,
        ))
        .unwrap()
}

// ── DELETE /<slug>/mcp ──────────────────────────────────────

async fn delete_mcp(State(s): State<ServerState>) -> Response<Body> {
    let _ = s.ui_events.send(ServerUiEvent::SetRemoteConnected(false));
    let _ = s.ui_events.send(ServerUiEvent::BeginFlowClose {
        flow_id: STATELESS_FLOW_ID.to_string(),
    });
    let _ = s.ui_events.send(ServerUiEvent::Log {
        level: "INFO",
        dashboard_session: None,
        message: "DELETE mcp endpoint: stateless reset".to_string(),
    });
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"status":"ok"}"#))
        .unwrap()
}
