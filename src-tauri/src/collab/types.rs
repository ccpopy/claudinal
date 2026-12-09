//! Canonical V2 Swarm + ACP + Provider collaboration wire types and helpers.
//!
//! All structs serialize with `#[serde(rename_all = "camelCase")]` to match the
//! TypeScript IPC contracts in `src/lib/ipc.ts` and `src/lib/collabSettings.ts`.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::collab::store::{FileChangeRecord, VerificationRecord};
use crate::error::{Error, Result};

fn default_true() -> bool {
    true
}

#[allow(dead_code)]
fn default_provider() -> String {
    "antigravity".to_string()
}

#[allow(dead_code)]
fn default_enabled_providers() -> Vec<String> {
    vec!["antigravity".to_string(), "claude".to_string()]
}

#[allow(dead_code)]
fn default_workspace_mode() -> String {
    "inherit".to_string()
}

#[allow(dead_code)]
fn default_permission_policy() -> String {
    "follow_session".to_string()
}

#[allow(dead_code)]
fn default_max_workers() -> u32 {
    4
}

#[allow(dead_code)]
fn default_max_challenge_rounds() -> u32 {
    3
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CustomAcpProviderConfig {
    pub id: String,
    pub label: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
    #[serde(default)]
    pub responsibility_scope: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveCollabPolicy {
    pub write_allowed: bool,
    pub permission_policy: String, // "ask_user" | "accept_edits" | "auto_allow" | "read_only"
    pub full_access: bool,
}

#[allow(dead_code)]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CollabRuntimeSettings {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_provider")]
    pub default_provider: String,
    #[serde(default = "default_enabled_providers")]
    pub enabled_providers: Vec<String>,
    #[serde(default)]
    pub provider_paths: HashMap<String, String>,
    #[serde(default)]
    pub provider_responsibility_scopes: HashMap<String, String>,
    #[serde(default)]
    pub custom_acp_providers: Vec<CustomAcpProviderConfig>,
    #[serde(default = "default_true")]
    pub allow_writes: bool,
    #[serde(default)]
    pub default_responsibility_scope: String,
    #[serde(default)]
    pub default_allowed_paths: Vec<String>,
    #[serde(default = "default_workspace_mode")]
    pub default_workspace_mode: String,
    #[serde(default = "default_permission_policy")]
    pub default_permission_policy: String,
    #[serde(default)]
    pub session_permission_mode: Option<String>,
    #[serde(default = "default_max_workers")]
    pub max_workers: u32,
    #[serde(default = "default_max_challenge_rounds")]
    pub max_challenge_rounds: u32,
    /// Claude only dispatches/reviews/merges; planning and coding go to `default_provider`.
    #[serde(default)]
    pub delegate_execution: bool,
}

impl CollabRuntimeSettings {
    pub fn session_has_full_access(&self) -> bool {
        matches!(
            self.session_permission_mode.as_deref().map(str::trim),
            Some("fullAccess" | "bypassPermissions")
        )
    }

    pub fn resolve_effective_policy(&self) -> EffectiveCollabPolicy {
        let session_mode = self
            .session_permission_mode
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let full_session = self.session_has_full_access();
        let permission_policy = match self.default_permission_policy.trim() {
            _ if session_mode == Some("plan") => "read_only",
            "" | "follow_session" => match session_mode {
                _ if full_session => "auto_allow",
                Some("acceptEdits") => "accept_edits",
                _ => "ask_user",
            },
            "read_only" => "read_only",
            _ if !self.allow_writes => "read_only",
            "auto_allow" => "auto_allow",
            _ => "ask_user",
        };
        EffectiveCollabPolicy {
            write_allowed: permission_policy != "read_only",
            permission_policy: permission_policy.into(),
            full_access: full_session && permission_policy == "auto_allow",
        }
    }

    pub fn coordinator_status(&self) -> Value {
        let effective = self.resolve_effective_policy();
        serde_json::json!({
            "defaultProvider": self.default_provider,
            "enabledProviders": self.enabled_providers,
            "providerResponsibilityScopes": self.provider_responsibility_scopes,
            "allowWrites": self.allow_writes,
            "defaultResponsibilityScope": self.default_responsibility_scope,
            "defaultAllowedPaths": self.default_allowed_paths,
            "defaultWorkspaceMode": self.default_workspace_mode,
            "defaultPermissionPolicy": self.default_permission_policy,
            "sessionPermissionMode": self.session_permission_mode,
            "effectiveWriteAllowed": effective.write_allowed,
            "effectivePermissionPolicy": effective.permission_policy,
            "effectiveFullAccess": effective.full_access,
            "maxWorkers": self.max_workers,
            "maxChallengeRounds": self.max_challenge_rounds,
            "delegateExecution": self.delegate_execution
        })
    }

    pub fn require_enabled_provider(&self, id: &str) -> Result<()> {
        if !self.enabled_providers.iter().any(|item| item == id)
            || self
                .custom_acp_providers
                .iter()
                .any(|item| item.id == id && !item.enabled)
        {
            return Err(Error::Other(format!("协同设置中未启用 Agent {id}")));
        }
        Ok(())
    }
}

impl Default for CollabRuntimeSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            default_provider: default_provider(),
            enabled_providers: default_enabled_providers(),
            provider_paths: HashMap::new(),
            provider_responsibility_scopes: HashMap::new(),
            custom_acp_providers: Vec::new(),
            allow_writes: true,
            default_responsibility_scope: String::new(),
            default_allowed_paths: Vec::new(),
            default_workspace_mode: default_workspace_mode(),
            default_permission_policy: default_permission_policy(),
            session_permission_mode: None,
            max_workers: default_max_workers(),
            max_challenge_rounds: default_max_challenge_rounds(),
            delegate_execution: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WorkerConfigOptionChoice {
    pub value: String,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WorkerConfigOption {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub category: Option<String>,
    pub current_value: String,
    #[serde(default)]
    pub options: Vec<WorkerConfigOptionChoice>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WorkerUsage {
    pub used_tokens: u64,
    #[serde(default)]
    pub context_size: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct NormalizedEntry {
    pub id: String,
    pub seq: u64,
    pub kind: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub tool_call_id: Option<String>,
    #[serde(default)]
    pub tool_kind: Option<String>,
    #[serde(default)]
    pub tool_status: Option<String>,
    #[serde(default)]
    pub diff_path: Option<String>,
    #[serde(default)]
    pub old_text: Option<String>,
    #[serde(default)]
    pub new_text: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PermissionOption {
    pub option_id: String,
    pub name: String,
    pub kind: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PendingPermissionRequest {
    pub id: String,
    pub swarm_id: String,
    pub worker_name: String,
    #[serde(default)]
    pub tool_call_id: Option<String>,
    pub title: String,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub raw_input: Option<Value>,
    #[serde(default)]
    pub options: Vec<PermissionOption>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct BoardMessage {
    pub seq: u64,
    pub id: String,
    pub swarm_id: String,
    pub author: String,
    #[serde(default)]
    pub author_provider: Option<String>,
    #[serde(default)]
    pub mentions: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    pub text: String,
    #[serde(default)]
    pub reply_to_seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spill_path: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SwarmWorker {
    pub id: String,
    pub name: String,
    pub role: String,
    pub provider: String,
    pub protocol: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub thought_level: Option<String>,
    #[serde(default)]
    pub mode: Option<String>,
    pub workspace_mode: String,
    pub cwd: String,
    #[serde(default)]
    pub worktree_branch: Option<String>,
    pub write_allowed: bool,
    #[serde(default)]
    pub allowed_paths: Vec<String>,
    pub permission_policy: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assigned_permission_policy: Option<String>,
    #[serde(default)]
    pub full_access: bool,
    #[serde(default)]
    pub permission_caveat: Option<String>,
    #[serde(default)]
    pub clear_on_new_task: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forked_from: Option<String>,
    /// Confirmed outcome of the initial fork request. Old or pending workers omit it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forked: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_note: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence_refs: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub context_seqs: Vec<u64>,
    pub status: String,
    #[serde(default)]
    pub external_session_id: Option<String>,
    #[serde(default)]
    pub config_options: Vec<WorkerConfigOption>,
    #[serde(default)]
    pub entries: Vec<NormalizedEntry>,
    #[serde(skip)]
    pub(super) turn_start_seq: u64,
    #[serde(default)]
    pub changed_files: Vec<FileChangeRecord>,
    #[serde(default)]
    pub change_notice: Option<String>,
    #[serde(default)]
    pub challenge_round: u32,
    #[serde(default)]
    pub usage: Option<WorkerUsage>,
    #[serde(default)]
    pub last_summary: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SwarmSession {
    pub id: String,
    pub title: String,
    pub goal: String,
    pub cwd: String,
    #[serde(default)]
    pub claude_session_id: Option<String>,
    pub mode: String,
    pub status: String,
    pub max_workers: u32,
    pub max_challenge_rounds: u32,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default)]
    pub last_seq: u64,
    #[serde(default)]
    pub workers: Vec<SwarmWorker>,
    #[serde(default)]
    pub board: Vec<BoardMessage>,
    #[serde(default)]
    pub verifications: Vec<VerificationRecord>,
    #[serde(default)]
    pub pending_permissions: Vec<PendingPermissionRequest>,
}

#[allow(dead_code)]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum CollabEvent {
    SwarmUpdated {
        #[serde(rename = "swarmId")]
        swarm_id: String,
        swarm: SwarmSession,
    },
    BoardMessage {
        #[serde(rename = "swarmId")]
        swarm_id: String,
        message: BoardMessage,
    },
    WorkerUpdated {
        #[serde(rename = "swarmId")]
        swarm_id: String,
        worker: SwarmWorker,
    },
    WorkerEntry {
        #[serde(rename = "swarmId")]
        swarm_id: String,
        #[serde(rename = "workerName")]
        worker_name: String,
        entry: NormalizedEntry,
        #[serde(default)]
        append: bool,
    },
    PermissionRequested {
        #[serde(rename = "swarmId")]
        swarm_id: String,
        request: PendingPermissionRequest,
    },
    PermissionResolved {
        #[serde(rename = "swarmId")]
        swarm_id: String,
        #[serde(rename = "requestId")]
        request_id: String,
    },
    SwarmDeleted {
        #[serde(rename = "swarmId")]
        swarm_id: String,
    },
}

/// Strip markdown fenced code blocks (```` ``` ````) and inline code spans (`` `...` ``)
/// so mentions and tags inside code examples are ignored.
fn strip_code_spans(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    while i < len {
        if bytes[i] == b'`' {
            let mut ticks = 0;
            while i + ticks < len && bytes[i + ticks] == b'`' {
                ticks += 1;
            }
            if ticks >= 3 {
                // Fenced code block: skip until closing fence of at least `ticks` backticks.
                i += ticks;
                let mut closed = false;
                while i < len {
                    if bytes[i] == b'`' {
                        let mut close_ticks = 0;
                        while i + close_ticks < len && bytes[i + close_ticks] == b'`' {
                            close_ticks += 1;
                        }
                        i += close_ticks;
                        if close_ticks >= ticks {
                            closed = true;
                            break;
                        }
                    } else {
                        i += 1;
                    }
                }
                out.push(' ');
                if !closed {
                    break;
                }
            } else {
                // Inline code span: look for matching exact tick count before newline/end.
                let search_start = i + ticks;
                let mut j = search_start;
                let mut found_end = None;
                while j < len {
                    if bytes[j] == b'\n' {
                        break;
                    }
                    if bytes[j] == b'`' {
                        let mut close_ticks = 0;
                        while j + close_ticks < len && bytes[j + close_ticks] == b'`' {
                            close_ticks += 1;
                        }
                        if close_ticks == ticks {
                            found_end = Some(j + close_ticks);
                            break;
                        }
                        j += close_ticks;
                    } else {
                        j += 1;
                    }
                }
                if let Some(end_idx) = found_end {
                    out.push(' ');
                    i = end_idx;
                } else {
                    // Unmatched backtick: treat as literal text.
                    out.push_str(&text[i..i + ticks]);
                    i += ticks;
                }
            }
        } else {
            let ch = text[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }

    out
}

/// Extract deduplicated lowercase `@name` / `@all` mentions outside markdown code spans,
/// emails (`user@domain.com`), and npm scoped packages (`@scope/pkg`).
#[allow(dead_code)]
pub fn parse_board_mentions(text: &str) -> Vec<String> {
    let cleaned = strip_code_spans(text);
    let chars: Vec<(usize, char)> = cleaned.char_indices().collect();
    let mut seen = HashSet::new();
    let mut out = Vec::new();

    for idx in 0..chars.len() {
        let (_, ch) = chars[idx];
        if ch != '@' {
            continue;
        }
        // Reject emails / paths / identifiers directly preceding '@'.
        if idx > 0 {
            let prev = chars[idx - 1].1;
            if prev.is_ascii_alphanumeric()
                || matches!(prev, '_' | '.' | '-' | '+' | '/' | '\\' | '@')
            {
                continue;
            }
        }
        // Mention name must start with an ASCII alphanumeric char.
        let Some(&(_, first)) = chars.get(idx + 1) else {
            continue;
        };
        if !first.is_ascii_alphanumeric() {
            continue;
        }

        let mut end = idx + 1;
        while let Some(&(_, c)) = chars.get(end) {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                end += 1;
            } else {
                break;
            }
        }

        // Reject npm-style `@scope/package` or `@user.domain` email-like tails.
        if let Some(&(_, next)) = chars.get(end) {
            if next == '/' {
                continue;
            }
        }

        let start_byte = chars[idx + 1].0;
        let end_byte = chars.get(end).map_or(cleaned.len(), |(b, _)| *b);
        let raw_name = &cleaned[start_byte..end_byte];
        if raw_name.is_empty() || raw_name.len() > 32 {
            continue;
        }
        let lower = raw_name.to_ascii_lowercase();
        if seen.insert(lower.clone()) {
            out.push(lower);
        }
    }

    out
}

const KNOWN_BOARD_TAGS: &[&str] = &[
    "DECISION",
    "STATUS",
    "RESULT",
    "DONE",
    "QUESTION",
    "CHALLENGE",
];

/// Extract canonical uppercase board tags (`DECISION`, `STATUS`, `RESULT`, `DONE`,
/// `QUESTION`, `CHALLENGE`) from the **leading header prefix** of a message
/// (allowing leading whitespace, leading `@mention` tokens, and consecutive `[TAG]`
/// markers), stopping immediately once regular body prose starts.
#[allow(dead_code)]
pub fn parse_board_tags(text: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let mut rest = text;

    loop {
        rest = rest.trim_start();
        if rest.is_empty() {
            break;
        }
        if let Some(after_at) = rest.strip_prefix('@') {
            let mut end = 0;
            for (idx, ch) in after_at.char_indices() {
                if idx == 0 {
                    if ch.is_ascii_alphanumeric() {
                        end = ch.len_utf8();
                    } else {
                        break;
                    }
                } else if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                    end = idx + ch.len_utf8();
                } else {
                    break;
                }
            }
            if end == 0 || end > 32 || after_at[end..].starts_with('/') {
                break;
            }
            rest = &after_at[end..];
            if let Some(next_ch) = rest.chars().next() {
                if matches!(next_ch, ',' | '，' | ':' | '：' | ';' | '；') {
                    rest = &rest[next_ch.len_utf8()..];
                } else if !next_ch.is_whitespace() && next_ch != '[' {
                    break;
                }
            }
            continue;
        }
        if let Some(after_open) = rest.strip_prefix('[') {
            let Some(close_idx) = after_open.find(']') else {
                break;
            };
            let inner = after_open[..close_idx].trim();
            if inner.contains('\n') {
                break;
            }
            let upper = inner.to_ascii_uppercase();
            if !KNOWN_BOARD_TAGS.contains(&upper.as_str()) {
                break;
            }
            if seen.insert(upper.clone()) {
                out.push(upper);
            }
            rest = &after_open[close_idx + 1..];
            continue;
        }
        break;
    }

    out
}

const RESERVED_WORKER_NAMES: &[&str] = &["all", "coordinator", "user", "human", "system"];

/// Normalize and validate a worker roster name so it is safe for mentions, IDs,
/// git branches, and worktree directory segments.
///
/// Rules:
/// - Strips whitespace and any leading `@`.
/// - Lowercases ASCII characters and collapses whitespace into `-`.
/// - Must be 1..=32 ASCII chars starting with `[a-z0-9]` and containing only `[a-z0-9_-]`.
/// - Cannot be a reserved name (`all`, `coordinator`, `user`, `human`, `system`)
///   or start with `coordinator-`.
pub fn normalize_worker_name(raw: &str) -> Result<String> {
    let trimmed = raw.trim().trim_start_matches('@').trim();
    if trimmed.is_empty() {
        return Err(Error::Other("worker name cannot be empty".into()));
    }

    let mut normalized = String::with_capacity(trimmed.len());
    let mut prev_dash = false;
    for ch in trimmed.chars() {
        if ch.is_whitespace() {
            if !normalized.is_empty() && !prev_dash {
                normalized.push('-');
                prev_dash = true;
            }
        } else if ch.is_ascii_alphanumeric() {
            normalized.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if ch == '-' || ch == '_' {
            normalized.push(ch);
            prev_dash = ch == '-';
        } else {
            return Err(Error::Other(format!(
                "invalid character '{ch}' in worker name: {raw}"
            )));
        }
    }

    let normalized = normalized
        .trim_matches(|c| c == '-' || c == '_')
        .to_string();
    if normalized.is_empty() {
        return Err(Error::Other(format!("invalid worker name: {raw}")));
    }
    if normalized.len() > 32 {
        return Err(Error::Other(format!(
            "worker name exceeds 32 characters: {normalized}"
        )));
    }
    if !normalized
        .as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphanumeric)
    {
        return Err(Error::Other(format!(
            "worker name must start with an ASCII letter or digit: {normalized}"
        )));
    }
    if RESERVED_WORKER_NAMES.contains(&normalized.as_str())
        || normalized.starts_with("coordinator-")
    {
        return Err(Error::Other(format!(
            "worker name '{normalized}' is reserved"
        )));
    }

    Ok(normalized)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coordinator_status_omits_launch_details_and_dispatch_respects_enabled_providers() {
        let mut settings = CollabRuntimeSettings::default();
        let custom: CustomAcpProviderConfig = serde_json::from_value(serde_json::json!({
            "id":"worker", "label":"Test", "command":"fixture-launch", "args":["fixture-argument"],
            "env":{"API_KEY":"fixture-value"}, "enabled":false
        }))
        .unwrap();
        settings
            .provider_paths
            .insert("worker".into(), "fixture-path".into());
        settings.custom_acp_providers.push(custom);
        settings.enabled_providers.push("worker".into());
        let status = settings.coordinator_status();
        assert_eq!(
            status["enabledProviders"],
            serde_json::json!(["antigravity", "claude", "worker"])
        );
        assert!(!status.to_string().contains("fixture-"));
        assert!(settings.require_enabled_provider("worker").is_err());
        assert!(settings.require_enabled_provider("codex").is_err());
        assert!(settings.require_enabled_provider("claude").is_ok());
    }

    #[test]
    fn runtime_settings_defaults_match_contract() {
        let settings = CollabRuntimeSettings::default();
        assert!(!settings.enabled);
        assert!(settings.allow_writes);
        assert_eq!(settings.default_provider, "antigravity");
        assert_eq!(settings.enabled_providers, vec!["antigravity", "claude"]);
        assert_eq!(settings.default_workspace_mode, "inherit");
        assert_eq!(settings.default_permission_policy, "follow_session");
        assert_eq!(settings.session_permission_mode, None);
        assert_eq!(settings.max_workers, 4);
        assert_eq!(settings.max_challenge_rounds, 3);

        let value = serde_json::to_value(&settings).unwrap();
        assert_eq!(value["allowWrites"], true);
        assert_eq!(value["defaultProvider"], "antigravity");
        assert_eq!(value["defaultWorkspaceMode"], "inherit");
        assert_eq!(value["defaultPermissionPolicy"], "follow_session");
        assert_eq!(value["sessionPermissionMode"], Value::Null);
        assert_eq!(value["maxWorkers"], 4);
        assert_eq!(value["maxChallengeRounds"], 3);
        assert_eq!(value["customAcpProviders"], serde_json::json!([]));

        // Empty JSON object deserializes using defaults cleanly.
        let from_empty: CollabRuntimeSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(from_empty, settings);

        // coordinator_status exposes sessionPermissionMode and effective policy fields.
        let mut full_settings = settings.clone();
        full_settings.session_permission_mode = Some("fullAccess".into());
        let status = full_settings.coordinator_status();
        assert_eq!(status["sessionPermissionMode"], "fullAccess");
        assert_eq!(status["effectiveWriteAllowed"], true);
        assert_eq!(status["effectivePermissionPolicy"], "auto_allow");
        assert_eq!(status["effectiveFullAccess"], true);
    }

    #[test]
    fn resolve_effective_policy_covers_all_session_modes_and_overrides() {
        let with_mode = |policy: &str, allow_writes: bool, session_mode: Option<&str>| {
            CollabRuntimeSettings {
                default_permission_policy: policy.into(),
                allow_writes,
                session_permission_mode: session_mode.map(str::to_string),
                ..CollabRuntimeSettings::default()
            }
            .resolve_effective_policy()
        };

        // follow_session across all 5 session modes (+ None/unknown).
        assert_eq!(
            with_mode("follow_session", false, Some("bypassPermissions")),
            EffectiveCollabPolicy {
                write_allowed: true,
                permission_policy: "auto_allow".into(),
                full_access: true,
            }
        );
        assert_eq!(
            with_mode("follow_session", false, Some("fullAccess")),
            EffectiveCollabPolicy {
                write_allowed: true,
                permission_policy: "auto_allow".into(),
                full_access: true,
            }
        );
        assert_eq!(
            with_mode("follow_session", false, Some("acceptEdits")),
            EffectiveCollabPolicy {
                write_allowed: true,
                permission_policy: "accept_edits".into(),
                full_access: false,
            }
        );
        assert_eq!(
            with_mode("follow_session", true, Some("plan")),
            EffectiveCollabPolicy {
                write_allowed: false,
                permission_policy: "read_only".into(),
                full_access: false,
            }
        );
        assert_eq!(
            with_mode("follow_session", false, Some("default")),
            EffectiveCollabPolicy {
                write_allowed: true,
                permission_policy: "ask_user".into(),
                full_access: false,
            }
        );
        assert_eq!(
            with_mode("", false, None),
            EffectiveCollabPolicy {
                write_allowed: true,
                permission_policy: "ask_user".into(),
                full_access: false,
            }
        );

        // Explicit policy overrides: read_only, auto_allow, ask_user.
        assert_eq!(
            with_mode("read_only", true, Some("bypassPermissions")),
            EffectiveCollabPolicy {
                write_allowed: false,
                permission_policy: "read_only".into(),
                full_access: false,
            }
        );
        assert_eq!(
            with_mode("auto_allow", true, Some("bypassPermissions")),
            EffectiveCollabPolicy {
                write_allowed: true,
                permission_policy: "auto_allow".into(),
                full_access: true,
            }
        );
        assert_eq!(
            with_mode("auto_allow", true, Some("fullAccess")),
            EffectiveCollabPolicy {
                write_allowed: true,
                permission_policy: "auto_allow".into(),
                full_access: true,
            }
        );
        assert_eq!(
            with_mode("auto_allow", true, Some("default")),
            EffectiveCollabPolicy {
                write_allowed: true,
                permission_policy: "auto_allow".into(),
                full_access: false,
            }
        );
        assert_eq!(
            with_mode("auto_allow", false, Some("fullAccess")),
            EffectiveCollabPolicy {
                write_allowed: false,
                permission_policy: "read_only".into(),
                full_access: false,
            }
        );
        assert_eq!(
            with_mode("ask_user", true, Some("bypassPermissions")),
            EffectiveCollabPolicy {
                write_allowed: true,
                permission_policy: "ask_user".into(),
                full_access: false,
            }
        );
        assert_eq!(
            with_mode("ask_user", false, Some("bypassPermissions")),
            EffectiveCollabPolicy {
                write_allowed: false,
                permission_policy: "read_only".into(),
                full_access: false,
            }
        );
    }

    #[test]
    fn collab_event_serde_matches_camel_case_wire_contract() {
        let entry = NormalizedEntry {
            id: "e1".into(),
            seq: 7,
            kind: "message".into(),
            title: None,
            text: Some("hello".into()),
            tool_call_id: None,
            tool_kind: None,
            tool_status: None,
            diff_path: None,
            old_text: None,
            new_text: None,
            created_at: "2026-12-08T00:00:00Z".into(),
        };
        let event = CollabEvent::WorkerEntry {
            swarm_id: "sw-1".into(),
            worker_name: "reviewer".into(),
            entry,
            append: true,
        };
        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(json["type"], "workerEntry");
        assert_eq!(json["swarmId"], "sw-1");
        assert_eq!(json["workerName"], "reviewer");
        assert_eq!(json["append"], true);
        assert_eq!(json["entry"]["seq"], 7);

        let resolved = CollabEvent::PermissionResolved {
            swarm_id: "sw-1".into(),
            request_id: "req-9".into(),
        };
        let resolved_json = serde_json::to_value(&resolved).unwrap();
        assert_eq!(resolved_json["type"], "permissionResolved");
        assert_eq!(resolved_json["swarmId"], "sw-1");
        assert_eq!(resolved_json["requestId"], "req-9");

        let deleted = CollabEvent::SwarmDeleted {
            swarm_id: "sw-1".into(),
        };
        let deleted_json = serde_json::to_value(&deleted).unwrap();
        assert_eq!(deleted_json["type"], "swarmDeleted");
        assert_eq!(deleted_json["swarmId"], "sw-1");

        let roundtrip: CollabEvent = serde_json::from_value(json).unwrap();
        assert_eq!(roundtrip, event);
    }

    #[test]
    fn parse_board_mentions_filters_code_emails_and_scoped_packages() {
        let text = "\
@Coordinator 请通知 @reviewer-1 和 @ALL，\
忽略 dev@example.com、@agentclientprotocol/codex-acp、\
`@inside-inline` 以及：\n```rust\n// @inside_fence\n```\n最后再抄送 @Reviewer-1 与（@architect_2）。";
        let mentions = parse_board_mentions(text);
        assert_eq!(
            mentions,
            vec!["coordinator", "reviewer-1", "all", "architect_2"]
        );
    }

    #[test]
    fn parse_board_tags_only_extracts_leading_header_tags() {
        assert_eq!(
            parse_board_tags(
                "@coordinator [done] [DECISION] 采用 ACP，正文里的 [RESULT] 和 [QUESTION] 忽略"
            ),
            vec!["DONE", "DECISION"]
        );
        assert_eq!(
            parse_board_tags("[STATUS] [CHALLENGE] @coder 请修复第 42 行，完成后发 [RESULT]"),
            vec!["STATUS", "CHALLENGE"]
        );
        assert_eq!(
            parse_board_tags("@coordinator [RESULT] 已完成修改并验证通过"),
            vec!["RESULT"]
        );
        assert_eq!(
            parse_board_tags("@copy-auditor 请审查文案，完成后把结论作为 [RESULT] 发到 board"),
            Vec::<String>::new()
        );
        assert_eq!(
            parse_board_tags("`[RESULT]` 代码块内的标签忽略"),
            Vec::<String>::new()
        );
        assert_eq!(
            parse_board_tags("[UNKNOWN] [RESULT] 非法标签后停止扫描"),
            Vec::<String>::new()
        );
        assert_eq!(
            parse_board_tags("@coordinator: [RESULT] [result] 重复去重"),
            vec!["RESULT"]
        );
    }

    #[test]
    fn normalize_worker_name_validates_and_normalizes() {
        assert_eq!(
            normalize_worker_name("  @Reviewer_1 ").unwrap(),
            "reviewer_1"
        );
        assert_eq!(
            normalize_worker_name("Code  Auditor").unwrap(),
            "code-auditor"
        );
        assert!(normalize_worker_name("").is_err());
        assert!(normalize_worker_name("@all").is_err());
        assert!(normalize_worker_name("coordinator").is_err());
        assert!(normalize_worker_name("coordinator-2").is_err());
        assert!(normalize_worker_name("../escape").is_err());
        assert!(normalize_worker_name(&"a".repeat(33)).is_err());
    }

    #[test]
    fn board_message_and_swarm_worker_handoff_fields_are_backwards_compatible() {
        // Legacy JSON missing all new handoff/spill fields deserializes cleanly.
        let legacy_msg = serde_json::json!({
            "seq": 2,
            "id": "m-2",
            "swarmId": "sw-1",
            "author": "architect",
            "mentions": ["all"],
            "tags": ["DECISION"],
            "text": "[DECISION] Use SQLite",
            "createdAt": "2026-12-09T00:00:00Z"
        });
        let msg: BoardMessage = serde_json::from_value(legacy_msg).unwrap();
        assert_eq!(msg.spill_path, None);
        let serialized_msg = serde_json::to_value(&msg).unwrap();
        assert!(serialized_msg.get("spillPath").is_none());

        let mut msg_with_spill = msg.clone();
        msg_with_spill.spill_path = Some("/tmp/sw-1.spills/board-2.md".into());
        let spill_json = serde_json::to_value(&msg_with_spill).unwrap();
        assert_eq!(spill_json["spillPath"], "/tmp/sw-1.spills/board-2.md");

        let legacy_worker = serde_json::json!({
            "id": "w-1",
            "name": "coder",
            "role": "Backend",
            "provider": "codex",
            "protocol": "native_codex",
            "workspaceMode": "inherit",
            "cwd": "/repo",
            "writeAllowed": true,
            "permissionPolicy": "auto_allow",
            "status": "idle",
            "createdAt": "2026-12-09T00:00:00Z",
            "updatedAt": "2026-12-09T00:00:00Z"
        });
        let mut worker: SwarmWorker = serde_json::from_value(legacy_worker).unwrap();
        assert_eq!(worker.context_mode, None);
        assert_eq!(worker.forked_from, None);
        assert_eq!(worker.context_note, None);
        assert!(worker.evidence_refs.is_empty());
        assert!(worker.context_seqs.is_empty());

        let empty_json = serde_json::to_value(&worker).unwrap();
        assert!(empty_json.get("contextMode").is_none());
        assert!(empty_json.get("forkedFrom").is_none());
        assert!(empty_json.get("contextNote").is_none());
        assert!(empty_json.get("evidenceRefs").is_none());
        assert!(empty_json.get("contextSeqs").is_none());

        worker.context_mode = Some("fork".into());
        worker.forked_from = Some("lead".into());
        worker.context_note = Some("Auth uses RS256".into());
        worker.evidence_refs = vec!["src/auth.rs:42".into(), "#2".into()];
        worker.context_seqs = vec![2, 5];
        let populated = serde_json::to_value(&worker).unwrap();
        assert_eq!(populated["contextMode"], "fork");
        assert_eq!(populated["forkedFrom"], "lead");
        assert_eq!(populated["contextNote"], "Auth uses RS256");
        assert_eq!(
            populated["evidenceRefs"],
            serde_json::json!(["src/auth.rs:42", "#2"])
        );
        assert_eq!(populated["contextSeqs"], serde_json::json!([2, 5]));
        let roundtrip: SwarmWorker = serde_json::from_value(populated).unwrap();
        assert_eq!(roundtrip, worker);
    }
}
