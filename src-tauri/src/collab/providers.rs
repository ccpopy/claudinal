//! Collaboration provider discovery, ACP probing, and interactive login helpers.
//!
//! Built-in providers: `antigravity` (ACP via `agy acp`), `codex` (`codex-acp`
//! preferred, fallback to native `codex exec`), `claude` (native CLI), and
//! `opencode` (`opencode acp` preferred, fallback to native `opencode run`),
//! plus arbitrary user-configured custom ACP servers (`CustomAcpProviderConfig`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::process::Command;

use crate::child_process::hide_tokio_window;
use crate::collab::acp::{probe_acp_initialize, resolve_spawn_command};
use crate::collab::types::CustomAcpProviderConfig;
use crate::error::{Error, Result};

const CLI_PROBE_TIMEOUT: Duration = Duration::from_secs(5);

pub const ANTIGRAVITY_PERMISSION_CAVEAT: &str =
    "Antigravity ACP 内置工具可能直接执行而跳过宿主审批回调，写任务建议开启 Worktree 隔离。";

const ANTIGRAVITY_DOCS_URL: &str = "https://antigravity.google/docs/cli/reference";
const CODEX_DOCS_URL: &str = "https://developers.openai.com/codex/noninteractive";
const CLAUDE_DOCS_URL: &str = "https://code.claude.com/docs/en/cli-reference";
const OPENCODE_DOCS_URL: &str = "https://opencode.ai/docs/cli/";

const CODEX_REQUIRED_FLAGS: &[&str] = &[
    "--json",
    "--cd",
    "--sandbox",
    "--output-last-message",
    "--output-schema",
    "--skip-git-repo-check",
];
const CLAUDE_REQUIRED_FLAGS: &[&str] = &[
    "--mcp-config",
    "--input-format",
    "--output-format",
    "--permission-mode",
];
const OPENCODE_NATIVE_REQUIRED_FLAGS: &[&str] = &["run", "--format", "--session", "--continue"];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CollabProviderStatus {
    pub id: String,
    pub label: String,
    pub protocol: String,
    pub installed: bool,
    pub ready: bool,
    pub path: Option<String>,
    pub version: Option<String>,
    pub help_ok: bool,
    pub is_custom: bool,
    pub supports_session_persistence: bool,
    pub supports_streaming: bool,
    pub permission_caveat: Option<String>,
    pub auth_hint: Option<String>,
    pub detected_flags: Vec<String>,
    pub missing_flags: Vec<String>,
    pub docs_url: String,
    pub message: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderPathOverride {
    pub provider: String,
    pub path: String,
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct ResolvedProviderLaunch {
    pub id: String,
    pub label: String,
    pub protocol: String,
    pub executable: PathBuf,
    pub base_args: Vec<String>,
    pub env: HashMap<String, String>,
    pub is_antigravity: bool,
    pub permission_caveat: Option<String>,
}

#[derive(Clone, Debug)]
struct DiscoveryEnv {
    home_dir: Option<PathBuf>,
    local_app_data: Option<PathBuf>,
    app_data: Option<PathBuf>,
}

impl DiscoveryEnv {
    fn system() -> Self {
        Self {
            home_dir: std::env::var_os("USERPROFILE")
                .map(PathBuf::from)
                .or_else(dirs::home_dir),
            local_app_data: std::env::var_os("LOCALAPPDATA")
                .map(PathBuf::from)
                .or_else(dirs::data_local_dir),
            app_data: std::env::var_os("APPDATA")
                .map(PathBuf::from)
                .or_else(dirs::config_dir),
        }
    }
}

/// Decoy filenames observed on Windows/macOS Antigravity installations that are
/// NOT the `agy` CLI (Electron desktop app, IDE launcher, internal shims).
pub fn is_antigravity_decoy(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let lower = name.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "antigravity.exe"
            | "antigravity"
            | "antigravity-ide.cmd"
            | "antigravity-ide.bat"
            | "antigravity-ide"
            | "agy-node.cmd"
            | "agy-node.bat"
            | "agentapi.bat"
            | "agentapi.cmd"
    )
}

pub async fn detect_providers_with_custom(
    overrides: Option<Vec<ProviderPathOverride>>,
    custom_providers: Option<Vec<CustomAcpProviderConfig>>,
) -> Result<Vec<CollabProviderStatus>> {
    let overrides = override_map(overrides);
    let env = DiscoveryEnv::system();

    let (antigravity, codex, claude, opencode) = tokio::join!(
        detect_antigravity(&overrides, &env),
        detect_codex(&overrides, &env),
        detect_claude(&overrides, &env),
        detect_opencode(&overrides, &env),
    );
    let mut out = vec![antigravity, codex, claude, opencode];

    for custom in custom_providers.unwrap_or_default() {
        if custom.id.trim().is_empty() {
            continue;
        }
        out.push(detect_custom_acp(&custom, &overrides, &env));
    }
    Ok(out)
}

pub async fn detect_provider_with_custom(
    provider_id: String,
    overrides: Option<Vec<ProviderPathOverride>>,
    custom_providers: Option<Vec<CustomAcpProviderConfig>>,
) -> Result<CollabProviderStatus> {
    let overrides = override_map(overrides);
    let env = DiscoveryEnv::system();

    match provider_id.as_str() {
        "antigravity" => Ok(detect_antigravity(&overrides, &env).await),
        "codex" => Ok(detect_codex(&overrides, &env).await),
        "claude" => Ok(detect_claude(&overrides, &env).await),
        "opencode" => Ok(detect_opencode(&overrides, &env).await),
        other => {
            if let Some(custom) = custom_providers
                .unwrap_or_default()
                .into_iter()
                .find(|c| c.id == other)
            {
                return Ok(detect_custom_acp(&custom, &overrides, &env));
            }
            Err(Error::Other(format!("unknown provider: {other}")))
        }
    }
}

/// Perform a live ACP v1 `initialize` handshake (10s timeout) against an ACP-capable
/// built-in or custom provider and return an enriched `CollabProviderStatus`.
#[allow(dead_code)]
pub async fn probe_acp_provider_status(
    provider_id: String,
    overrides: Option<Vec<ProviderPathOverride>>,
    custom_providers: Option<Vec<CustomAcpProviderConfig>>,
) -> Result<CollabProviderStatus> {
    let overrides_map = override_map(overrides.clone());
    let custom_list = custom_providers.clone().unwrap_or_default();
    let mut status =
        detect_provider_with_custom(provider_id.clone(), overrides, custom_providers).await?;

    if !status.installed {
        return Ok(status);
    }
    if status.protocol != "acp" {
        status.message = format!(
            "当前 Provider 使用 {} 协议，非 ACP 模式（无需 ACP 握手）",
            status.protocol
        );
        return Ok(status);
    }

    let launch = resolve_provider_launch(&provider_id, &overrides_map, &custom_list).await?;
    let cwd = std::env::current_dir().unwrap_or_else(|_| std::env::temp_dir());
    match probe_acp_initialize(launch.executable, launch.base_args, cwd, launch.env).await {
        Ok(init) => {
            status.ready = true;
            status.help_ok = true;
            if let Some(ver) = init.agent_version.clone() {
                status.version = Some(ver);
            }
            let agent_desc = match (&init.agent_name, &init.agent_version) {
                (Some(name), Some(ver)) => format!("{name} {ver}"),
                (Some(name), None) => name.clone(),
                _ => status.label.clone(),
            };
            status.message = format!("ACP v{} 握手成功：{agent_desc}", init.protocol_version);
            Ok(status)
        }
        Err(err) => {
            tracing::warn!(provider = %provider_id, "ACP initialize probe failed: {err}");
            status.ready = false;
            status.help_ok = false;
            status.message = "ACP 握手未通过，请确认命令路径与登录状态".into();
            Ok(status)
        }
    }
}

/// Spawn an interactive terminal window for CLI authentication (e.g., `agy acp --login`).
#[allow(dead_code)]
pub fn open_provider_login_terminal(
    provider_id: &str,
    overrides: Option<Vec<ProviderPathOverride>>,
) -> Result<()> {
    let overrides = override_map(overrides);
    let env = DiscoveryEnv::system();

    let (exe_path, login_args): (PathBuf, Vec<&str>) = match provider_id {
        "antigravity" => {
            let path = resolve_antigravity_executable(&overrides, &env)
                .ok_or_else(|| Error::Other("未找到 agy CLI，请先安装 Antigravity CLI".into()))?;
            (path, vec!["acp", "--login"])
        }
        "claude" => {
            let path = resolve_claude_executable(&overrides, &env)
                .ok_or_else(|| Error::Other("未找到 claude CLI".into()))?;
            (path, vec!["auth", "login"])
        }
        "codex" => {
            let path = resolve_codex_cli_executable(&overrides, &env)
                .ok_or_else(|| Error::Other("未找到 codex CLI".into()))?;
            (path, vec!["login"])
        }
        "opencode" => {
            let path = resolve_opencode_executable(&overrides, &env)
                .ok_or_else(|| Error::Other("未找到 opencode CLI".into()))?;
            (path, vec!["auth", "login"])
        }
        other => {
            return Err(Error::Other(format!(
                "provider '{other}' does not have a built-in terminal login command"
            )));
        }
    };

    launch_interactive_terminal(&exe_path, &login_args)
}

pub fn provider_path_overrides_from_env() -> HashMap<String, PathBuf> {
    let raw = match std::env::var("CLAUDINAL_COLLAB_PROVIDER_PATHS") {
        Ok(raw) => raw,
        Err(_) => return HashMap::new(),
    };
    let parsed = serde_json::from_str::<HashMap<String, String>>(&raw).unwrap_or_default();
    parsed
        .into_iter()
        .filter(|(_, path)| !path.trim().is_empty())
        .map(|(provider, path)| (provider, PathBuf::from(path)))
        .collect()
}

/// Resolve executable, protocol, base args, and custom env for launching a worker.
#[allow(dead_code)]
pub async fn resolve_provider_launch(
    provider_id: &str,
    overrides: &HashMap<String, PathBuf>,
    custom_providers: &[CustomAcpProviderConfig],
) -> Result<ResolvedProviderLaunch> {
    let env = DiscoveryEnv::system();
    match provider_id {
        "antigravity" => {
            let exe = resolve_antigravity_executable(overrides, &env)
                .ok_or_else(|| Error::Other("未找到 agy CLI，请先安装 Antigravity CLI".into()))?;
            Ok(ResolvedProviderLaunch {
                id: "antigravity".into(),
                label: "Antigravity (ACP)".into(),
                protocol: "acp".into(),
                executable: exe,
                base_args: vec!["acp".into()],
                env: HashMap::new(),
                is_antigravity: true,
                permission_caveat: Some(ANTIGRAVITY_PERMISSION_CAVEAT.into()),
            })
        }
        "codex" => {
            if let Some(exe) = resolve_codex_acp_executable(overrides, &env) {
                Ok(ResolvedProviderLaunch {
                    id: "codex".into(),
                    label: "Codex (ACP)".into(),
                    protocol: "acp".into(),
                    executable: exe,
                    base_args: vec![],
                    env: HashMap::new(),
                    is_antigravity: false,
                    permission_caveat: None,
                })
            } else if let Some(exe) = resolve_codex_cli_executable(overrides, &env) {
                Ok(ResolvedProviderLaunch {
                    id: "codex".into(),
                    label: "Codex".into(),
                    protocol: "native_codex".into(),
                    executable: exe,
                    base_args: vec![],
                    env: HashMap::new(),
                    is_antigravity: false,
                    permission_caveat: None,
                })
            } else {
                Err(Error::Other("未找到 codex-acp 或 codex CLI".into()))
            }
        }
        "claude" => {
            let exe = resolve_claude_executable(overrides, &env)
                .ok_or_else(|| Error::Other("未找到 claude CLI".into()))?;
            Ok(ResolvedProviderLaunch {
                id: "claude".into(),
                label: "Claude Code".into(),
                protocol: "native_claude".into(),
                executable: exe,
                base_args: vec![],
                env: HashMap::new(),
                is_antigravity: false,
                permission_caveat: None,
            })
        }
        "opencode" => {
            let exe = resolve_opencode_executable(overrides, &env)
                .ok_or_else(|| Error::Other("未找到 opencode CLI".into()))?;
            let supports_acp = run_capture(&exe, &["acp", "--help"]).await.is_ok();
            Ok(ResolvedProviderLaunch {
                id: "opencode".into(),
                label: if supports_acp {
                    "OpenCode (ACP)".into()
                } else {
                    "OpenCode".into()
                },
                protocol: if supports_acp {
                    "acp".into()
                } else {
                    "native_opencode".into()
                },
                executable: exe,
                base_args: if supports_acp {
                    vec!["acp".into()]
                } else {
                    vec![]
                },
                env: HashMap::new(),
                is_antigravity: false,
                permission_caveat: None,
            })
        }
        other => {
            let custom = custom_providers
                .iter()
                .find(|c| c.id == other)
                .ok_or_else(|| Error::Other(format!("unknown provider: {other}")))?;
            let exe = resolve_custom_command(custom, overrides, &env).ok_or_else(|| {
                Error::Other(format!(
                    "未找到自定义 ACP 命令 {} ({})",
                    custom.command, custom.id
                ))
            })?;
            Ok(ResolvedProviderLaunch {
                id: custom.id.clone(),
                label: custom.label.clone(),
                protocol: "acp".into(),
                executable: exe,
                base_args: custom.args.clone(),
                env: custom.env.clone(),
                is_antigravity: false,
                permission_caveat: None,
            })
        }
    }
}

// ---------------------------------------------------------------------------
// Per-provider discovery & status builders
// ---------------------------------------------------------------------------

async fn detect_antigravity(
    overrides: &HashMap<String, PathBuf>,
    env: &DiscoveryEnv,
) -> CollabProviderStatus {
    let auth_hint = Some("如未登录，可在设置中点击“终端登录”执行 agy acp --login".to_string());
    let caveat = Some(ANTIGRAVITY_PERMISSION_CAVEAT.to_string());

    if let Some(override_path) = overrides.get("antigravity") {
        if is_antigravity_decoy(override_path) {
            return CollabProviderStatus {
                id: "antigravity".into(),
                label: "Antigravity (ACP)".into(),
                protocol: "acp".into(),
                installed: false,
                ready: false,
                path: Some(override_path.display().to_string()),
                version: None,
                help_ok: false,
                is_custom: false,
                supports_session_persistence: true,
                supports_streaming: true,
                permission_caveat: caveat,
                auth_hint,
                detected_flags: vec![],
                missing_flags: vec!["acp".into()],
                docs_url: ANTIGRAVITY_DOCS_URL.into(),
                message: "所选路径是桌面端/内部启动器而非 agy CLI，请选择 agy.exe / agy".into(),
            };
        }
    }

    let Some(path) = resolve_antigravity_executable(overrides, env) else {
        return CollabProviderStatus {
            id: "antigravity".into(),
            label: "Antigravity (ACP)".into(),
            protocol: "acp".into(),
            installed: false,
            ready: false,
            path: None,
            version: None,
            help_ok: false,
            is_custom: false,
            supports_session_persistence: true,
            supports_streaming: true,
            permission_caveat: caveat,
            auth_hint,
            detected_flags: vec![],
            missing_flags: vec!["acp".into()],
            docs_url: ANTIGRAVITY_DOCS_URL.into(),
            message: "未找到 agy CLI（已检查 PATH 与常见安装目录）".into(),
        };
    };

    let (help, version_out) = tokio::join!(
        run_capture(&path, &["acp", "--help"]),
        run_capture(&path, &["--version"])
    );
    let version = extract_first_line(version_out.ok());
    let (help_ok, detected_flags, missing_flags, message) = match help {
        Ok(text) => {
            let mut detected = vec!["acp".to_string()];
            for flag in ["--login", "--sandbox", "--add-dir"] {
                if text.contains(flag) {
                    detected.push(flag.to_string());
                }
            }
            (
                true,
                detected,
                vec![],
                "已就绪（ACP v1），可用于蜂群协作与流式交互".to_string(),
            )
        }
        Err(err) => {
            tracing::warn!(
                path = %path.display(),
                "antigravity `acp --help` probe failed: {err}"
            );
            (
                false,
                vec![],
                vec!["acp".to_string()],
                "已检测到 agy，但 ACP 模式暂未就绪，请检查 CLI 版本或登录状态".to_string(),
            )
        }
    };

    CollabProviderStatus {
        id: "antigravity".into(),
        label: "Antigravity (ACP)".into(),
        protocol: "acp".into(),
        installed: true,
        ready: help_ok,
        path: Some(path.display().to_string()),
        version,
        help_ok,
        is_custom: false,
        supports_session_persistence: true,
        supports_streaming: true,
        permission_caveat: caveat,
        auth_hint,
        detected_flags,
        missing_flags,
        docs_url: ANTIGRAVITY_DOCS_URL.into(),
        message,
    }
}

async fn detect_codex(
    overrides: &HashMap<String, PathBuf>,
    env: &DiscoveryEnv,
) -> CollabProviderStatus {
    // 1) Prefer `codex-acp` (full ACP v1 streaming, steering, configOptions, permissions).
    if let Some(acp_path) = resolve_codex_acp_executable(overrides, env) {
        let (help, version_out) = tokio::join!(
            run_capture(&acp_path, &["--help"]),
            run_capture(&acp_path, &["--version"])
        );
        let version = extract_first_line(version_out.ok());
        let help_ok = help.is_ok();
        return CollabProviderStatus {
            id: "codex".into(),
            label: "Codex".into(),
            protocol: "acp".into(),
            installed: true,
            ready: true,
            path: Some(acp_path.display().to_string()),
            version,
            help_ok,
            is_custom: false,
            supports_session_persistence: true,
            supports_streaming: true,
            permission_caveat: None,
            auth_hint: Some("使用 ChatGPT OAuth 或 OPENAI_API_KEY".into()),
            detected_flags: vec!["acp".into()],
            missing_flags: vec![],
            docs_url: CODEX_DOCS_URL.into(),
            message: "已检测到 codex-acp（ACP 模式），支持流式协作".into(),
        };
    }

    // 2) Fallback to native `codex` CLI (`codex exec --json`).
    let Some(cli_path) = resolve_codex_cli_executable(overrides, env) else {
        return CollabProviderStatus {
            id: "codex".into(),
            label: "Codex".into(),
            protocol: "native_codex".into(),
            installed: false,
            ready: false,
            path: None,
            version: None,
            help_ok: false,
            is_custom: false,
            supports_session_persistence: true,
            supports_streaming: true,
            permission_caveat: None,
            auth_hint: Some("安装 codex-acp 可启用完整 ACP 模式，或安装 codex CLI".into()),
            detected_flags: vec![],
            missing_flags: CODEX_REQUIRED_FLAGS.iter().map(|s| (*s).into()).collect(),
            docs_url: CODEX_DOCS_URL.into(),
            message: "未找到 codex-acp 或 codex CLI".into(),
        };
    };

    detect_native_cli_status(
        "codex",
        "Codex",
        "native_codex",
        &cli_path,
        &["exec", "--help"],
        &["--version"],
        CODEX_REQUIRED_FLAGS,
        CODEX_DOCS_URL,
        Some("已使用原生 Codex CLI；安装 codex-acp 可解锁 ACP 审批与配置切换".into()),
    )
    .await
}

async fn detect_claude(
    overrides: &HashMap<String, PathBuf>,
    env: &DiscoveryEnv,
) -> CollabProviderStatus {
    let Some(path) = resolve_claude_executable(overrides, env) else {
        return CollabProviderStatus {
            id: "claude".into(),
            label: "Claude Code".into(),
            protocol: "native_claude".into(),
            installed: false,
            ready: false,
            path: None,
            version: None,
            help_ok: false,
            is_custom: false,
            supports_session_persistence: true,
            supports_streaming: true,
            permission_caveat: None,
            auth_hint: None,
            detected_flags: vec![],
            missing_flags: CLAUDE_REQUIRED_FLAGS.iter().map(|s| (*s).into()).collect(),
            docs_url: CLAUDE_DOCS_URL.into(),
            message: "未找到 claude CLI".into(),
        };
    };

    detect_native_cli_status(
        "claude",
        "Claude Code",
        "native_claude",
        &path,
        &["--help"],
        &["--version"],
        CLAUDE_REQUIRED_FLAGS,
        CLAUDE_DOCS_URL,
        None,
    )
    .await
}

async fn detect_opencode(
    overrides: &HashMap<String, PathBuf>,
    env: &DiscoveryEnv,
) -> CollabProviderStatus {
    let Some(path) = resolve_opencode_executable(overrides, env) else {
        return CollabProviderStatus {
            id: "opencode".into(),
            label: "OpenCode".into(),
            protocol: "native_opencode".into(),
            installed: false,
            ready: false,
            path: None,
            version: None,
            help_ok: false,
            is_custom: false,
            supports_session_persistence: true,
            supports_streaming: true,
            permission_caveat: None,
            auth_hint: None,
            detected_flags: vec![],
            missing_flags: OPENCODE_NATIVE_REQUIRED_FLAGS
                .iter()
                .map(|s| (*s).into())
                .collect(),
            docs_url: OPENCODE_DOCS_URL.into(),
            message: "未找到 opencode CLI".into(),
        };
    };

    let (acp_help, version_out) = tokio::join!(
        run_capture(&path, &["acp", "--help"]),
        run_capture(&path, &["--version"])
    );
    if acp_help.is_ok() {
        return CollabProviderStatus {
            id: "opencode".into(),
            label: "OpenCode".into(),
            protocol: "acp".into(),
            installed: true,
            ready: true,
            path: Some(path.display().to_string()),
            version: extract_first_line(version_out.ok()),
            help_ok: true,
            is_custom: false,
            supports_session_persistence: true,
            supports_streaming: true,
            permission_caveat: None,
            auth_hint: None,
            detected_flags: vec!["acp".into()],
            missing_flags: vec![],
            docs_url: OPENCODE_DOCS_URL.into(),
            message: "已就绪（opencode acp 模式），支持流式协作".into(),
        };
    }

    detect_native_cli_status(
        "opencode",
        "OpenCode",
        "native_opencode",
        &path,
        &["run", "--help"],
        &["--version"],
        OPENCODE_NATIVE_REQUIRED_FLAGS,
        OPENCODE_DOCS_URL,
        None,
    )
    .await
}

fn detect_custom_acp(
    custom: &CustomAcpProviderConfig,
    overrides: &HashMap<String, PathBuf>,
    env: &DiscoveryEnv,
) -> CollabProviderStatus {
    let resolved = resolve_custom_command(custom, overrides, env);
    let installed = resolved.is_some();
    CollabProviderStatus {
        id: custom.id.clone(),
        label: if custom.label.trim().is_empty() {
            custom.id.clone()
        } else {
            custom.label.clone()
        },
        protocol: "acp".into(),
        installed,
        ready: installed,
        path: resolved.map(|p| p.display().to_string()),
        version: None,
        help_ok: installed,
        is_custom: true,
        supports_session_persistence: true,
        supports_streaming: true,
        permission_caveat: None,
        auth_hint: None,
        detected_flags: if installed {
            vec!["acp".into()]
        } else {
            vec![]
        },
        missing_flags: vec![],
        docs_url: "https://agentclientprotocol.com/".into(),
        message: if installed {
            "已定位自定义 ACP 命令，可点击“测试 ACP 握手”验证".into()
        } else {
            format!("未找到自定义 ACP 命令：{}", custom.command)
        },
    }
}

#[allow(clippy::too_many_arguments)]
async fn detect_native_cli_status(
    id: &str,
    label: &str,
    protocol: &str,
    path: &Path,
    help_args: &[&str],
    version_args: &[&str],
    required_flags: &[&str],
    docs_url: &str,
    auth_hint: Option<String>,
) -> CollabProviderStatus {
    let (help, version_out) = tokio::join!(
        run_capture(path, help_args),
        run_capture(path, version_args)
    );
    let version = extract_first_line(version_out.ok());
    match help {
        Ok(text) => {
            let detected_flags = required_flags
                .iter()
                .filter(|flag| text.contains(*flag))
                .map(|flag| (*flag).to_string())
                .collect::<Vec<_>>();
            let missing_flags = required_flags
                .iter()
                .filter(|flag| !text.contains(*flag))
                .map(|flag| (*flag).to_string())
                .collect::<Vec<_>>();
            let help_ok = missing_flags.is_empty();
            CollabProviderStatus {
                id: id.into(),
                label: label.into(),
                protocol: protocol.into(),
                installed: true,
                ready: help_ok,
                path: Some(path.display().to_string()),
                version,
                help_ok,
                is_custom: false,
                supports_session_persistence: true,
                supports_streaming: true,
                permission_caveat: None,
                auth_hint,
                detected_flags,
                missing_flags: missing_flags.clone(),
                docs_url: docs_url.into(),
                message: if help_ok {
                    "参数匹配，可用于协同".into()
                } else {
                    format!("缺少必要参数：{}", missing_flags.join(", "))
                },
            }
        }
        Err(err) => {
            tracing::warn!(
                provider = %id,
                path = %path.display(),
                "native CLI help probe failed: {err}"
            );
            CollabProviderStatus {
                id: id.into(),
                label: label.into(),
                protocol: protocol.into(),
                installed: true,
                ready: false,
                path: Some(path.display().to_string()),
                version,
                help_ok: false,
                is_custom: false,
                supports_session_persistence: true,
                supports_streaming: true,
                permission_caveat: None,
                auth_hint,
                detected_flags: vec![],
                missing_flags: required_flags.iter().map(|s| (*s).into()).collect(),
                docs_url: docs_url.into(),
                message: "已检测到可执行文件，暂无法校验参数支持，请检查 CLI 安装".into(),
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Cross-platform executable discovery helpers
// ---------------------------------------------------------------------------

fn override_map(overrides: Option<Vec<ProviderPathOverride>>) -> HashMap<String, PathBuf> {
    overrides
        .unwrap_or_default()
        .into_iter()
        .filter(|entry| !entry.provider.trim().is_empty() && !entry.path.trim().is_empty())
        .map(|entry| (entry.provider, PathBuf::from(entry.path.trim())))
        .collect()
}

fn antigravity_candidate_paths(env: &DiscoveryEnv) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    #[cfg(target_os = "windows")]
    {
        if let Some(local) = &env.local_app_data {
            paths.push(local.join("agy").join("bin").join("agy.exe"));
            paths.push(
                local
                    .join("Microsoft")
                    .join("WinGet")
                    .join("Links")
                    .join("agy.exe"),
            );
        }
        if let Some(home) = &env.home_dir {
            paths.push(home.join(".gemini").join("bin").join("agy.exe"));
            paths.push(home.join(".local").join("bin").join("agy.exe"));
            paths.push(home.join("scoop").join("shims").join("agy.exe"));
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        if let Some(home) = &env.home_dir {
            paths.push(home.join(".local").join("bin").join("agy"));
            paths.push(home.join(".gemini").join("bin").join("agy"));
        }
        paths.push(PathBuf::from("/opt/homebrew/bin/agy"));
        paths.push(PathBuf::from("/usr/local/bin/agy"));
    }
    paths
}

fn resolve_antigravity_executable(
    overrides: &HashMap<String, PathBuf>,
    env: &DiscoveryEnv,
) -> Option<PathBuf> {
    resolve_antigravity_with_path_lookup(overrides, env, || which::which("agy").ok())
}

fn resolve_antigravity_with_path_lookup<F>(
    overrides: &HashMap<String, PathBuf>,
    env: &DiscoveryEnv,
    which_lookup: F,
) -> Option<PathBuf>
where
    F: FnOnce() -> Option<PathBuf>,
{
    if let Some(path) = overrides
        .get("antigravity")
        .filter(|p| p.is_file() && !is_antigravity_decoy(p))
    {
        return Some(path.clone());
    }
    if let Some(path) = which_lookup().filter(|p| p.is_file() && !is_antigravity_decoy(p)) {
        return Some(path);
    }
    antigravity_candidate_paths(env)
        .into_iter()
        .find(|p| p.is_file() && !is_antigravity_decoy(p))
}

fn common_global_bin_dirs(env: &DiscoveryEnv) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    #[cfg(target_os = "windows")]
    {
        if let Some(app_data) = &env.app_data {
            dirs.push(app_data.join("npm"));
        }
        if let Some(local) = &env.local_app_data {
            dirs.push(local.join("pnpm"));
            dirs.push(local.join("Microsoft").join("WinGet").join("Links"));
        }
        if let Some(home) = &env.home_dir {
            dirs.push(home.join(".local").join("bin"));
            dirs.push(home.join(".version-fox").join("sdks").join("nodejs"));
            dirs.push(home.join(".bun").join("bin"));
            dirs.push(home.join(".cargo").join("bin"));
            dirs.push(home.join("scoop").join("shims"));
            dirs.push(home.join(".opencode").join("bin"));
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        if let Some(home) = &env.home_dir {
            dirs.push(home.join(".local").join("bin"));
            dirs.push(home.join(".bun").join("bin"));
            dirs.push(home.join(".cargo").join("bin"));
            dirs.push(home.join(".opencode").join("bin"));
            dirs.push(home.join(".nvm").join("current").join("bin"));
        }
        dirs.push(PathBuf::from("/opt/homebrew/bin"));
        dirs.push(PathBuf::from("/usr/local/bin"));
    }
    dirs
}

fn find_in_bin_dirs(name: &str, dirs: &[PathBuf]) -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    let candidates = [
        format!("{name}.exe"),
        format!("{name}.cmd"),
        format!("{name}.bat"),
        name.to_string(),
    ];
    #[cfg(not(target_os = "windows"))]
    let candidates = [name.to_string()];

    for dir in dirs {
        for candidate in &candidates {
            let full = dir.join(candidate);
            if full.is_file() {
                return Some(full);
            }
        }
    }
    None
}

fn resolve_codex_acp_executable(
    overrides: &HashMap<String, PathBuf>,
    env: &DiscoveryEnv,
) -> Option<PathBuf> {
    if let Some(path) = overrides.get("codex-acp").filter(|p| p.is_file()) {
        return Some(path.clone());
    }
    if let Some(codex_override) = overrides.get("codex").filter(|p| p.is_file()) {
        // Explicit `providerPaths.codex` pointing to native `codex` MUST NOT be hijacked
        // by a `codex-acp` binary found on PATH.
        let is_acp = codex_override
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.to_ascii_lowercase().contains("codex-acp"));
        return if is_acp {
            Some(codex_override.clone())
        } else {
            None
        };
    }
    if let Ok(path) = which::which("codex-acp") {
        if path.is_file() {
            return Some(path);
        }
    }
    find_in_bin_dirs("codex-acp", &common_global_bin_dirs(env))
}

fn resolve_codex_cli_executable(
    overrides: &HashMap<String, PathBuf>,
    env: &DiscoveryEnv,
) -> Option<PathBuf> {
    if let Some(path) = overrides.get("codex").filter(|p| p.is_file()) {
        return Some(path.clone());
    }
    if let Ok(path) = which::which("codex") {
        if path.is_file() {
            return Some(path);
        }
    }
    find_in_bin_dirs("codex", &common_global_bin_dirs(env))
}

fn resolve_claude_executable(
    overrides: &HashMap<String, PathBuf>,
    env: &DiscoveryEnv,
) -> Option<PathBuf> {
    if let Some(path) = overrides.get("claude").filter(|p| p.is_file()) {
        return Some(path.clone());
    }
    if let Ok(path) = which::which("claude") {
        if path.is_file() {
            return Some(path);
        }
    }
    find_in_bin_dirs("claude", &common_global_bin_dirs(env))
}

fn resolve_opencode_executable(
    overrides: &HashMap<String, PathBuf>,
    env: &DiscoveryEnv,
) -> Option<PathBuf> {
    if let Some(path) = overrides.get("opencode").filter(|p| p.is_file()) {
        return Some(path.clone());
    }
    if let Ok(path) = which::which("opencode") {
        if path.is_file() {
            return Some(path);
        }
    }
    find_in_bin_dirs("opencode", &common_global_bin_dirs(env))
}

fn resolve_custom_command(
    custom: &CustomAcpProviderConfig,
    overrides: &HashMap<String, PathBuf>,
    env: &DiscoveryEnv,
) -> Option<PathBuf> {
    if let Some(path) = overrides.get(&custom.id).filter(|p| p.is_file()) {
        return Some(path.clone());
    }
    let raw = custom.command.trim();
    if raw.is_empty() {
        return None;
    }
    let direct = PathBuf::from(raw);
    if direct.is_file() {
        return Some(direct);
    }
    if let Ok(found) = which::which(raw) {
        if found.is_file() {
            return Some(found);
        }
    }
    find_in_bin_dirs(raw, &common_global_bin_dirs(env))
}

fn extract_first_line(text: Option<String>) -> Option<String> {
    text.and_then(|raw| {
        raw.lines()
            .next()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_string)
    })
}

async fn run_capture(path: &Path, args: &[&str]) -> std::result::Result<String, String> {
    let owned_args: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
    let (program, resolved_args) = resolve_spawn_command(path, &owned_args);
    let mut cmd = Command::new(&program);
    cmd.args(&resolved_args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    hide_tokio_window(&mut cmd);

    let output = tokio::time::timeout(CLI_PROBE_TIMEOUT, cmd.output())
        .await
        .map_err(|_| "command timed out".to_string())?
        .map_err(|err| err.to_string())?;
    let mut text = String::from_utf8_lossy(&output.stdout).to_string();
    if !output.stderr.is_empty() {
        text.push('\n');
        text.push_str(&String::from_utf8_lossy(&output.stderr));
    }
    if output.status.success() {
        Ok(text)
    } else {
        Err(format!(
            "exit {}: {}",
            output
                .status
                .code()
                .map_or_else(|| "unknown".to_string(), |code| code.to_string()),
            text.trim()
        ))
    }
}

/// Cross-platform interactive terminal launcher mirroring `crate::auth::open_login_terminal`.
fn launch_interactive_terminal(exe_path: &Path, args: &[&str]) -> Result<()> {
    let exe = exe_path.display().to_string();
    let joined_args = args.join(" ");

    #[cfg(target_os = "windows")]
    {
        let inner = if joined_args.is_empty() {
            format!("\"{exe}\"")
        } else {
            format!("\"{exe}\" {joined_args}")
        };
        let wt_ok = std::process::Command::new("wt.exe")
            .arg("--")
            .arg("cmd")
            .arg("/c")
            .arg(&inner)
            .spawn()
            .is_ok();
        if !wt_ok {
            std::process::Command::new("cmd")
                .args(["/c", "start", "", "cmd", "/c", &inner])
                .spawn()
                .map_err(|e| Error::Other(format!("open terminal: {e}")))?;
        }
        return Ok(());
    }

    #[cfg(target_os = "macos")]
    {
        let escaped_exe = exe.replace('\\', "\\\\").replace('"', "\\\"");
        let cmd_line = if joined_args.is_empty() {
            format!("\\\"{escaped_exe}\\\"; exit")
        } else {
            format!("\\\"{escaped_exe}\\\" {joined_args}; exit")
        };
        let script = format!("tell application \"Terminal\" to do script \"{cmd_line}\"");
        std::process::Command::new("osascript")
            .arg("-e")
            .arg(&script)
            .spawn()
            .map_err(|e| Error::Other(format!("open terminal: {e}")))?;
        return Ok(());
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let cmd_str = if joined_args.is_empty() {
            format!("'{exe}'")
        } else {
            format!("'{exe}' {joined_args}")
        };
        let candidates: [&[&str]; 4] = [
            &["x-terminal-emulator", "-e", "sh", "-c", &cmd_str],
            &["gnome-terminal", "--", "sh", "-c", &cmd_str],
            &["konsole", "-e", "sh", "-c", &cmd_str],
            &["xterm", "-e", "sh", "-c", &cmd_str],
        ];
        for argv in candidates.iter() {
            if std::process::Command::new(argv[0])
                .args(&argv[1..])
                .spawn()
                .is_ok()
            {
                return Ok(());
            }
        }
        return Err(Error::Other(
            "no terminal emulator found (tried x-terminal-emulator/gnome-terminal/konsole/xterm)"
                .into(),
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(prefix: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("{prefix}-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn antigravity_decoy_exclusion_rejects_desktop_and_internal_shims() {
        assert!(is_antigravity_decoy(Path::new(
            r"C:\Users\dev\AppData\Local\Programs\Antigravity\Antigravity.exe"
        )));
        assert!(is_antigravity_decoy(Path::new(
            r"C:\Program Files\Antigravity IDE\bin\antigravity-ide.cmd"
        )));
        assert!(is_antigravity_decoy(Path::new(
            r"C:\Users\dev\AppData\Roaming\Antigravity\bin\agy-node.cmd"
        )));
        assert!(is_antigravity_decoy(Path::new(
            r"C:\Users\dev\.gemini\antigravity\bin\agentapi.bat"
        )));
        assert!(!is_antigravity_decoy(Path::new(
            r"C:\Users\dev\.gemini\bin\agy.exe"
        )));
        assert!(!is_antigravity_decoy(Path::new("/usr/local/bin/agy")));
    }

    #[test]
    fn antigravity_discovery_order_prefers_override_then_path_then_known_dirs() {
        let tmp = TempDir::new("claudinal-agy-discover");
        let local = tmp.0.join("local");
        let home = tmp.0.join("home");

        #[cfg(target_os = "windows")]
        let (local_agy, gemini_agy, custom_agy, decoy_agy) = (
            local.join("agy").join("bin").join("agy.exe"),
            home.join(".gemini").join("bin").join("agy.exe"),
            tmp.0.join("custom").join("agy.exe"),
            tmp.0.join("decoy").join("Antigravity.exe"),
        );
        #[cfg(not(target_os = "windows"))]
        let (local_agy, gemini_agy, custom_agy, decoy_agy) = (
            home.join(".local").join("bin").join("agy"),
            home.join(".gemini").join("bin").join("agy"),
            tmp.0.join("custom").join("agy"),
            tmp.0.join("decoy").join("Antigravity.exe"),
        );

        for p in [&local_agy, &gemini_agy, &custom_agy, &decoy_agy] {
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, b"stub").unwrap();
        }

        let env = DiscoveryEnv {
            home_dir: Some(home.clone()),
            local_app_data: Some(local.clone()),
            app_data: None,
        };

        // 1) Override wins over PATH and known dirs.
        let mut overrides = HashMap::new();
        overrides.insert("antigravity".into(), custom_agy.clone());
        let found =
            resolve_antigravity_with_path_lookup(&overrides, &env, || Some(gemini_agy.clone()));
        assert_eq!(found, Some(custom_agy));

        // 2) Decoy override is rejected; falls through to PATH/known dirs.
        overrides.insert("antigravity".into(), decoy_agy.clone());
        let found = resolve_antigravity_with_path_lookup(&overrides, &env, || None);
        assert_eq!(found, Some(local_agy.clone()));

        // 3) If first known dir missing, falls through to ~/.gemini/bin/agy.
        std::fs::remove_file(&local_agy).unwrap();
        let found = resolve_antigravity_with_path_lookup(&HashMap::new(), &env, || None);
        assert_eq!(found, Some(gemini_agy));
    }

    #[test]
    fn custom_acp_provider_detection_resolves_direct_and_missing_commands() {
        let tmp = TempDir::new("claudinal-custom-acp");
        let bin = tmp.0.join("my-acp-agent");
        std::fs::write(&bin, b"stub").unwrap();

        let existing = CustomAcpProviderConfig {
            id: "my-acp".into(),
            label: "My ACP".into(),
            command: bin.display().to_string(),
            args: vec!["acp".into()],
            env: HashMap::new(),
            responsibility_scope: "review".into(),
            enabled: true,
        };
        let status = detect_custom_acp(
            &existing,
            &HashMap::new(),
            &DiscoveryEnv {
                home_dir: None,
                local_app_data: None,
                app_data: None,
            },
        );
        assert!(status.installed);
        assert!(status.ready);
        assert!(status.is_custom);
        assert_eq!(status.protocol, "acp");

        let missing = CustomAcpProviderConfig {
            id: "missing-acp".into(),
            label: "Missing".into(),
            command: "definitely-not-installed-acp-xyz-999".into(),
            args: vec![],
            env: HashMap::new(),
            responsibility_scope: String::new(),
            enabled: true,
        };
        let missing_status = detect_custom_acp(
            &missing,
            &HashMap::new(),
            &DiscoveryEnv {
                home_dir: None,
                local_app_data: None,
                app_data: None,
            },
        );
        assert!(!missing_status.installed);
        assert!(!missing_status.ready);
        assert!(missing_status.is_custom);
    }

    #[test]
    fn provider_status_serializes_with_pinned_camel_case_fields() {
        let status = CollabProviderStatus {
            id: "antigravity".into(),
            label: "Antigravity (ACP)".into(),
            protocol: "acp".into(),
            installed: true,
            ready: true,
            path: Some("/bin/agy".into()),
            version: Some("1.5.25".into()),
            help_ok: true,
            is_custom: false,
            supports_session_persistence: true,
            supports_streaming: true,
            permission_caveat: Some(ANTIGRAVITY_PERMISSION_CAVEAT.into()),
            auth_hint: Some("agy acp --login".into()),
            detected_flags: vec!["acp".into()],
            missing_flags: vec![],
            docs_url: ANTIGRAVITY_DOCS_URL.into(),
            message: "ok".into(),
        };
        let val = serde_json::to_value(&status).unwrap();
        assert_eq!(val["protocol"], "acp");
        assert_eq!(val["ready"], true);
        assert_eq!(val["helpOk"], true);
        assert_eq!(val["isCustom"], false);
        assert_eq!(val["supportsSessionPersistence"], true);
        assert_eq!(val["supportsStreaming"], true);
        assert_eq!(val["permissionCaveat"], ANTIGRAVITY_PERMISSION_CAVEAT);
        assert_eq!(val["authHint"], "agy acp --login");
    }

    #[test]
    fn explicit_native_codex_override_suppresses_codex_acp_discovery() {
        let tmp = TempDir::new("claudinal-codex-override");
        let bin_dir = tmp.0.join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let native_codex = bin_dir.join("codex.exe");
        let acp_codex = bin_dir.join("codex-acp.exe");
        std::fs::write(&native_codex, b"stub").unwrap();
        std::fs::write(&acp_codex, b"stub").unwrap();

        let env = DiscoveryEnv {
            home_dir: None,
            local_app_data: None,
            app_data: None,
        };

        // Explicit native codex override must NOT resolve to codex-acp.
        let mut overrides = HashMap::new();
        overrides.insert("codex".into(), native_codex.clone());
        assert_eq!(resolve_codex_acp_executable(&overrides, &env), None);
        assert_eq!(
            resolve_codex_cli_executable(&overrides, &env),
            Some(native_codex)
        );

        // Explicit codex-acp override resolves as ACP.
        overrides.insert("codex".into(), acp_codex.clone());
        assert_eq!(
            resolve_codex_acp_executable(&overrides, &env),
            Some(acp_codex)
        );
    }

    #[tokio::test]
    async fn probe_acp_provider_forwards_custom_env_and_hides_raw_errors() {
        let mut env_ok = HashMap::new();
        env_ok.insert("CLAUDINAL_MOCK_ACP_MODE".into(), "normal".into());
        let custom_ok = CustomAcpProviderConfig {
            id: "mock-env-acp".into(),
            label: "Mock Env ACP".into(),
            command: std::env::current_exe().unwrap().display().to_string(),
            args: vec![
                "--exact".into(),
                "collab::acp::tests::mock_acp_child_process".into(),
                "--nocapture".into(),
            ],
            env: env_ok,
            responsibility_scope: "test".into(),
            enabled: true,
        };
        let ok_status =
            probe_acp_provider_status("mock-env-acp".into(), None, Some(vec![custom_ok]))
                .await
                .unwrap();
        assert!(ok_status.ready, "expected ready status: {:?}", ok_status);
        assert!(ok_status.message.contains("ACP v1 握手成功"));

        // Without CLAUDINAL_MOCK_ACP_MODE, mock child exits immediately; message must stay non-technical!
        let custom_fail = CustomAcpProviderConfig {
            id: "mock-fail-acp".into(),
            label: "Mock Fail ACP".into(),
            command: std::env::current_exe().unwrap().display().to_string(),
            args: vec![
                "--exact".into(),
                "collab::acp::tests::mock_acp_child_process".into(),
                "--nocapture".into(),
            ],
            env: HashMap::new(),
            responsibility_scope: "test".into(),
            enabled: true,
        };
        let fail_status =
            probe_acp_provider_status("mock-fail-acp".into(), None, Some(vec![custom_fail]))
                .await
                .unwrap();
        assert!(!fail_status.ready);
        assert!(!fail_status.message.contains("EOF"));
        assert!(!fail_status.message.contains("ACP process closed"));
        assert!(!fail_status.message.contains("stderr"));
    }
}
