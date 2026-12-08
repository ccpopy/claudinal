pub mod acp;
pub mod broker;
pub mod changes;
pub mod mcp;
pub mod providers;
pub mod store;
pub mod types;
pub mod worktree;

pub use broker::{
    CollabAddWorkerRequest, CollabBroker, CollabCreateSwarmRequest, CollabPostBoardRequest,
    CollabSendWorkerRequest, CollabVerifySwarmRequest,
};
pub use mcp::run_stdio_mcp_server;
pub use providers::{
    detect_provider_with_custom, detect_providers_with_custom, open_provider_login_terminal,
    probe_acp_provider_status, CollabProviderStatus,
};
pub use store::CollabFlow;
pub use types::{BoardMessage, CollabRuntimeSettings, CustomAcpProviderConfig, SwarmSession};

use std::collections::HashMap;

use crate::error::Result;
use serde_json::Value;

pub const COLLAB_MCP_SERVER_NAME: &str = "claudinal_collab";

pub fn render_default_mcp_config() -> Result<Value> {
    let exe = std::env::current_exe()?;
    Ok(serde_json::json!({
        "mcpServers": {
            COLLAB_MCP_SERVER_NAME: {
                "command": exe.display().to_string(),
                "args": ["--collab-mcp-server"]
            }
        }
    }))
}

pub fn enabled_from_env() -> bool {
    std::env::var("CLAUDINAL_COLLAB_ENABLED")
        .ok()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

pub fn runtime_session_from_env() -> Option<String> {
    let runtime_session_id = std::env::var("CLAUDINAL_RUNTIME_SESSION_ID")
        .ok()
        .filter(|value| !value.trim().is_empty())?;
    match store::resolve_runtime_session_id(&runtime_session_id) {
        Ok(Some(claude_session_id)) => Some(claude_session_id),
        Ok(None) => Some(runtime_session_id),
        Err(_) => Some(runtime_session_id),
    }
}

pub fn enabled_providers_from_env() -> Option<Vec<String>> {
    let raw = std::env::var("CLAUDINAL_COLLAB_ENABLED_PROVIDERS").ok()?;
    serde_json::from_str::<Vec<String>>(&raw).ok()
}

pub fn runtime_settings_from_env() -> CollabRuntimeSettings {
    let mut settings = std::env::var("CLAUDINAL_COLLAB_SETTINGS")
        .ok()
        .and_then(|raw| serde_json::from_str::<CollabRuntimeSettings>(&raw).ok())
        .unwrap_or_default();
    if enabled_from_env() {
        settings.enabled = true;
    }
    if settings.provider_paths.is_empty() {
        if let Ok(raw) = std::env::var("CLAUDINAL_COLLAB_PROVIDER_PATHS") {
            if let Ok(map) = serde_json::from_str::<HashMap<String, String>>(&raw) {
                settings.provider_paths = map;
            }
        }
    }
    if let Some(enabled) = enabled_providers_from_env() {
        if !enabled.is_empty() {
            settings.enabled_providers = enabled;
        }
    }
    settings
}
