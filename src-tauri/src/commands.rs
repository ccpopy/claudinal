use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tauri::{AppHandle, Emitter, State};

use crate::api_proxy::{start as start_api_proxy, ProxyConfig, ProxyStatusReporter};
use crate::child_process::{hide_std_window, hide_tokio_window};
use crate::error::{Error, Result};
use crate::fs_atomic::atomic_write_str;
use crate::permission_mcp::{
    render_default_mcp_config, PermissionMcpBridge, DEFAULT_PERMISSION_MCP_TOOL,
};
use crate::proc::{Manager, SpawnOptions};
use crate::review_snapshot::{
    Control as ReviewControl, ReviewCurrentFile, ReviewSnapshotChange, ReviewSnapshotFile,
};
pub use crate::review_snapshot::{ReviewSnapshotFinish, ReviewSnapshotStart};
use crate::session::{
    delete_session_jsonl as delete_jsonl_inner, list_project_sessions as list_sessions_inner,
    list_recent_sessions_all as list_all_inner, patch_session_sidecar as patch_sidecar_inner,
    read_session_sidecar as read_sidecar_inner, read_session_transcript as read_transcript_inner,
    read_subagent_transcript_chunk as read_subagent_transcript_chunk_inner,
    rebuild_session_index as rebuild_index_inner, scan_activity_heatmap as scan_heatmap_inner,
    scan_all_usage_sidecars as scan_usage_inner, search_sessions as search_sessions_inner,
    session_index_diagnostics as index_diagnostics_inner,
    truncate_session_transcript as truncate_transcript_inner,
    write_session_sidecar as write_sidecar_inner, ActivityCell, GlobalSessionMeta, GlobalUsage,
    SessionIndexDiagnostics, SessionMeta, SessionSearchHit, SubagentTranscriptChunk, WatcherState,
};

const MIN_SUPPORTED_CLAUDE_CLI_VERSION: &str = "2.1.123";
const CLAUDE_UPDATE_COMMAND: &str = "claude update";
const CLAUDE_NPM_INSTALL_COMMAND: &str =
    "npm install -g @anthropic-ai/claude-code --include=optional";
const CLAUDE_CLI_VERSION_TIMEOUT_SECS: u64 = 30;
#[cfg(target_os = "windows")]
const CLAUDE_WINDOWS_NPM_INSTALL_SHELL_COMMAND: &str =
    "chcp 65001 >nul && npm install -g @anthropic-ai/claude-code --include=optional";
const CLAUDE_RUNTIME_SETTINGS_ENV_KEY: &str = "CLAUDINAL_RUNTIME_SETTINGS_JSON";
const CLAUDE_CLI_PROXY_ENV_KEYS: &[&str] = &[
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "http_proxy",
    "https_proxy",
    "all_proxy",
    "no_proxy",
];
const CLAUDE_CLI_REFERENCE_URL: &str =
    "https://docs.anthropic.com/en/docs/claude-code/cli-reference";
const CLAUDE_CLI_SETUP_URL: &str = "https://code.claude.com/docs/en/setup";
const MAX_TEXT_FILE_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Serialize)]
pub struct ClaudeCliVersionInfo {
    pub installed: bool,
    pub path: Option<String>,
    pub version: Option<String>,
    pub version_error: Option<String>,
    pub min_supported_version: String,
    pub supported: bool,
    pub update_command: String,
    pub install_command: String,
    pub docs_url: String,
    pub setup_url: String,
}

#[derive(Serialize)]
pub struct ClaudeCliCommandResult {
    pub command: String,
    pub stdout: String,
    pub stderr: String,
    pub exit_code: i32,
}

#[derive(Clone, Serialize)]
pub struct ClaudeCliCommandProgressEvent {
    pub stream: String,
    pub chunk: String,
}

#[derive(serde::Serialize)]
pub struct AppRuntimeInfo {
    pub executable_path: String,
    pub executable_dir: String,
}

#[tauri::command]
pub fn app_runtime_info() -> Result<AppRuntimeInfo> {
    let exe = std::env::current_exe()
        .map_err(|e| Error::Other(format!("无法定位 Claudinal 可执行文件: {e}")))?;
    let dir = exe
        .parent()
        .ok_or_else(|| Error::Other("无法定位 Claudinal 可执行文件目录".into()))?;
    Ok(AppRuntimeInfo {
        executable_path: exe.display().to_string(),
        executable_dir: dir.display().to_string(),
    })
}

#[tauri::command]
pub async fn detect_claude_cli() -> Result<String> {
    let path = crate::proc::spawn::find_claude()?;
    Ok(path.display().to_string())
}

#[tauri::command]
pub async fn claude_cli_version_info(
    env: Option<std::collections::HashMap<String, String>>,
) -> Result<ClaudeCliVersionInfo> {
    let env = claude_cli_command_env(env).await?;
    let mut first_existing_path = None;
    let mut first_valid_probe = None;
    let mut probe_errors = Vec::new();

    for path in crate::proc::spawn::claude_lookup_candidates() {
        if !path.is_file() {
            continue;
        }
        if first_existing_path.is_none() {
            first_existing_path = Some(path.clone());
        }
        match probe_claude_cli_version(&path, &env).await {
            Ok(version) => {
                let Some(supported) = version_at_least(&version, MIN_SUPPORTED_CLAUDE_CLI_VERSION)
                else {
                    probe_errors.push(format!(
                        "{}: 无法解析 Claude CLI 版本号：{version}",
                        path.display()
                    ));
                    continue;
                };
                let probe = ClaudeCliVersionProbe {
                    path,
                    version,
                    supported,
                };
                if probe.supported {
                    return Ok(claude_cli_available_info(probe));
                }
                if first_valid_probe.is_none() {
                    first_valid_probe = Some(probe);
                }
            }
            Err(error) => {
                probe_errors.push(format!("{}: {error}", path.display()));
            }
        }
    }

    if let Some(probe) = first_valid_probe {
        return Ok(claude_cli_available_info(probe));
    }

    if first_existing_path.is_none() {
        return Ok(claude_cli_unavailable_info(None, None));
    }

    let version_error = if probe_errors.is_empty() {
        None
    } else {
        Some(format!(
            "读取 Claude CLI 版本失败，已尝试 {} 个候选入口：{}",
            probe_errors.len(),
            probe_errors.join(" | ")
        ))
    };
    Ok(claude_cli_unavailable_info(
        first_existing_path.as_deref(),
        version_error,
    ))
}

struct ClaudeCliVersionProbe {
    path: std::path::PathBuf,
    version: String,
    supported: bool,
}

fn claude_cli_available_info(probe: ClaudeCliVersionProbe) -> ClaudeCliVersionInfo {
    ClaudeCliVersionInfo {
        installed: true,
        path: Some(probe.path.display().to_string()),
        version: Some(probe.version),
        version_error: None,
        min_supported_version: MIN_SUPPORTED_CLAUDE_CLI_VERSION.into(),
        supported: probe.supported,
        update_command: CLAUDE_UPDATE_COMMAND.into(),
        install_command: claude_install_command_display(),
        docs_url: CLAUDE_CLI_REFERENCE_URL.into(),
        setup_url: CLAUDE_CLI_SETUP_URL.into(),
    }
}

pub(crate) async fn probe_claude_cli_version(
    path: &std::path::Path,
    env: &std::collections::HashMap<String, String>,
) -> std::result::Result<String, String> {
    use tokio::process::Command as AsyncCommand;
    use tokio::time::{timeout, Duration};

    let invocation = claude_command_invocation(path, &["--version"]);
    let mut cmd = AsyncCommand::new(&invocation.program);
    apply_command_invocation(&mut cmd, &invocation);
    cmd.kill_on_drop(true);
    for (key, value) in env {
        cmd.env(key, value);
    }
    hide_tokio_window(&mut cmd);

    let output = match timeout(
        Duration::from_secs(CLAUDE_CLI_VERSION_TIMEOUT_SECS),
        cmd.output(),
    )
    .await
    {
        Ok(Ok(output)) => output,
        Ok(Err(err)) => {
            return Err(format!("运行 Claude CLI 版本命令失败：{err}"));
        }
        Err(_) => {
            return Err("读取 Claude CLI 版本超时".into());
        }
    };
    if !output.status.success() {
        return Err(format!(
            "读取 Claude CLI 版本失败：exit {}，stderr: {}，stdout: {}",
            output
                .status
                .code()
                .map_or_else(|| "unknown".to_string(), |code| code.to_string()),
            String::from_utf8_lossy(&output.stderr).trim(),
            String::from_utf8_lossy(&output.stdout).trim()
        ));
    }

    String::from_utf8_lossy(&output.stdout)
        .lines()
        .next()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .ok_or_else(|| "Claude CLI 没有输出版本号".to_string())
}

fn claude_cli_unavailable_info(
    path: Option<&std::path::Path>,
    version_error: Option<String>,
) -> ClaudeCliVersionInfo {
    ClaudeCliVersionInfo {
        installed: false,
        path: path.map(|path| path.display().to_string()),
        version: None,
        version_error,
        min_supported_version: MIN_SUPPORTED_CLAUDE_CLI_VERSION.into(),
        supported: false,
        update_command: CLAUDE_UPDATE_COMMAND.into(),
        install_command: claude_install_command_display(),
        docs_url: CLAUDE_CLI_REFERENCE_URL.into(),
        setup_url: CLAUDE_CLI_SETUP_URL.into(),
    }
}

#[tauri::command]
pub async fn install_claude_cli(
    app: AppHandle,
    env: Option<std::collections::HashMap<String, String>>,
    progress_event: Option<String>,
) -> Result<ClaudeCliCommandResult> {
    let mut env = claude_cli_command_env(env).await?;
    add_npm_proxy_env(&mut env);
    run_claude_npm_install_command(app, progress_event, env).await
}

async fn run_claude_npm_install_command(
    app: AppHandle,
    progress_event: Option<String>,
    env: std::collections::HashMap<String, String>,
) -> Result<ClaudeCliCommandResult> {
    let mut setup_stdout = String::new();
    setup_stdout.push_str(&format!(
        "Using npm standard installer: {CLAUDE_NPM_INSTALL_COMMAND}\n"
    ));
    #[cfg(target_os = "windows")]
    setup_stdout.push_str("Forcing Windows command output to UTF-8 before npm runs.\n");
    if let Some(proxy_url) = session_network_proxy_url(&env) {
        setup_stdout.push_str(&format!(
            "Using configured proxy for npm downloads: {}\n",
            masked_proxy_url(&proxy_url)
        ));
        setup_stdout.push_str("Forwarded proxy to npm_config_proxy and npm_config_https_proxy.\n");
    } else {
        setup_stdout.push_str("No proxy configured for npm downloads.\n");
    }
    setup_stdout
        .push_str("Forcing npm optional dependencies so the native Claude binary is installed.\n");
    emit_command_progress(&app, progress_event.as_deref(), "stdout", &setup_stdout)?;

    let invocation = claude_npm_install_invocation();
    let result = run_command_spec(
        app,
        progress_event,
        CommandSpec {
            invocation,
            display: claude_install_command_display(),
            env,
        },
    )
    .await;

    result.map(|mut result| {
        result.stdout = format!("{}{}", setup_stdout, result.stdout);
        result
    })
}

#[cfg(target_os = "windows")]
fn claude_npm_install_invocation() -> CommandInvocation {
    windows_cmd_invocation(CLAUDE_WINDOWS_NPM_INSTALL_SHELL_COMMAND.into())
}

#[cfg(not(target_os = "windows"))]
fn claude_npm_install_invocation() -> CommandInvocation {
    // macOS/Linux：用 login shell 跑，确保 nvm/asdf 注入的 PATH 能找到 npm；
    // 用户若自定义了 npm prefix（如 ~/.npm-global），这里也能尊重其 shell rc。
    CommandInvocation {
        program: "sh".into(),
        args: vec!["-lc".into(), CLAUDE_NPM_INSTALL_COMMAND.into()],
        raw_arg: None,
    }
}

fn masked_proxy_url(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_string();
    };
    let Some((auth, host)) = rest.split_once('@') else {
        return url.to_string();
    };
    if auth.is_empty() {
        return url.to_string();
    }
    format!("{scheme}://***@{host}")
}

fn add_npm_proxy_env(env: &mut std::collections::HashMap<String, String>) {
    if let Some(proxy_url) = session_network_proxy_url(env) {
        env.insert("npm_config_proxy".into(), proxy_url.clone());
        env.insert("npm_config_https_proxy".into(), proxy_url);
    }
    if let Some(no_proxy) = session_network_no_proxy(env) {
        env.insert("npm_config_noproxy".into(), no_proxy);
    }
    env.insert("npm_config_optional".into(), "true".into());
    env.insert("npm_config_include".into(), "optional".into());
}

#[tauri::command]
pub async fn update_claude_cli(
    app: AppHandle,
    env: Option<std::collections::HashMap<String, String>>,
    progress_event: Option<String>,
) -> Result<ClaudeCliCommandResult> {
    let path = crate::proc::spawn::find_claude()?;
    let invocation = claude_command_invocation(&path, &["update"]);
    run_command_spec(
        app,
        progress_event,
        CommandSpec {
            invocation,
            display: CLAUDE_UPDATE_COMMAND.into(),
            env: claude_cli_command_env(env).await?,
        },
    )
    .await
}

/// 当 `claude update` 解析出当前 CLI 由 winget/scoop/brew/npm 等包管理器接管时，
/// 前端拿着这里的白名单调用真正的升级命令。manager 必须在 ALLOWED 集合里，
/// 每个 arg 都不能含 shell 元字符，避免把 `claude update` 输出里任意字符串当 shell
/// 命令执行（前端的解析结果不可信）。
#[tauri::command]
pub async fn run_claude_cli_package_manager_upgrade(
    app: AppHandle,
    manager: String,
    args: Vec<String>,
    env: Option<std::collections::HashMap<String, String>>,
    progress_event: Option<String>,
) -> Result<ClaudeCliCommandResult> {
    let manager = validate_package_manager(&manager)?;
    if args.is_empty() {
        return Err(Error::Other(format!("{manager} 升级命令缺少参数")));
    }
    for arg in &args {
        validate_package_manager_arg(arg)?;
    }

    let mut env = claude_cli_command_env(env).await?;
    if matches!(manager, "npm" | "pnpm" | "yarn") {
        add_npm_proxy_env(&mut env);
    }

    let display = format!("{manager} {}", args.join(" "));
    let invocation = package_manager_invocation(manager, &args);
    run_command_spec(
        app,
        progress_event,
        CommandSpec {
            invocation,
            display,
            env,
        },
    )
    .await
}

const ALLOWED_PACKAGE_MANAGERS: &[&str] = &["winget", "scoop", "brew", "npm", "pnpm", "yarn"];

fn validate_package_manager(manager: &str) -> Result<&'static str> {
    let lowered = manager.trim().to_lowercase();
    ALLOWED_PACKAGE_MANAGERS
        .iter()
        .copied()
        .find(|allowed| *allowed == lowered)
        .ok_or_else(|| Error::Other(format!("不支持的包管理器：{manager}")))
}

fn validate_package_manager_arg(arg: &str) -> Result<()> {
    if arg.is_empty() {
        return Err(Error::Other("包管理器升级参数不能为空".into()));
    }
    // 显式禁止 shell 元字符、空白、路径前导（避免 `; rm -rf` 之类）
    let ok = arg.chars().all(|ch| {
        ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-' | '/' | '@' | ':' | '+' | '=')
    });
    if !ok {
        return Err(Error::Other(format!("包管理器升级参数含非法字符：{arg}")));
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn package_manager_invocation(manager: &'static str, args: &[String]) -> CommandInvocation {
    // Windows 上 npm/pnpm/yarn 是 .cmd 脚本，winget/scoop 是 .exe，统一走 cmd 调度更稳。
    windows_cmd_invocation(format!("chcp 65001 >nul && {manager} {}", args.join(" ")))
}

#[cfg(not(target_os = "windows"))]
fn package_manager_invocation(manager: &'static str, args: &[String]) -> CommandInvocation {
    // macOS/Linux 用 login shell：尊重用户在 shell rc 里配置的 PATH / nvm / brew。
    let cmd_line = format!("{manager} {}", args.join(" "));
    CommandInvocation {
        program: "sh".into(),
        args: vec!["-lc".into(), cmd_line],
        raw_arg: None,
    }
}

struct CommandInvocation {
    program: String,
    args: Vec<String>,
    raw_arg: Option<String>,
}

struct CommandSpec {
    invocation: CommandInvocation,
    display: String,
    env: std::collections::HashMap<String, String>,
}

pub(crate) fn claude_runtime_command(
    path: &std::path::Path,
    args: &[String],
) -> Result<tokio::process::Command> {
    #[cfg(windows)]
    let owned = if is_windows_command_script(path) {
        // cmd CALL reparses arguments. Reject expansion/quote syntax instead of altering input.
        if path
            .to_string_lossy()
            .contains(['%', '!', '\"', '\r', '\n'])
            || args
                .iter()
                .any(|arg| arg.contains(['%', '!', '\"', '\r', '\n']))
        {
            return Err(Error::Other(
                "该参数无法安全传入 Windows npm shim，请使用 Claude 原生可执行文件".into(),
            ));
        }
        args.iter()
            .map(|arg| format!("\"{}\"", arg))
            .collect::<Vec<_>>()
    } else {
        args.to_vec()
    };
    #[cfg(not(windows))]
    let owned = args.to_vec();
    let borrowed: Vec<_> = owned.iter().map(String::as_str).collect();
    let invocation = claude_command_invocation(path, &borrowed);
    let mut command = tokio::process::Command::new(&invocation.program);
    apply_command_invocation(&mut command, &invocation);
    Ok(command)
}

fn claude_command_invocation(path: &std::path::Path, args: &[&str]) -> CommandInvocation {
    #[cfg(target_os = "windows")]
    {
        if is_windows_command_script(path) {
            return windows_cmd_invocation(windows_shell_command_invocation(path, args));
        }
    }

    CommandInvocation {
        program: path.display().to_string(),
        args: args.iter().map(|arg| (*arg).to_string()).collect(),
        raw_arg: None,
    }
}

#[cfg(target_os = "windows")]
fn windows_cmd_invocation(command_line: String) -> CommandInvocation {
    CommandInvocation {
        program: "cmd.exe".into(),
        args: vec!["/D".into(), "/C".into()],
        raw_arg: Some(command_line),
    }
}

fn apply_command_invocation(cmd: &mut tokio::process::Command, invocation: &CommandInvocation) {
    cmd.args(&invocation.args);
    #[cfg(target_os = "windows")]
    {
        if let Some(raw_arg) = &invocation.raw_arg {
            cmd.raw_arg(raw_arg);
        }
    }
}

#[cfg(target_os = "windows")]
fn is_windows_command_script(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            extension.eq_ignore_ascii_case("cmd") || extension.eq_ignore_ascii_case("bat")
        })
}

#[cfg(target_os = "windows")]
fn windows_shell_command_invocation(path: &std::path::Path, args: &[&str]) -> String {
    let quoted_path = path.display().to_string().replace('"', "\"\"");
    let joined_args = args.join(" ");
    if joined_args.is_empty() {
        format!("chcp 65001 >nul && call \"{quoted_path}\"")
    } else {
        format!("chcp 65001 >nul && call \"{quoted_path}\" {joined_args}")
    }
}

fn claude_install_command_display() -> String {
    CLAUDE_NPM_INSTALL_COMMAND.into()
}

async fn claude_cli_command_env(
    env: Option<std::collections::HashMap<String, String>>,
) -> Result<std::collections::HashMap<String, String>> {
    let mut env = validate_claude_cli_proxy_env(env)?;
    bridge_socks_proxy_env(&mut env).await?;
    Ok(env)
}

fn validate_claude_cli_proxy_env(
    env: Option<std::collections::HashMap<String, String>>,
) -> Result<std::collections::HashMap<String, String>> {
    let mut validated = std::collections::HashMap::new();
    for (key, value) in env.unwrap_or_default() {
        if !CLAUDE_CLI_PROXY_ENV_KEYS.contains(&key.as_str()) {
            return Err(Error::Other(format!(
                "不支持的 Claude CLI 代理环境变量：{key}"
            )));
        }
        if value.trim().is_empty() {
            return Err(Error::Other(format!(
                "Claude CLI 代理环境变量 {key} 不能为空"
            )));
        }
        validated.insert(key, value);
    }
    Ok(validated)
}

fn emit_command_progress(
    app: &AppHandle,
    progress_event: Option<&str>,
    stream: &str,
    chunk: &str,
) -> Result<()> {
    if let Some(event) = progress_event {
        app.emit(
            event,
            ClaudeCliCommandProgressEvent {
                stream: stream.into(),
                chunk: chunk.into(),
            },
        )
        .map_err(|e| Error::Other(format!("发送 Claude CLI 命令进度失败：{e}")))?;
    }
    Ok(())
}

async fn read_command_stream<R>(
    app: AppHandle,
    progress_event: Option<String>,
    stream: &'static str,
    mut reader: R,
) -> Result<Vec<u8>>
where
    R: tokio::io::AsyncRead + Unpin,
{
    use tokio::io::AsyncReadExt;

    let mut output = Vec::new();
    let mut buffer = [0_u8; 1024];
    loop {
        let read = reader.read(&mut buffer).await.map_err(Error::from)?;
        if read == 0 {
            break;
        }
        output.extend_from_slice(&buffer[..read]);
        let chunk = String::from_utf8_lossy(&buffer[..read]);
        emit_command_progress(&app, progress_event.as_deref(), stream, chunk.as_ref())?;
    }
    Ok(output)
}

async fn run_command_spec(
    app: AppHandle,
    progress_event: Option<String>,
    spec: CommandSpec,
) -> Result<ClaudeCliCommandResult> {
    use tokio::process::Command as AsyncCommand;

    let mut cmd = AsyncCommand::new(&spec.invocation.program);
    apply_command_invocation(&mut cmd, &spec.invocation);
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    for (key, value) in &spec.env {
        cmd.env(key, value);
    }
    hide_tokio_window(&mut cmd);

    let mut child = cmd
        .spawn()
        .map_err(|e| Error::Other(format!("运行 `{}` 失败：{e}", spec.display)))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| Error::Other(format!("运行 `{}` 失败：无法读取 stdout", spec.display)))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| Error::Other(format!("运行 `{}` 失败：无法读取 stderr", spec.display)))?;
    let stdout_task = read_command_stream(app.clone(), progress_event.clone(), "stdout", stdout);
    let stderr_task = read_command_stream(app, progress_event, "stderr", stderr);
    let status_task = async { child.wait().await.map_err(Error::from) };
    let (stdout, stderr, status) = tokio::try_join!(stdout_task, stderr_task, status_task)?;
    let result = ClaudeCliCommandResult {
        command: spec.display,
        stdout: String::from_utf8_lossy(&stdout).to_string(),
        stderr: String::from_utf8_lossy(&stderr).to_string(),
        exit_code: status.code().unwrap_or(-1),
    };
    if !status.success() {
        return Err(Error::Other(format!(
            "`{}` 失败，exit {}，stderr: {}，stdout: {}",
            result.command,
            result.exit_code,
            result.stderr.trim(),
            result.stdout.trim()
        )));
    }
    Ok(result)
}

#[tauri::command]
pub async fn spawn_session(
    runtime_id: String,
    fork_session: Option<bool>,
    resume_session_at: Option<String>,
    app: AppHandle,
    manager: State<'_, Manager>,
    permission_bridge: State<'_, PermissionMcpBridge>,
    collab_broker: State<'_, crate::collab::CollabBroker>,
    cwd: String,
    model: Option<String>,
    effort: Option<String>,
    permission_mode: Option<String>,
    resume_session_id: Option<String>,
    env: Option<std::collections::HashMap<String, String>>,
    permission_mcp_enabled: Option<bool>,
    permission_prompt_tool: Option<String>,
    mcp_config: Option<String>,
    computer_use_enabled: Option<bool>,
    collab_mcp_enabled: Option<bool>,
    collab_provider_paths: Option<std::collections::HashMap<String, String>>,
    collab_enabled_providers: Option<Vec<String>>,
    collab_settings: Option<crate::collab::types::CollabRuntimeSettings>,
    prompt_suggestions: Option<bool>,
    ultracode: Option<bool>,
    fast_mode: Option<bool>,
    enable_workflows: Option<bool>,
    model_settings: Option<Value>,
) -> Result<crate::proc::capabilities::CliCapabilities> {
    if !std::path::Path::new(&cwd).is_dir() {
        return Err(Error::Other(format!("cwd not a directory: {cwd}")));
    }
    let mut env = env.unwrap_or_default();
    let env_remove = Vec::new();
    // Native effort is validated by the versioned CLI capability adapter.
    let runtime_settings = take_runtime_settings_json(&mut env)?;
    let mut use_runtime_claude_settings = runtime_settings.is_some();
    let mut proxy_status_rx = None;
    if let Some(proxy_config) = take_proxy_config(&mut env, effort.as_deref())? {
        let (status_tx, status_rx) = tokio::sync::mpsc::unbounded_channel();
        let local_base_url =
            start_api_proxy(proxy_config, Some(ProxyStatusReporter::new(status_tx))).await?;
        env.insert("ANTHROPIC_BASE_URL".into(), local_base_url);
        env.insert("ANTHROPIC_AUTH_TOKEN".into(), "claudinal-proxy".into());
        env.remove("ANTHROPIC_API_KEY");
        use_runtime_claude_settings = true;
        proxy_status_rx = Some(status_rx);
    }
    bridge_socks_proxy_env(&mut env).await?;
    if let Some(model) = model.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let is_claude_builtin = model == "default"
            || model == "best"
            || model == "sonnet"
            || model == "opus"
            || model == "haiku"
            || model == "fable"
            || model == "opusplan"
            || model == "sonnet[1m]"
            || model == "opus[1m]"
            || model.starts_with("claude-")
            || model.starts_with("anthropic.");
        if !is_claude_builtin {
            env.entry("ANTHROPIC_CUSTOM_MODEL_OPTION".into())
                .or_insert_with(|| model.to_string());
            env.entry("ANTHROPIC_CUSTOM_MODEL_OPTION_NAME".into())
                .or_insert_with(|| model.to_string());
            env.entry("ANTHROPIC_CUSTOM_MODEL_OPTION_DESCRIPTION".into())
                .or_insert_with(|| "Third-party API primary model".to_string());
            env.entry("ANTHROPIC_CUSTOM_MODEL_OPTION_SUPPORTED_CAPABILITIES".into())
                .or_insert_with(String::new);
        }
    }
    let settings_json = if use_runtime_claude_settings {
        runtime_claude_settings_json(&env, runtime_settings)?
    } else {
        None
    };
    let (permission_prompt_tool, permission_mcp_config) = if permission_mcp_enabled.unwrap_or(false)
    {
        env.extend(permission_bridge.env(app.clone()).await?);
        let tool = permission_prompt_tool
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_PERMISSION_MCP_TOOL)
            .to_string();
        let config = render_default_mcp_config(mcp_config.as_deref())?;
        (Some(tool), Some(serde_json::from_str::<Value>(&config)?))
    } else {
        (None, None)
    };
    let mut merged_mcp_config = load_native_mcp_config(&cwd)?;
    if let Some(config) = permission_mcp_config {
        merge_mcp_config(&mut merged_mcp_config, config);
    }
    if collab_mcp_enabled.unwrap_or(false) {
        let mut settings = collab_settings.unwrap_or_default();
        settings.enabled = true;
        settings.session_permission_mode = permission_mode.clone();
        if let Some(paths) = collab_provider_paths {
            for (k, v) in paths {
                if !v.trim().is_empty() {
                    settings.provider_paths.entry(k).or_insert(v);
                }
            }
        }
        if let Some(providers) = collab_enabled_providers {
            if !providers.is_empty() && settings.enabled_providers.is_empty() {
                settings.enabled_providers = providers;
            }
        }
        let session_hint = if fork_session.unwrap_or(false) {
            &runtime_id
        } else {
            resume_session_id.as_ref().unwrap_or(&runtime_id)
        };
        let broker_env = collab_broker
            .coordinator_env(&cwd, Some(session_hint.clone()), Some(settings))
            .await?;
        env.extend(broker_env);
        merge_mcp_config(
            &mut merged_mcp_config,
            crate::collab::render_default_mcp_config()?,
        );
    }
    let mcp_config = serialize_runtime_mcp_config(merged_mcp_config)?;
    let opts = SpawnOptions {
        runtime_id: runtime_id.clone(),
        fork_session: fork_session.unwrap_or(false),
        resume_session_at,
        cwd: cwd.into(),
        model,
        effort,
        permission_mode,
        resume_session_id,
        env: if env.is_empty() { None } else { Some(env) },
        env_remove,
        permission_prompt_tool,
        mcp_config,
        computer_use_enabled: computer_use_enabled.unwrap_or(false),
        settings_json,
        prompt_suggestions,
        ultracode,
        fast_mode,
        enable_workflows,
        model_settings,
    };
    let capabilities = manager.spawn(app.clone(), opts).await?;
    // CLI 在 stream-json 模式下对 429/5xx 静默退避重试，本地代理的状态事件是 GUI
    // 唯一的可见性来源；unbounded channel 缓冲 spawn 完成前已发生的事件，不丢。
    if let Some(mut status_rx) = proxy_status_rx {
        let topic = format!("claude://session/{runtime_id}/proxy-status");
        tokio::spawn(async move {
            while let Some(event) = status_rx.recv().await {
                let _ = app.emit(&topic, event);
            }
        });
    }
    Ok(capabilities)
}

fn version_at_least(version: &str, min_version: &str) -> Option<bool> {
    let current = crate::proc::capabilities::parse_version(version)?;
    let minimum = crate::proc::capabilities::parse_version(min_version)?;
    Some(current >= minimum)
}

fn read_json_file_if_exists(path: &std::path::Path) -> Result<Option<Value>> {
    if !path.is_file() {
        return Ok(None);
    }
    let raw = std::fs::read_to_string(path)?;
    let value: Value = serde_json::from_str(&raw)?;
    Ok(Some(value))
}

fn load_native_mcp_config(cwd: &str) -> Result<Option<Value>> {
    let mut merged = None;
    let global_path = claude_mcp_path("global", None)?;
    if let Some(config) = read_json_file_if_exists(&global_path)? {
        merge_mcp_config(&mut merged, config);
    }
    let project_path = claude_mcp_path("project", Some(cwd))?;
    if let Some(config) = read_json_file_if_exists(&project_path)? {
        merge_mcp_config(&mut merged, config);
    }
    Ok(merged)
}

fn merge_mcp_config(target: &mut Option<Value>, source: Value) {
    if target.is_none() {
        *target = Some(Value::Object(Map::new()));
    }
    let Some(target_value) = target.as_mut() else {
        return;
    };
    if !target_value.is_object() {
        *target_value = Value::Object(Map::new());
    }
    let Some(target_obj) = target_value.as_object_mut() else {
        return;
    };
    let Value::Object(source_obj) = source else {
        return;
    };

    for (key, value) in source_obj {
        if key != "mcpServers" {
            target_obj.insert(key, value);
            continue;
        }
        let Value::Object(source_servers) = value else {
            continue;
        };
        let target_servers = target_obj
            .entry("mcpServers")
            .or_insert_with(|| Value::Object(Map::new()));
        if !target_servers.is_object() {
            *target_servers = Value::Object(Map::new());
        }
        if let Some(target_servers) = target_servers.as_object_mut() {
            for (name, config) in source_servers {
                target_servers.insert(name, config);
            }
        }
    }
}

fn runtime_mcp_config(mut config: Value) -> Option<Value> {
    let servers = config.get_mut("mcpServers")?.as_object_mut()?;
    servers.retain(|_, server| {
        server
            .get("disabled")
            .and_then(Value::as_bool)
            .is_some_and(|disabled| disabled)
            == false
    });
    if servers.is_empty() {
        return None;
    }
    Some(config)
}

/// Carry JSON to the process manager, which owns the only temporary config file.
pub(crate) fn serialize_runtime_mcp_config(config: Option<Value>) -> Result<Option<String>> {
    config
        .and_then(runtime_mcp_config)
        .map(|config| serde_json::to_string(&config).map_err(Error::from))
        .transpose()
}

const RUNTIME_CLAUDE_SETTINGS_ENV_KEYS: &[&str] = &[
    "ANTHROPIC_BASE_URL",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_MODEL",
    "ANTHROPIC_DEFAULT_HAIKU_MODEL",
    "ANTHROPIC_DEFAULT_SONNET_MODEL",
    "ANTHROPIC_DEFAULT_OPUS_MODEL",
    "CLAUDE_CODE_SUBAGENT_MODEL",
    "CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING",
    "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC",
    "CLAUDE_CODE_ATTRIBUTION_HEADER",
    "DISABLE_TELEMETRY",
    "ENABLE_PROMPT_CACHING_1H",
    "ENABLE_TOOL_SEARCH",
    "CLAUDE_CODE_EFFORT_LEVEL",
    "CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS",
    "ANTHROPIC_CUSTOM_MODEL_OPTION",
    "ANTHROPIC_CUSTOM_MODEL_OPTION_NAME",
    "ANTHROPIC_CUSTOM_MODEL_OPTION_DESCRIPTION",
    "ANTHROPIC_CUSTOM_MODEL_OPTION_SUPPORTED_CAPABILITIES",
];

fn take_runtime_settings_json(
    env: &mut std::collections::HashMap<String, String>,
) -> Result<Option<Value>> {
    let Some(raw) = env.remove(CLAUDE_RUNTIME_SETTINGS_ENV_KEY) else {
        return Ok(None);
    };
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(None);
    }
    let value: Value = serde_json::from_str(raw)
        .map_err(|e| Error::Other(format!("运行时 settings JSON 无效：{e}")))?;
    if !value.is_object() {
        return Err(Error::Other("运行时 settings 必须是 JSON 对象".into()));
    }
    Ok(Some(value))
}

fn runtime_claude_settings_json(
    env: &std::collections::HashMap<String, String>,
    runtime_settings: Option<Value>,
) -> Result<Option<String>> {
    let mut settings = match runtime_settings {
        Some(Value::Object(map)) => Value::Object(map),
        Some(_) => return Err(Error::Other("运行时 settings 必须是 JSON 对象".into())),
        None => Value::Object(Map::new()),
    };
    let mut runtime_env = std::collections::BTreeMap::new();
    for key in RUNTIME_CLAUDE_SETTINGS_ENV_KEYS {
        let Some(value) = env.get(*key) else {
            continue;
        };
        if value.trim().is_empty() {
            continue;
        }
        runtime_env.insert((*key).to_string(), value.clone());
    }

    let settings_obj = settings
        .as_object_mut()
        .ok_or_else(|| Error::Other("运行时 settings 必须是 JSON 对象".into()))?;
    validate_runtime_settings_env(settings_obj.get("env"))?;

    if !runtime_env.is_empty() {
        let existing_env = settings_obj.remove("env");
        let mut merged_env = match existing_env {
            Some(Value::Object(map)) => map,
            Some(_) => return Err(Error::Other("运行时 settings.env 必须是对象".into())),
            None => Map::new(),
        };
        for (key, value) in runtime_env {
            if let Some(existing) = merged_env.get(&key) {
                if existing != &Value::String(value.clone()) {
                    return Err(Error::Other(format!(
                        "运行时 settings.env.{key} 与 Claudinal 生成值冲突"
                    )));
                }
            }
            merged_env.insert(key, Value::String(value));
        }
        settings_obj.insert("env".into(), Value::Object(merged_env));
    }

    if settings_obj.is_empty() {
        return Ok(None);
    }
    serde_json::to_string(&settings)
        .map(Some)
        .map_err(Error::from)
}

fn validate_runtime_settings_env(value: Option<&Value>) -> Result<()> {
    let Some(value) = value else {
        return Ok(());
    };
    let Some(env) = value.as_object() else {
        return Err(Error::Other("运行时 settings.env 必须是对象".into()));
    };
    for (key, value) in env {
        if !value.is_string() {
            return Err(Error::Other(format!(
                "运行时 settings.env.{key} 必须是字符串"
            )));
        }
        if RUNTIME_CLAUDE_SETTINGS_ENV_KEYS.contains(&key.as_str())
            || key.starts_with("CLAUDINAL_PROXY_")
            || key == CLAUDE_RUNTIME_SETTINGS_ENV_KEY
        {
            return Err(Error::Other(format!(
                "运行时 settings.env.{key} 由 Claudinal 管理，请使用对应供应商字段配置"
            )));
        }
    }
    Ok(())
}

fn take_proxy_config(
    env: &mut std::collections::HashMap<String, String>,
    effort: Option<&str>,
) -> Result<Option<ProxyConfig>> {
    let Some(target_url) = env.remove("CLAUDINAL_PROXY_TARGET_URL") else {
        return Ok(None);
    };
    let api_key = env.remove("CLAUDINAL_PROXY_API_KEY").unwrap_or_default();
    let input_format = env
        .remove("CLAUDINAL_PROXY_INPUT_FORMAT")
        .unwrap_or_else(|| "anthropic".into());
    let auth_field = env
        .remove("CLAUDINAL_PROXY_AUTH_FIELD")
        .unwrap_or_else(|| "ANTHROPIC_AUTH_TOKEN".into());
    let use_full_url = env
        .remove("CLAUDINAL_PROXY_USE_FULL_URL")
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    let openai_reasoning_effort = env
        .remove("CLAUDINAL_PROXY_OPENAI_REASONING_EFFORT")
        .or_else(|| effort.map(str::to_string))
        .unwrap_or_default();
    let network_proxy_url = session_network_proxy_url(env).unwrap_or_default();
    let network_no_proxy = env
        .get("NO_PROXY")
        .or_else(|| env.get("no_proxy"))
        .cloned()
        .unwrap_or_default();
    let main_model = env.remove("CLAUDINAL_PROXY_MAIN_MODEL").unwrap_or_default();
    let haiku_model = env
        .remove("CLAUDINAL_PROXY_HAIKU_MODEL")
        .unwrap_or_default();
    let sonnet_model = env
        .remove("CLAUDINAL_PROXY_SONNET_MODEL")
        .unwrap_or_default();
    let opus_model = env.remove("CLAUDINAL_PROXY_OPUS_MODEL").unwrap_or_default();
    let fable_model = env
        .remove("CLAUDINAL_PROXY_FABLE_MODEL")
        .unwrap_or_default();
    let available_models = env
        .remove("CLAUDINAL_PROXY_AVAILABLE_MODELS")
        .and_then(|raw| serde_json::from_str::<Vec<String>>(&raw).ok())
        .unwrap_or_default()
        .into_iter()
        .map(|model| model.trim().to_string())
        .filter(|model| !model.is_empty())
        .collect();
    let context_1m_models = env
        .remove("CLAUDINAL_PROXY_CONTEXT_1M_MODELS")
        .and_then(|raw| serde_json::from_str::<Vec<String>>(&raw).ok())
        .unwrap_or_default()
        .into_iter()
        .map(|model| model.trim().to_string())
        .filter(|model| !model.is_empty())
        .collect();
    let cch_seed = env
        .remove("CLAUDINAL_PROXY_CCH_SEED")
        .map(|raw| parse_cch_seed(&raw))
        .transpose()?;
    Ok(Some(ProxyConfig {
        target_url,
        api_key,
        input_format,
        auth_field,
        use_full_url,
        openai_reasoning_effort,
        network_proxy_url,
        network_no_proxy,
        main_model,
        haiku_model,
        sonnet_model,
        opus_model,
        fable_model,
        available_models,
        context_1m_models,
        cch_seed,
    }))
}

fn parse_cch_seed(raw: &str) -> Result<u64> {
    let value = raw.trim();
    if value.is_empty() {
        return Err(Error::Other("CCH seed 不能为空".into()));
    }
    if let Some(hex) = value
        .strip_prefix("0x")
        .or_else(|| value.strip_prefix("0X"))
    {
        if hex.is_empty() || hex.len() > 16 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(Error::Other(
                "CCH seed 必须是 64 位以内的十六进制或十进制整数".into(),
            ));
        }
        return u64::from_str_radix(hex, 16)
            .map_err(|e| Error::Other(format!("CCH seed 无效：{e}")));
    }
    if !value.chars().all(|c| c.is_ascii_digit()) {
        return Err(Error::Other(
            "CCH seed 必须是 64 位以内的十六进制或十进制整数".into(),
        ));
    }
    value
        .parse::<u64>()
        .map_err(|e| Error::Other(format!("CCH seed 无效：{e}")))
}

fn session_network_proxy_url(env: &std::collections::HashMap<String, String>) -> Option<String> {
    [
        "HTTPS_PROXY",
        "https_proxy",
        "ALL_PROXY",
        "all_proxy",
        "HTTP_PROXY",
        "http_proxy",
    ]
    .iter()
    .filter_map(|key| env.get(*key))
    .map(|value| value.trim())
    .find(|value| !value.is_empty())
    .map(str::to_string)
}

fn session_network_no_proxy(env: &std::collections::HashMap<String, String>) -> Option<String> {
    ["NO_PROXY", "no_proxy"]
        .iter()
        .filter_map(|key| env.get(*key))
        .map(|value| value.trim())
        .find(|value| !value.is_empty())
        .map(str::to_string)
}

async fn bridge_socks_proxy_env(env: &mut std::collections::HashMap<String, String>) -> Result<()> {
    let proxy_url = [
        "HTTPS_PROXY",
        "https_proxy",
        "ALL_PROXY",
        "all_proxy",
        "HTTP_PROXY",
        "http_proxy",
    ]
    .iter()
    .find_map(|key| env.get(*key).map(String::as_str))
    .filter(|url| crate::network_proxy::is_socks_proxy_url(url))
    .map(str::to_string);

    let Some(proxy_url) = proxy_url else {
        return Ok(());
    };

    let local_proxy = crate::network_proxy::start_http_connect_bridge(&proxy_url).await?;
    for key in [
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "http_proxy",
        "https_proxy",
        "all_proxy",
    ] {
        env.insert(key.into(), local_proxy.clone());
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionResolution {
    session_id: String,
    request_id: String,
    transport: Option<String>,
    response: Value,
}

#[tauri::command]
pub async fn resolve_permission_request(
    manager: State<'_, Manager>,
    permission_bridge: State<'_, PermissionMcpBridge>,
    resolution: PermissionResolution,
) -> Result<()> {
    if resolution.transport.as_deref() == Some("mcp") {
        return permission_bridge
            .resolve(&resolution.request_id, resolution.response)
            .await;
    }
    manager
        .resolve_control_request(
            &resolution.session_id,
            &resolution.request_id,
            resolution.response,
        )
        .await
}

#[tauri::command]
pub async fn send_user_message(
    manager: State<'_, Manager>,
    session_id: String,
    content_blocks: Value,
    client_message_id: String,
    delivery: crate::proc::manager::UserDelivery,
) -> Result<()> {
    manager
        .send(&session_id, content_blocks, client_message_id, delivery)
        .await
}

#[tauri::command]
pub async fn stop_session(manager: State<'_, Manager>, session_id: String) -> Result<()> {
    manager.stop(&session_id).await
}

/// One-shot title for a live session; the caller falls back to the first prompt.
#[tauri::command]
pub async fn generate_session_title(
    manager: State<'_, Manager>,
    session_id: String,
    conversation: String,
    model: String,
) -> Result<String> {
    manager
        .generate_title(&session_id, &conversation, &model)
        .await
}

/// Provider variables a runtime passes through `--settings` so they outrank
/// a user's settings.env, exactly as the session launch does.
pub(crate) fn runtime_provider_env(
    env: &std::collections::HashMap<String, String>,
) -> Map<String, Value> {
    RUNTIME_CLAUDE_SETTINGS_ENV_KEYS
        .iter()
        .filter_map(|key| {
            env.get(*key)
                .filter(|value| !value.trim().is_empty())
                .map(|value| ((*key).to_string(), Value::String(value.clone())))
        })
        .collect()
}

#[tauri::command]
pub async fn interrupt_session(
    manager: State<'_, Manager>,
    session_id: String,
    cancel_queued: bool,
) -> Result<crate::proc::runtime_controls::InterruptOutcome> {
    manager.interrupt(&session_id, cancel_queued).await
}

/// 返回当前 Claude CLI `--effort` 支持的档位列表（解析 `--help`）。
/// 无 claude / 解析失败时返回空 Vec，前端回退内置清单。
#[tauri::command]
pub async fn detect_effort_levels(manager: State<'_, Manager>) -> Result<Vec<String>> {
    Ok(manager.effort_levels().await.unwrap_or_default())
}

#[tauri::command]
pub async fn get_session_models(manager: State<'_, Manager>, session_id: String) -> Result<Value> {
    manager.runtime_models(&session_id).await
}

#[tauri::command]
pub async fn get_session_runtime_settings(
    manager: State<'_, Manager>,
    session_id: String,
) -> Result<Value> {
    manager.runtime_settings(&session_id).await
}

#[tauri::command]
pub async fn apply_session_runtime_settings(
    manager: State<'_, Manager>,
    session_id: String,
    settings: Value,
    model: Option<String>,
) -> Result<Value> {
    manager
        .apply_runtime_settings(&session_id, settings, model)
        .await
}

#[tauri::command]
pub async fn get_session_context_usage(
    manager: State<'_, Manager>,
    session_id: String,
) -> Result<Value> {
    manager.context_usage(&session_id).await
}

#[tauri::command]
pub async fn preview_session_rewind(
    manager: State<'_, Manager>,
    session_id: String,
    user_message_id: String,
) -> Result<Value> {
    manager.preview_rewind(&session_id, user_message_id).await
}

#[tauri::command]
pub async fn rewind_session_files(
    manager: State<'_, Manager>,
    session_id: String,
    user_message_id: String,
    preview_id: String,
) -> Result<Value> {
    manager
        .rewind_files(&session_id, user_message_id, preview_id)
        .await
}

/// 临时对话（不绑定项目）的默认工作目录：`<安装目录或便携版目录>/.claudinal/chats`。
#[tauri::command]
pub async fn scratch_default_dir() -> Result<String> {
    Ok(crate::app_paths::claudinal_dir()?
        .join("chats")
        .to_string_lossy()
        .into_owned())
}

#[tauri::command]
pub async fn create_dir(path: String) -> Result<()> {
    let p = std::path::PathBuf::from(&path);
    std::fs::create_dir_all(&p).map_err(Error::from)
}

#[tauri::command]
pub async fn path_exists(path: String, details: Option<bool>) -> Result<Value> {
    tokio::task::spawn_blocking(move || {
        let metadata = std::fs::metadata(&path);
        if !details.unwrap_or(false) {
            return Ok(serde_json::json!(metadata.is_ok()));
        }
        let kind = match metadata {
            Ok(metadata) if metadata.is_file() => "file",
            Ok(metadata) if metadata.is_dir() => "directory",
            Ok(_) => "other",
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => "missing",
            Err(error) => return Err(Error::from(error)),
        };
        Ok(serde_json::json!({ "path": path, "exists": kind != "missing", "kind": kind }))
    })
    .await
    .map_err(|error| Error::Other(format!("检查本地路径失败: {error}")))?
}

fn resolve_local_path_with_home(
    path: &str,
    cwd: Option<&str>,
    home: Option<&std::path::Path>,
) -> Result<std::path::PathBuf> {
    let path = path.trim();
    if path.is_empty() || path.contains('\0') {
        return Err(Error::Other("path is empty or invalid".into()));
    }
    if path == "~" || path.starts_with("~/") || path.starts_with("~\\") {
        let home = home.ok_or_else(|| Error::Other("cannot resolve home directory".into()))?;
        return Ok(if path == "~" {
            home.to_path_buf()
        } else {
            home.join(&path[2..])
        });
    }
    let path = std::path::PathBuf::from(path);
    if path.is_absolute() {
        return Ok(path);
    }
    let cwd = cwd
        .filter(|value| std::path::Path::new(value).is_absolute())
        .ok_or_else(|| Error::Other("relative path requires an absolute cwd".into()))?;
    Ok(std::path::Path::new(cwd).join(path))
}

#[tauri::command]
pub async fn resolve_local_path(path: String, cwd: Option<String>) -> Result<String> {
    let home = dirs::home_dir();
    Ok(
        resolve_local_path_with_home(&path, cwd.as_deref(), home.as_deref())?
            .display()
            .to_string(),
    )
}

#[tauri::command]
pub async fn default_workspace_root() -> Result<String> {
    let home = dirs::home_dir().unwrap_or_else(|| std::path::PathBuf::from("."));
    Ok(home.join("claude-projects").display().to_string())
}

#[derive(Serialize)]
pub struct DirEntryInfo {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
}

#[tauri::command]
pub async fn list_dir(path: String) -> Result<Vec<DirEntryInfo>> {
    let p = std::path::Path::new(&path);
    if !p.is_dir() {
        return Err(Error::Other(format!("not a directory: {path}")));
    }
    let mut out = Vec::new();
    for entry in std::fs::read_dir(p)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with('.') {
            continue;
        }
        let meta = match entry.metadata() {
            Ok(m) => m,
            Err(_) => continue,
        };
        out.push(DirEntryInfo {
            name,
            path: entry.path().display().to_string(),
            is_dir: meta.is_dir(),
        });
    }
    out.sort_by(|a, b| match (a.is_dir, b.is_dir) {
        (true, false) => std::cmp::Ordering::Less,
        (false, true) => std::cmp::Ordering::Greater,
        _ => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
    });
    Ok(out)
}

#[tauri::command]
pub async fn list_project_sessions(cwd: String) -> Result<Vec<SessionMeta>> {
    list_sessions_inner(&cwd)
}

#[tauri::command]
pub async fn list_recent_sessions_all(limit: Option<usize>) -> Result<Vec<GlobalSessionMeta>> {
    list_all_inner(limit.unwrap_or(50))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitFileChange {
    pub path: String,
    pub status: String,
    pub additions: u32,
    pub deletions: u32,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitWorktreeStatus {
    pub is_repo: bool,
    pub branch: Option<String>,
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    pub changed_files: u32,
    pub additions: u32,
    pub deletions: u32,
    pub files: Vec<GitFileChange>,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct DiffHunk {
    pub old_start: u32,
    pub old_lines: u32,
    pub new_start: u32,
    pub new_lines: u32,
    pub lines: Vec<String>,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeFileDiff {
    pub path: String,
    pub old_path: Option<String>,
    pub status: String,
    pub additions: u32,
    pub deletions: u32,
    pub binary: bool,
    pub hunks: Vec<DiffHunk>,
    /// 仅行尾符变化（如 "CRLF → LF"）；此时不生成 hunks，避免整文件 -/+ 噪音。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub eol_only: Option<String>,
    /// 审查预算导致此文件 diff 不完整或未生成。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notice: Option<FileDiffNotice>,
}

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FileDiffNotice {
    /// 输出预算用尽：hunks 只含前 `shown_lines` 行，增删计数仍覆盖整个文件。
    Truncated {
        #[serde(rename = "shownLines")]
        shown_lines: u32,
    },
    /// 时间预算用尽：未生成 hunks 与计数。
    TimedOut,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeDiff {
    pub is_repo: bool,
    pub files: Vec<WorktreeFileDiff>,
    pub patch_error: Option<String>,
    /// 预算说明（非读取失败）：哪些文件被截断或未生成 diff。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub patch_notice: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenPathResult {
    pub action: String,
    pub path: String,
    pub fallback_path: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GithubCliStatus {
    pub installed: bool,
    pub path: Option<String>,
    pub version: Option<String>,
    pub authenticated: bool,
    pub user: Option<String>,
    pub message: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitBranchInfo {
    pub name: String,
    pub current: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitBranchList {
    pub is_repo: bool,
    pub current: Option<String>,
    pub branches: Vec<GitBranchInfo>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitWorktreeInfo {
    pub path: String,
    pub head: Option<String>,
    pub branch: Option<String>,
    pub detached: bool,
    pub bare: bool,
    pub locked: Option<String>,
    pub prunable: Option<String>,
    pub current: bool,
    pub exists: bool,
    pub changed_files: Option<u32>,
    pub status_error: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitWorktreeList {
    pub is_repo: bool,
    pub current_root: Option<String>,
    pub worktrees: Vec<GitWorktreeInfo>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitCreateWorktreeRequest {
    pub cwd: String,
    pub path: String,
    pub branch: String,
    pub base: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitCreateWorktreeResult {
    pub path: String,
    pub branch: String,
}

fn git_worktree_status_inner(cwd: String) -> Result<GitWorktreeStatus> {
    if !std::path::Path::new(&cwd).is_dir() {
        return Err(Error::Other(format!("cwd not a directory: {cwd}")));
    }
    if !command_success(std::process::Command::new("git").args([
        "-C",
        &cwd,
        "rev-parse",
        "--is-inside-work-tree",
    ])) {
        return Ok(GitWorktreeStatus {
            is_repo: false,
            branch: None,
            upstream: None,
            ahead: 0,
            behind: 0,
            changed_files: 0,
            additions: 0,
            deletions: 0,
            files: vec![],
        });
    }

    let branch = command_stdout(std::process::Command::new("git").args([
        "-C",
        &cwd,
        "branch",
        "--show-current",
    ]))?
    .trim()
    .to_string();
    let branch = if branch.is_empty() {
        command_stdout(std::process::Command::new("git").args([
            "-C",
            &cwd,
            "rev-parse",
            "--short",
            "HEAD",
        ]))
        .ok()
        .map(|s| format!("detached:{}", s.trim()))
    } else {
        Some(branch)
    };

    let upstream = command_stdout(std::process::Command::new("git").args([
        "-C",
        &cwd,
        "rev-parse",
        "--abbrev-ref",
        "--symbolic-full-name",
        "@{u}",
    ]))
    .ok()
    .map(|s| s.trim().to_string())
    .filter(|s| !s.is_empty());

    let (behind, ahead) = if upstream.is_some() {
        command_stdout(std::process::Command::new("git").args([
            "-C",
            &cwd,
            "rev-list",
            "--left-right",
            "--count",
            "@{u}...HEAD",
        ]))
        .ok()
        .and_then(|s| {
            let mut parts = s.split_whitespace();
            let behind = parts.next()?.parse::<u32>().ok()?;
            let ahead = parts.next()?.parse::<u32>().ok()?;
            Some((behind, ahead))
        })
        .unwrap_or((0, 0))
    } else {
        (0, 0)
    };

    let numstat_raw = command_stdout(std::process::Command::new("git").args([
        "-C",
        &cwd,
        "diff",
        "--numstat",
        "HEAD",
        "--",
    ]))
    .unwrap_or_default();
    let numstat = parse_git_numstat(&numstat_raw);
    let status_raw = command_stdout(std::process::Command::new("git").args([
        "-C",
        &cwd,
        "--no-optional-locks",
        "status",
        "--porcelain=v1",
        "-z",
    ]))?;
    let mut files = Vec::new();
    let mut entries = status_raw.split('\0').filter(|s| !s.is_empty()).peekable();
    while let Some(entry) = entries.next() {
        if entry.len() < 4 {
            continue;
        }
        let status = entry[..2].trim().to_string();
        let path = entry[3..].to_string();
        if status.starts_with('R') || status.starts_with('C') {
            let _ = entries.next();
        }
        let (additions, deletions) = numstat.get(&path).copied().unwrap_or((0, 0));
        files.push(GitFileChange {
            path,
            status,
            additions,
            deletions,
        });
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    let additions = files.iter().map(|f| f.additions).sum();
    let deletions = files.iter().map(|f| f.deletions).sum();

    Ok(GitWorktreeStatus {
        is_repo: true,
        branch,
        upstream,
        ahead,
        behind,
        changed_files: files.len() as u32,
        additions,
        deletions,
        files,
    })
}

#[tauri::command]
pub async fn git_worktree_status(cwd: String) -> Result<GitWorktreeStatus> {
    git_worktree_status_inner(cwd)
}

#[tauri::command]
pub async fn worktree_diff(cwd: String) -> Result<WorktreeDiff> {
    let root = std::path::Path::new(&cwd);
    if !root.is_dir() {
        return Err(Error::Other(format!("cwd not a directory: {cwd}")));
    }
    if !command_success(std::process::Command::new("git").args([
        "-C",
        &cwd,
        "rev-parse",
        "--is-inside-work-tree",
    ])) {
        return Ok(WorktreeDiff {
            is_repo: false,
            files: vec![],
            patch_error: None,
            patch_notice: None,
        });
    }

    let status_raw = command_stdout(std::process::Command::new("git").args([
        "-C",
        &cwd,
        "--no-optional-locks",
        "status",
        "--porcelain=v1",
        "-z",
        "--untracked-files=all",
    ]))?;
    let statuses = parse_git_status_z(&status_raw);

    let patch_raw = command_stdout(std::process::Command::new("git").args([
        "-C",
        &cwd,
        "-c",
        "core.quotePath=false",
        "diff",
        "--patch",
        "--no-color",
        "--no-ext-diff",
        "--unified=80",
        "HEAD",
        "--",
    ]))?;
    let numstat_raw = command_stdout(std::process::Command::new("git").args([
        "-C",
        &cwd,
        "-c",
        "core.quotePath=false",
        "diff",
        "--numstat",
        "HEAD",
        "--",
    ]))?;
    let numstat = parse_git_numstat(&numstat_raw);

    let mut files = parse_git_patch(&patch_raw);
    let mut index = std::collections::HashMap::new();
    for (idx, file) in files.iter().enumerate() {
        index.insert(file.path.clone(), idx);
    }

    for status in statuses {
        if let Some(idx) = index.get(&status.path).copied() {
            let file = &mut files[idx];
            file.status = status.status;
            file.old_path = status.old_path.or_else(|| file.old_path.clone());
            if let Some((additions, deletions)) = numstat.get(&file.path).copied() {
                file.additions = additions;
                file.deletions = deletions;
            }
            continue;
        }

        if status.status == "??" {
            if let Some(file) = untracked_file_diff(root, &status.path) {
                index.insert(file.path.clone(), files.len());
                files.push(file);
            }
        }
    }

    for file in &mut files {
        if let Some((additions, deletions)) = numstat.get(&file.path).copied() {
            file.additions = additions;
            file.deletions = deletions;
        }
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));

    Ok(WorktreeDiff {
        is_repo: true,
        files,
        patch_error: None,
        patch_notice: None,
    })
}

#[tauri::command]
pub async fn review_snapshot_start(cwd: String, id: Option<String>) -> Result<ReviewSnapshotStart> {
    crate::review_snapshot::start(cwd, id).await
}

/// Freeze this turn before allowing any next-turn workspace writes.
#[tauri::command]
pub async fn review_snapshot_freeze(id: String) -> Result<ReviewSnapshotStart> {
    crate::review_snapshot::freeze(id).await
}

/// Compute only from the frozen boundary; never fall back to scanning live files.
#[tauri::command]
pub async fn review_snapshot_finish(id: String) -> Result<ReviewSnapshotFinish> {
    crate::review_snapshot::finish(id).await
}

#[tauri::command]
pub async fn review_snapshot_cancel(id: String) -> Result<()> {
    crate::review_snapshot::cancel(id).await
}

fn review_snapshot_root() -> std::path::PathBuf {
    crate::review_snapshot::root()
}

/// 启动期回收历史残留的审查快照目录。
///
/// 快照 id 只存在于前端运行内存（RunningSession.reviewSnapshotId），不跨进程持久化；
/// 应用崩溃、直接关窗（无 JS 端 teardown）、finish 时 remove_dir_all 失败等都会把
/// 临时目录留在 %TEMP%/claudinal-review-snapshots 下，而每个快照是项目全部文本文件
/// 的基线副本，体积可观。这里按目录 mtime 做 24h 兜底回收——不直接清空整个根目录，
/// 避免误删同机并行运行的另一个实例正在使用的活动快照。
pub fn cleanup_stale_review_snapshots() {
    const STALE_AFTER: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);
    let removed = cleanup_review_snapshots_in(&review_snapshot_root(), STALE_AFTER);
    if removed > 0 {
        tracing::info!("cleaned {removed} stale review snapshot dir(s)");
    }
}

fn cleanup_review_snapshots_in(root: &std::path::Path, max_age: std::time::Duration) -> usize {
    let Ok(entries) = std::fs::read_dir(root) else {
        return 0;
    };
    let now = std::time::SystemTime::now();
    let mut removed = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let stale = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age >= max_age);
        if stale && std::fs::remove_dir_all(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}

pub(crate) fn classify_review_snapshot_changes(
    before: Vec<ReviewSnapshotFile>,
    mut after: std::collections::HashMap<String, ReviewCurrentFile>,
) -> Vec<ReviewSnapshotChange> {
    let mut changes = Vec::new();
    for file in before {
        match after.remove(&file.path) {
            Some(current) => {
                if file.hash != current.hash || file.size != current.size {
                    changes.push(ReviewSnapshotChange {
                        path: file.path.clone(),
                        status: "M".into(),
                        before: Some(file),
                        after: Some(current),
                    });
                }
            }
            None => changes.push(ReviewSnapshotChange {
                path: file.path.clone(),
                status: "D".into(),
                before: Some(file),
                after: None,
            }),
        }
    }
    for (path, current) in after {
        changes.push(ReviewSnapshotChange {
            path,
            status: "A".into(),
            before: None,
            after: Some(current),
        });
    }
    changes.sort_by(|a, b| a.path.cmp(&b.path));
    changes
}

pub(crate) fn review_snapshot_changes_to_diff(
    snapshot_dir: &std::path::Path,
    changes: &[ReviewSnapshotChange],
    control: &ReviewControl,
) -> ReviewDiffFiles {
    let mut files = Vec::with_capacity(changes.len());
    let mut patch_error = None;
    let mut budget = crate::review_diff::OutputBudget::default();
    for change in changes {
        let binary = change.before.as_ref().is_some_and(|f| f.binary)
            || change.after.as_ref().is_some_and(|f| f.binary);
        let mut file = review_file_list_only_diff(change, binary);
        if binary {
            files.push(file);
            continue;
        }
        // Past the deadline only cancellation remains, and the caller
        // discards cancelled results.
        if control.check().is_err() {
            file.notice = Some(FileDiffNotice::TimedOut);
            files.push(file);
            continue;
        }
        match review_change_diff(snapshot_dir, change, control, &mut budget) {
            Ok((outcome, eol_only)) => {
                file.additions = outcome.additions;
                file.deletions = outcome.deletions;
                file.binary = outcome.binary;
                file.hunks = outcome.hunks;
                file.eol_only = eol_only.map(str::to_string);
                file.notice = if outcome.timed_out {
                    Some(FileDiffNotice::TimedOut)
                } else if outcome.truncated {
                    Some(FileDiffNotice::Truncated {
                        shown_lines: outcome.shown_lines,
                    })
                } else {
                    None
                };
            }
            Err(reason) => {
                record_patch_error(&mut patch_error, format!("{}: {reason}", change.path))
            }
        }
        files.push(file);
    }
    let patch_notice = review_budget_notice(&files);
    ReviewDiffFiles {
        files,
        patch_error,
        patch_notice,
    }
}

pub(crate) struct ReviewDiffFiles {
    pub files: Vec<WorktreeFileDiff>,
    /// Real read failures.
    pub patch_error: Option<String>,
    /// Output/time budget notices; not failures.
    pub patch_notice: Option<String>,
}

fn review_budget_notice(files: &[WorktreeFileDiff]) -> Option<String> {
    let mut truncated = files.iter().filter_map(|file| match file.notice {
        Some(FileDiffNotice::Truncated { shown_lines }) => Some((file, shown_lines)),
        _ => None,
    });
    let timed_out = files
        .iter()
        .filter(|file| file.notice == Some(FileDiffNotice::TimedOut))
        .count();
    let mut notices = Vec::new();
    if let Some((first, shown_lines)) = truncated.next() {
        let rest = truncated.count();
        let mut text = format!(
            "审查 diff 达到输出预算：{} 仅显示前 {shown_lines} 行",
            first.path
        );
        if rest > 0 {
            text.push_str(&format!("，另有 {rest} 个文件未完整显示"));
        }
        notices.push(text);
    }
    if timed_out > 0 {
        notices.push(format!(
            "审查 diff 超出时间预算：{timed_out} 个文件未生成 diff，已保留文件列表"
        ));
    }
    (!notices.is_empty()).then(|| notices.join("；"))
}

fn review_change_diff(
    snapshot_dir: &std::path::Path,
    change: &ReviewSnapshotChange,
    control: &ReviewControl,
    budget: &mut crate::review_diff::OutputBudget,
) -> std::result::Result<(crate::review_diff::DiffOutcome, Option<&'static str>), String> {
    let before = match &change.before {
        Some(before) => {
            let path = before.baseline_path.as_ref().ok_or("缺少审查基线文本")?;
            crate::review_snapshot::bounded_read(
                &snapshot_dir.join(path),
                crate::review_snapshot::MAX_FILE_BYTES,
                Some(control),
            )
            .map_err(|error| format!("读取审查基线失败: {error}"))?
        }
        None => Vec::new(),
    };
    let after = match &change.after {
        Some(after) => after.content.as_ref().ok_or("缺少审查终点文本")?.as_bytes(),
        None => &[],
    };
    let eol_only = line_ending_only_change(&before, after);
    let outcome = crate::review_diff::diff_texts(&before, after, control.deadline(), budget);
    Ok((outcome, eol_only))
}

/// 两段字节在把 "\r\n" 归一为 "\n" 后相同、但原始字节不同 → 仅行尾符变化。
/// 返回 "CRLF → LF" / "LF → CRLF" / "混合"。
pub(crate) fn line_ending_only_change(old: &[u8], new: &[u8]) -> Option<&'static str> {
    if old == new {
        return None;
    }
    let normalize = |bytes: &[u8]| -> Vec<u8> {
        let mut out = Vec::with_capacity(bytes.len());
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'\r' && bytes.get(i + 1) == Some(&b'\n') {
                i += 1;
                continue;
            }
            out.push(bytes[i]);
            i += 1;
        }
        out
    };
    if normalize(old) != normalize(new) {
        return None;
    }
    // (CRLF 个数, 裸 LF 个数)
    let style = |bytes: &[u8]| -> (usize, usize) {
        let mut crlf = 0;
        let mut lf = 0;
        for (i, b) in bytes.iter().enumerate() {
            if *b == b'\n' {
                if i > 0 && bytes[i - 1] == b'\r' {
                    crlf += 1;
                } else {
                    lf += 1;
                }
            }
        }
        (crlf, lf)
    };
    match (style(old), style(new)) {
        ((crlf, 0), (0, lf)) if crlf > 0 && lf > 0 => Some("CRLF → LF"),
        ((0, lf), (crlf, 0)) if crlf > 0 && lf > 0 => Some("LF → CRLF"),
        _ => Some("混合"),
    }
}

fn record_patch_error(slot: &mut Option<String>, message: String) {
    if slot.is_none() {
        *slot = Some(message);
    }
}

fn review_file_list_only_diff(change: &ReviewSnapshotChange, binary: bool) -> WorktreeFileDiff {
    WorktreeFileDiff {
        path: change.path.clone(),
        old_path: None,
        status: change.status.clone(),
        additions: 0,
        deletions: 0,
        binary,
        hunks: Vec::new(),
        eol_only: None,
        notice: None,
    }
}

#[cfg(test)]
fn command_git_no_index_diff(
    old_path: &std::path::Path,
    new_path: &std::path::Path,
) -> std::result::Result<String, String> {
    let control = ReviewControl::new(
        std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        std::time::Duration::from_secs(3),
    );
    crate::review_snapshot::git_diff(old_path, new_path, &control)
}

#[tauri::command]
pub async fn git_branch_list(cwd: String) -> Result<GitBranchList> {
    if !std::path::Path::new(&cwd).is_dir() {
        return Err(Error::Other(format!("cwd not a directory: {cwd}")));
    }
    if !command_success(std::process::Command::new("git").args([
        "-C",
        &cwd,
        "rev-parse",
        "--is-inside-work-tree",
    ])) {
        return Ok(GitBranchList {
            is_repo: false,
            current: None,
            branches: vec![],
        });
    }
    let current = command_stdout(std::process::Command::new("git").args([
        "-C",
        &cwd,
        "branch",
        "--show-current",
    ]))
    .ok()
    .map(|s| s.trim().to_string())
    .filter(|s| !s.is_empty());
    let raw = command_stdout(std::process::Command::new("git").args([
        "-C",
        &cwd,
        "for-each-ref",
        "--format=%(refname:short)",
        "refs/heads",
    ]))?;
    let mut branches = raw
        .lines()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(|name| GitBranchInfo {
            name: name.to_string(),
            current: current.as_deref() == Some(name),
        })
        .collect::<Vec<_>>();
    branches.sort_by(|a, b| match (a.current, b.current) {
        (true, false) => std::cmp::Ordering::Less,
        (false, true) => std::cmp::Ordering::Greater,
        _ => a.name.cmp(&b.name),
    });
    Ok(GitBranchList {
        is_repo: true,
        current,
        branches,
    })
}

#[tauri::command]
pub async fn git_checkout_branch(cwd: String, branch: String, create: Option<bool>) -> Result<()> {
    if !std::path::Path::new(&cwd).is_dir() {
        return Err(Error::Other(format!("cwd not a directory: {cwd}")));
    }
    let branch = branch.trim();
    validate_git_branch_name(branch)?;
    let mut cmd = std::process::Command::new("git");
    cmd.args(["-C", &cwd, "switch"]);
    if create.unwrap_or(false) {
        cmd.arg("-c");
    }
    cmd.arg(branch);
    command_stdout(&mut cmd).map(|_| ())
}

#[tauri::command]
pub async fn git_worktree_list(cwd: String) -> Result<GitWorktreeList> {
    if !std::path::Path::new(&cwd).is_dir() {
        return Err(Error::Other(format!("cwd not a directory: {cwd}")));
    }
    if !command_success(std::process::Command::new("git").args([
        "-C",
        &cwd,
        "rev-parse",
        "--is-inside-work-tree",
    ])) {
        return Ok(GitWorktreeList {
            is_repo: false,
            current_root: None,
            worktrees: vec![],
        });
    }

    let current_root = command_stdout(std::process::Command::new("git").args([
        "-C",
        &cwd,
        "rev-parse",
        "--show-toplevel",
    ]))?
    .trim()
    .to_string();
    let raw = command_stdout(std::process::Command::new("git").args([
        "-C",
        &cwd,
        "worktree",
        "list",
        "--porcelain",
    ]))?;
    let mut worktrees = parse_git_worktree_porcelain(&raw, &current_root);

    for worktree in &mut worktrees {
        if !worktree.exists || worktree.bare {
            continue;
        }
        match git_worktree_status_inner(worktree.path.clone()) {
            Ok(status) => worktree.changed_files = Some(status.changed_files),
            Err(err) => worktree.status_error = Some(err.to_string()),
        }
    }

    Ok(GitWorktreeList {
        is_repo: true,
        current_root: Some(current_root),
        worktrees,
    })
}

#[tauri::command]
pub async fn git_suggest_worktree_path(cwd: String, branch: String) -> Result<String> {
    if !std::path::Path::new(&cwd).is_dir() {
        return Err(Error::Other(format!("cwd not a directory: {cwd}")));
    }
    let current_root = git_root(&cwd)?;
    validate_git_branch_name(branch.trim())?;
    let repo = std::path::Path::new(&current_root)
        .file_name()
        .and_then(|name| name.to_str())
        .map(sanitize_path_component)
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "repo".into());
    let token = sanitize_path_component(branch.trim());
    let home =
        dirs::home_dir().ok_or_else(|| Error::Other("cannot resolve home directory".into()))?;
    Ok(home
        .join(".codex")
        .join("worktrees")
        .join(token)
        .join(repo)
        .display()
        .to_string())
}

#[tauri::command]
pub async fn git_create_worktree(req: GitCreateWorktreeRequest) -> Result<GitCreateWorktreeResult> {
    if !std::path::Path::new(&req.cwd).is_dir() {
        return Err(Error::Other(format!("cwd not a directory: {}", req.cwd)));
    }
    let _current_root = git_root(&req.cwd)?;
    let branch = req.branch.trim();
    validate_git_branch_name(branch)?;
    let base = req
        .base
        .as_deref()
        .map(str::trim)
        .filter(|base| !base.is_empty())
        .unwrap_or("HEAD");
    validate_git_ref_arg(base, "base ref")?;
    let target = clean_path_arg(&req.path, "worktree path")?;
    if let Some(parent) = target.parent() {
        if !parent.as_os_str().is_empty() && !parent.exists() {
            std::fs::create_dir_all(parent).map_err(Error::from)?;
        }
    }

    let mut cmd = std::process::Command::new("git");
    cmd.args(["-C", &req.cwd, "worktree", "add", "-b", branch, "--"])
        .arg(&target)
        .arg(base);
    command_stdout(&mut cmd).map(|_| GitCreateWorktreeResult {
        path: target.display().to_string(),
        branch: branch.to_string(),
    })
}

#[tauri::command]
pub async fn git_remove_worktree(cwd: String, path: String) -> Result<()> {
    if !std::path::Path::new(&cwd).is_dir() {
        return Err(Error::Other(format!("cwd not a directory: {cwd}")));
    }
    let target = clean_path_arg(&path, "worktree path")?;
    let current_root = command_stdout(std::process::Command::new("git").args([
        "-C",
        &cwd,
        "rev-parse",
        "--show-toplevel",
    ]))?
    .trim()
    .to_string();
    if same_path(&target, std::path::Path::new(&current_root)) {
        return Err(Error::Other("cannot remove the current worktree".into()));
    }

    let mut cmd = std::process::Command::new("git");
    cmd.args(["-C", &cwd, "worktree", "remove", "--"])
        .arg(&target);
    command_stdout(&mut cmd).map(|_| ())
}

#[tauri::command]
pub async fn normalize_proxy_url_for_http_client(proxy_url: String) -> Result<String> {
    let proxy_url = proxy_url.trim();
    if proxy_url.is_empty() {
        return Err(Error::Other("proxy url required".into()));
    }
    reqwest::Url::parse(proxy_url).map_err(|e| Error::Other(format!("invalid proxy url: {e}")))?;
    if crate::network_proxy::is_socks_proxy_url(proxy_url) {
        return crate::network_proxy::start_http_connect_bridge(proxy_url).await;
    }
    Ok(proxy_url.to_string())
}

#[tauri::command]
pub async fn github_cli_status(
    env: Option<std::collections::HashMap<String, String>>,
) -> Result<GithubCliStatus> {
    use tokio::process::Command as AsyncCommand;
    use tokio::time::{timeout, Duration};

    let path = match which::which("gh") {
        Ok(path) => path,
        Err(_) => {
            return Ok(GithubCliStatus {
                installed: false,
                path: None,
                version: None,
                authenticated: false,
                user: None,
                message: "未找到 gh CLI".into(),
            })
        }
    };

    // 前端传来的 GUI 代理 env（HTTP_PROXY 等）。socks5 url gh (Go) 不识别，
    // 沿用 spawn_session 同款 bridge_socks_proxy_env 桥接成本地 HTTP CONNECT 代理。
    let mut env = env.unwrap_or_default();
    bridge_socks_proxy_env(&mut env).await?;

    // `gh --version` 是本地查询；`gh auth status` 会向 github.com 验证 token，
    // 离线 / 网络差时会卡很久。两者并行 + 各自加超时，并通过 kill_on_drop 保证
    // 超时后子进程不会留下来。
    let version_path = path.clone();
    let version_env = env.clone();
    let version_fut = async move {
        let mut cmd = AsyncCommand::new(&version_path);
        cmd.arg("--version");
        for (k, v) in &version_env {
            cmd.env(k, v);
        }
        cmd.kill_on_drop(true);
        hide_tokio_window(&mut cmd);
        cmd.output().await.ok()
    };
    let auth_path = path.clone();
    let auth_env = env;
    let auth_fut = async move {
        let mut cmd = AsyncCommand::new(&auth_path);
        cmd.args(["auth", "status"]);
        for (k, v) in &auth_env {
            cmd.env(k, v);
        }
        cmd.kill_on_drop(true);
        hide_tokio_window(&mut cmd);
        cmd.output().await.ok()
    };

    let (version_res, auth_res) = tokio::join!(
        timeout(Duration::from_secs(3), version_fut),
        timeout(Duration::from_secs(6), auth_fut),
    );

    let version = version_res.ok().flatten().and_then(|out| {
        if out.status.success() {
            String::from_utf8_lossy(&out.stdout)
                .lines()
                .next()
                .map(str::to_string)
        } else {
            None
        }
    });

    let auth_timed_out = auth_res.is_err();
    let auth = auth_res.ok().flatten();
    let authenticated = auth.as_ref().is_some_and(|out| out.status.success());
    let auth_text = auth
        .map(|out| {
            let mut s = String::from_utf8_lossy(&out.stdout).to_string();
            s.push_str(&String::from_utf8_lossy(&out.stderr));
            s
        })
        .unwrap_or_default();
    let user = auth_text
        .lines()
        .find_map(|line| line.split(" account ").nth(1))
        .map(|tail| {
            tail.split_whitespace()
                .next()
                .unwrap_or("")
                .trim_matches(|c| c == '(' || c == ')' || c == ',')
                .to_string()
        })
        .filter(|s| !s.is_empty());

    let message = if authenticated {
        "GitHub CLI 已认证".into()
    } else if auth_timed_out {
        "认证检测超时".into()
    } else {
        "GitHub CLI 未通过身份验证，请在终端运行 gh auth login".into()
    };

    Ok(GithubCliStatus {
        installed: true,
        path: Some(path.display().to_string()),
        version,
        authenticated,
        user,
        message,
    })
}

fn command_stdout(cmd: &mut std::process::Command) -> Result<String> {
    hide_std_window(cmd);
    let out = cmd.output().map_err(Error::from)?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(Error::Other(stderr.trim().to_string()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

fn command_success(cmd: &mut std::process::Command) -> bool {
    hide_std_window(cmd);
    cmd.output().is_ok_and(|out| out.status.success())
}

fn git_root(cwd: &str) -> Result<String> {
    let inside = command_stdout(std::process::Command::new("git").args([
        "-C",
        cwd,
        "rev-parse",
        "--is-inside-work-tree",
    ]))?;
    if inside.trim() != "true" {
        return Err(Error::Other("current project is not a Git worktree".into()));
    }
    Ok(command_stdout(std::process::Command::new("git").args([
        "-C",
        cwd,
        "rev-parse",
        "--show-toplevel",
    ]))?
    .trim()
    .to_string())
}

fn validate_git_branch_name(branch: &str) -> Result<()> {
    if branch.is_empty()
        || branch.contains('\0')
        || branch.starts_with('-')
        || branch.contains("..")
        || branch.contains('~')
        || branch.contains('^')
        || branch.contains(':')
        || branch.contains('?')
        || branch.contains('*')
        || branch.contains('[')
        || branch.ends_with('/')
        || branch.ends_with(".lock")
    {
        return Err(Error::Other(format!("invalid branch name: {branch}")));
    }
    Ok(())
}

fn validate_git_ref_arg(value: &str, label: &str) -> Result<()> {
    if value.trim().is_empty() || value.contains('\0') {
        return Err(Error::Other(format!("{label} required")));
    }
    Ok(())
}

fn sanitize_path_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut last_dash = false;
    for ch in raw.chars() {
        let next = if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') {
            last_dash = false;
            Some(ch.to_ascii_lowercase())
        } else if last_dash {
            None
        } else {
            last_dash = true;
            Some('-')
        };
        if let Some(ch) = next {
            out.push(ch);
        }
    }
    let trimmed = out.trim_matches('-').trim_matches('.').to_string();
    if trimmed.is_empty() {
        "worktree".into()
    } else {
        trimmed
    }
}

fn clean_path_arg(path: &str, label: &str) -> Result<std::path::PathBuf> {
    let path = path.trim();
    if path.is_empty() || path.contains('\0') {
        return Err(Error::Other(format!("{label} required")));
    }
    Ok(std::path::PathBuf::from(path))
}

fn path_key(path: &std::path::Path) -> String {
    let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let normalized = path
        .to_string_lossy()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_string();
    if cfg!(windows) {
        normalized.to_lowercase()
    } else {
        normalized
    }
}

fn same_path(left: &std::path::Path, right: &std::path::Path) -> bool {
    path_key(left) == path_key(right)
}

fn parse_git_worktree_porcelain(raw: &str, current_root: &str) -> Vec<GitWorktreeInfo> {
    let mut out = Vec::new();
    let mut current: Option<GitWorktreeInfo> = None;
    let current_root = std::path::Path::new(current_root);

    for line in raw.lines() {
        if line.is_empty() {
            continue;
        }
        if let Some(path) = line.strip_prefix("worktree ") {
            if let Some(worktree) = current.take() {
                out.push(worktree);
            }
            let path = path.to_string();
            let path_ref = std::path::Path::new(&path);
            current = Some(GitWorktreeInfo {
                current: same_path(path_ref, current_root),
                exists: path_ref.is_dir(),
                path,
                head: None,
                branch: None,
                detached: false,
                bare: false,
                locked: None,
                prunable: None,
                changed_files: None,
                status_error: None,
            });
            continue;
        }

        let Some(worktree) = current.as_mut() else {
            continue;
        };
        if let Some(head) = line.strip_prefix("HEAD ") {
            worktree.head = Some(head.to_string());
        } else if let Some(branch) = line.strip_prefix("branch ") {
            worktree.branch = Some(
                branch
                    .strip_prefix("refs/heads/")
                    .unwrap_or(branch)
                    .to_string(),
            );
        } else if line == "detached" {
            worktree.detached = true;
        } else if line == "bare" {
            worktree.bare = true;
        } else if line == "locked" {
            worktree.locked = Some(String::new());
        } else if let Some(reason) = line.strip_prefix("locked ") {
            worktree.locked = Some(reason.to_string());
        } else if line == "prunable" {
            worktree.prunable = Some(String::new());
        } else if let Some(reason) = line.strip_prefix("prunable ") {
            worktree.prunable = Some(reason.to_string());
        }
    }

    if let Some(worktree) = current {
        out.push(worktree);
    }
    out
}

fn parse_git_numstat(raw: &str) -> std::collections::HashMap<String, (u32, u32)> {
    let mut out = std::collections::HashMap::new();
    for line in raw.lines() {
        let mut parts = line.splitn(3, '\t');
        let additions = parts
            .next()
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(0);
        let deletions = parts
            .next()
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(0);
        let Some(path) = parts.next() else {
            continue;
        };
        out.insert(path.to_string(), (additions, deletions));
    }
    out
}

struct GitStatusEntry {
    path: String,
    old_path: Option<String>,
    status: String,
}

fn parse_git_status_z(raw: &str) -> Vec<GitStatusEntry> {
    let mut out = Vec::new();
    let mut entries = raw.split('\0').filter(|s| !s.is_empty());
    while let Some(entry) = entries.next() {
        if entry.len() < 4 {
            continue;
        }
        let status = entry[..2].trim().to_string();
        let path = entry[3..].replace('\\', "/");
        let old_path = if status.starts_with('R') || status.starts_with('C') {
            entries.next().map(|s| s.replace('\\', "/"))
        } else {
            None
        };
        out.push(GitStatusEntry {
            path,
            old_path,
            status,
        });
    }
    out
}

pub(crate) fn parse_git_patch(raw: &str) -> Vec<WorktreeFileDiff> {
    parse_git_patch_with_paths(raw, std::iter::empty())
}

pub(crate) fn parse_git_patch_with_paths<'a>(
    raw: &str,
    mut paths: impl Iterator<Item = &'a str>,
) -> Vec<WorktreeFileDiff> {
    let mut files = Vec::new();
    let mut current: Option<WorktreeFileDiff> = None;
    let mut current_hunk: Option<DiffHunk> = None;

    for line in raw.lines() {
        if line.starts_with("diff --git ") {
            push_hunk(&mut current, &mut current_hunk);
            push_file(&mut files, current.take());
            let (old_path, path) = parse_diff_git_header(line);
            current = Some(WorktreeFileDiff {
                path: paths.next().map(str::to_owned).or(path).unwrap_or_default(),
                old_path,
                status: "M".into(),
                additions: 0,
                deletions: 0,
                binary: false,
                hunks: Vec::new(),
                eol_only: None,
                notice: None,
            });
            continue;
        }

        let Some(file) = current.as_mut() else {
            continue;
        };

        if line.starts_with("@@ ") {
            push_hunk(&mut current, &mut current_hunk);
            current_hunk = parse_unified_hunk_header(line);
            continue;
        }
        if let Some(hunk) = current_hunk.as_mut() {
            if line.starts_with('+') {
                file.additions += 1;
            } else if line.starts_with('-') {
                file.deletions += 1;
            }
            hunk.lines.push(line.to_string());
            continue;
        }
        if let Some(path) = line.strip_prefix("--- ") {
            file.old_path = parse_diff_marker_path(path);
            continue;
        }
        if let Some(path) = line.strip_prefix("+++ ") {
            if let Some(path) = parse_diff_marker_path(path) {
                file.path = path;
            }
            continue;
        }
        if let Some(path) = line.strip_prefix("rename from ") {
            file.old_path = Some(path.replace('\\', "/"));
            file.status = "R".into();
            continue;
        }
        if let Some(path) = line.strip_prefix("rename to ") {
            file.path = path.replace('\\', "/");
            file.status = "R".into();
            continue;
        }
        if line == "new file mode" || line.starts_with("new file mode ") {
            file.status = "A".into();
            continue;
        }
        if line == "deleted file mode" || line.starts_with("deleted file mode ") {
            file.status = "D".into();
            continue;
        }
        if line.starts_with("Binary files ") || line == "GIT binary patch" {
            file.binary = true;
            continue;
        }
    }

    push_hunk(&mut current, &mut current_hunk);
    push_file(&mut files, current);
    files
}

fn push_hunk(file: &mut Option<WorktreeFileDiff>, hunk: &mut Option<DiffHunk>) {
    let Some(hunk) = hunk.take() else {
        return;
    };
    if let Some(file) = file.as_mut() {
        file.hunks.push(hunk);
    }
}

fn push_file(files: &mut Vec<WorktreeFileDiff>, file: Option<WorktreeFileDiff>) {
    let Some(mut file) = file else {
        return;
    };
    if file.path.is_empty() {
        if let Some(old_path) = file.old_path.clone() {
            file.path = old_path;
        }
    }
    if !file.path.is_empty() {
        files.push(file);
    }
}

fn parse_diff_git_header(line: &str) -> (Option<String>, Option<String>) {
    let Some(rest) = line.strip_prefix("diff --git ") else {
        return (None, None);
    };
    let Some(rest) = rest.strip_prefix("a/") else {
        return (None, None);
    };
    let Some(idx) = rest.find(" b/") else {
        return (None, None);
    };
    let old_path = rest[..idx].replace('\\', "/");
    let new_path = rest[idx + 3..].replace('\\', "/");
    (Some(old_path), Some(new_path))
}

fn parse_diff_marker_path(raw: &str) -> Option<String> {
    let path = raw.trim().split('\t').next().unwrap_or("").trim();
    if path == "/dev/null" || path.is_empty() {
        return None;
    }
    let path = path
        .strip_prefix("a/")
        .or_else(|| path.strip_prefix("b/"))
        .unwrap_or(path);
    Some(path.replace('\\', "/"))
}

fn parse_unified_hunk_header(line: &str) -> Option<DiffHunk> {
    let header = line.strip_prefix("@@ ")?;
    let end = header.find(" @@")?;
    let mut parts = header[..end].split_whitespace();
    let old = parse_hunk_range(parts.next()?, '-')?;
    let new = parse_hunk_range(parts.next()?, '+')?;
    Some(DiffHunk {
        old_start: old.0,
        old_lines: old.1,
        new_start: new.0,
        new_lines: new.1,
        lines: Vec::new(),
    })
}

fn parse_hunk_range(token: &str, prefix: char) -> Option<(u32, u32)> {
    let raw = token.strip_prefix(prefix)?;
    let mut parts = raw.splitn(2, ',');
    let start = parts.next()?.parse::<u32>().ok()?;
    let lines = parts
        .next()
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(1);
    Some((start, lines))
}

fn untracked_file_diff(root: &std::path::Path, rel: &str) -> Option<WorktreeFileDiff> {
    let path = safe_workspace_child(root, rel)?;
    if !path.is_file() {
        return None;
    }
    let bytes = std::fs::read(&path).ok()?;
    if bytes.iter().any(|b| *b == 0) {
        return Some(WorktreeFileDiff {
            path: rel.replace('\\', "/"),
            old_path: None,
            status: "??".into(),
            additions: 0,
            deletions: 0,
            binary: true,
            hunks: Vec::new(),
            eol_only: None,
            notice: None,
        });
    }
    let content = String::from_utf8(bytes).ok()?;
    let mut lines = text_lines(&content)
        .into_iter()
        .map(|line| format!("+{line}"))
        .collect::<Vec<_>>();
    let additions = lines.len() as u32;
    let hunks = if additions == 0 {
        Vec::new()
    } else {
        vec![DiffHunk {
            old_start: 0,
            old_lines: 0,
            new_start: 1,
            new_lines: additions,
            lines: std::mem::take(&mut lines),
        }]
    };
    Some(WorktreeFileDiff {
        path: rel.replace('\\', "/"),
        old_path: None,
        status: "??".into(),
        additions,
        deletions: 0,
        binary: false,
        hunks,
        eol_only: None,
        notice: None,
    })
}

fn safe_workspace_child(root: &std::path::Path, rel: &str) -> Option<std::path::PathBuf> {
    let rel_path = std::path::Path::new(rel);
    if rel_path.is_absolute() {
        return None;
    }
    for component in rel_path.components() {
        match component {
            std::path::Component::Normal(_) => {}
            _ => return None,
        }
    }
    Some(root.join(rel_path))
}

fn text_lines(content: &str) -> Vec<String> {
    if content.is_empty() {
        return Vec::new();
    }
    let mut lines = content.split('\n').collect::<Vec<_>>();
    if content.ends_with('\n') {
        let _ = lines.pop();
    }
    lines
        .into_iter()
        .map(|line| line.strip_suffix('\r').unwrap_or(line).to_string())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_patches_preserve_concurrent_and_unrelated_fields() {
        use serde_json::json;
        let path =
            std::env::temp_dir().join(format!("claudinal-settings-{}.json", uuid::Uuid::new_v4()));
        std::fs::write(&path, r#"{"env":{"KEEP":"untouched","OLD":"remove"},"modelSettings":{"opus":{"autoCompactWindow":"auto"}},"model":"opus"}"#).unwrap();
        std::thread::scope(|scope| {
            for patch in [
                json!({"env":{"OLD":null}}),
                json!({"modelSettings":{"opus":{"effortLevel":"high"}}}),
                json!({"language":"Chinese","model":null}),
                json!({"attribution":{"commit":"test"}}),
            ] {
                let path = &path;
                scope.spawn(move || {
                    patch_settings_file(path, patch.as_object().unwrap().clone()).unwrap();
                });
            }
        });
        assert_eq!(
            read_settings_object(&path).unwrap().unwrap(),
            json!({
                "env":{"KEEP":"untouched"}, "modelSettings":{"opus":{"autoCompactWindow":"auto","effortLevel":"high"}},
                "language":"Chinese","attribution":{"commit":"test"}
            })
        );
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn git_attribution_accepts_boolean_and_preserves_custom_metadata() {
        use serde_json::json;
        for value in [
            json!(false),
            json!(true),
            json!({"sessionUrl":false,"commit":"custom"}),
        ] {
            let mut settings = json!({"attribution": value});
            merge_settings(
                &mut settings,
                json!({"attribution":{"commit":"","pr":""}})
                    .as_object()
                    .unwrap()
                    .clone(),
            )
            .unwrap();
            assert_eq!(settings["attribution"]["pr"], "");
            merge_settings(
                &mut settings,
                json!({"attribution":{"commit":null,"pr":null}})
                    .as_object()
                    .unwrap()
                    .clone(),
            )
            .unwrap();
            if value.is_boolean() {
                assert_eq!(settings, json!({}));
            } else {
                assert_eq!(settings, json!({"attribution":{"sessionUrl":false}}));
            }
        }
    }

    #[test]
    fn settings_patches_never_replace_unreadable_or_invalid_config() {
        let path =
            std::env::temp_dir().join(format!("claudinal-settings-{}.json", uuid::Uuid::new_v4()));
        for bad in ["{", "[]", "null", r#"{"modelSettings":"invalid"}"#] {
            std::fs::write(&path, bad).unwrap();
            let patch = serde_json::json!({"modelSettings":{"opus":{"effortLevel":"low"}}});
            assert!(patch_settings_file(&path, patch.as_object().unwrap().clone()).is_err());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), bad);
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn claude_cli_proxy_env_accepts_only_proxy_keys() {
        let mut env = std::collections::HashMap::new();
        env.insert("HTTPS_PROXY".into(), "http://proxy.local:8080".into());
        env.insert("NO_PROXY".into(), "localhost,127.0.0.1".into());
        env.insert("https_proxy".into(), "http://proxy.local:8080".into());

        let validated = validate_claude_cli_proxy_env(Some(env)).expect("proxy env");

        assert_eq!(
            validated.get("HTTPS_PROXY").map(String::as_str),
            Some("http://proxy.local:8080")
        );
        assert_eq!(
            validated.get("NO_PROXY").map(String::as_str),
            Some("localhost,127.0.0.1")
        );
        assert_eq!(
            validated.get("https_proxy").map(String::as_str),
            Some("http://proxy.local:8080")
        );
    }

    #[test]
    fn claude_cli_proxy_env_rejects_non_proxy_keys() {
        let mut env = std::collections::HashMap::new();
        env.insert("ANTHROPIC_API_KEY".into(), "sk-secret".into());

        let err = validate_claude_cli_proxy_env(Some(env)).expect_err("rejected");

        assert!(err
            .to_string()
            .contains("不支持的 Claude CLI 代理环境变量：ANTHROPIC_API_KEY"));
    }

    #[test]
    fn claude_cli_proxy_env_rejects_empty_values() {
        let mut env = std::collections::HashMap::new();
        env.insert("HTTPS_PROXY".into(), "  ".into());

        let err = validate_claude_cli_proxy_env(Some(env)).expect_err("rejected");

        assert!(err
            .to_string()
            .contains("Claude CLI 代理环境变量 HTTPS_PROXY 不能为空"));
    }

    #[test]
    fn package_manager_whitelist_accepts_known_managers() {
        for name in ["winget", "WINGET", "Scoop", "brew", "npm", "pnpm", "yarn"] {
            validate_package_manager(name).expect("known manager");
        }
    }

    #[test]
    fn package_manager_whitelist_rejects_unknown_managers() {
        let err = validate_package_manager("apt").expect_err("rejected");
        assert!(err.to_string().contains("不支持的包管理器：apt"));
    }

    #[test]
    fn path_open_target_accepts_allowlisted_values_and_rejects_unknown_values() {
        assert_eq!(
            serde_json::to_value(PATH_OPEN_TARGET_ORDER).unwrap(),
            serde_json::json!([
                "vscode",
                "visual_studio",
                "antigravity",
                "github_desktop",
                "default_app",
                "file_explorer",
                "terminal",
                "git_bash",
                "wsl"
            ])
        );
        assert_eq!(
            serde_json::from_str::<PathOpenTarget>(r#""vscode""#).unwrap(),
            PathOpenTarget::Vscode
        );
        assert_eq!(
            serde_json::from_str::<PathOpenTarget>(r#""visual_studio""#).unwrap(),
            PathOpenTarget::VisualStudio
        );
        assert_eq!(
            serde_json::from_str::<PathOpenTarget>(r#""git_bash""#).unwrap(),
            PathOpenTarget::GitBash
        );
        assert!(serde_json::from_str::<PathOpenTarget>(r#""cmd.exe /C bad""#).is_err());
    }

    #[test]
    fn available_path_open_target_filter_preserves_order_and_hides_missing_apps() {
        let available = collect_available_path_open_targets(|target| {
            matches!(
                target,
                PathOpenTarget::VisualStudio | PathOpenTarget::DefaultApp | PathOpenTarget::Wsl
            )
        });
        assert_eq!(
            available,
            vec![
                PathOpenTarget::VisualStudio,
                PathOpenTarget::DefaultApp,
                PathOpenTarget::Wsl
            ]
        );
    }

    #[test]
    fn local_path_home_is_native_and_independent_of_workspace() {
        let home = std::env::temp_dir().join("claudinal-native-home");
        let cwd = std::env::temp_dir().join("claudinal-project");
        let cwd_text = cwd.display().to_string();
        assert_eq!(
            resolve_local_path_with_home("~/src/main.ts", Some(&cwd_text), Some(&home)).unwrap(),
            home.join("src/main.ts")
        );
        assert_eq!(
            resolve_local_path_with_home("main.ts", Some(&cwd_text), Some(&home)).unwrap(),
            cwd.join("main.ts")
        );
        assert!(resolve_local_path_with_home("~/main.ts", Some(&cwd_text), None).is_err());
        assert!(resolve_local_path_with_home("main.ts", None, Some(&home)).is_err());
        assert!(resolve_local_path_with_home("bad\0path", Some(&cwd_text), Some(&home)).is_err());
    }

    #[test]
    fn vscode_location_uses_separate_arguments_and_preserves_spaces_unicode() {
        let path = std::env::temp_dir().join("项目 设计稿 A.md");
        let args = vscode_path_arguments(&path, Some(42), Some(7)).unwrap();
        assert_eq!(
            args,
            vec![
                std::ffi::OsString::from("--goto"),
                std::ffi::OsString::from(format!("{}:42:7", path.display()))
            ]
        );
        assert_eq!(
            vscode_path_arguments(&path, Some(42), None).unwrap()[1],
            std::ffi::OsString::from(format!("{}:42:1", path.display()))
        );
        assert_eq!(
            vscode_path_arguments(&path, None, None).unwrap(),
            vec![path.as_os_str().to_os_string()]
        );
        assert_eq!(
            vscode_path_arguments(&std::env::temp_dir(), Some(42), Some(7)).unwrap(),
            vec![std::env::temp_dir().as_os_str().to_os_string()]
        );
        assert!(vscode_path_arguments(&path, None, Some(7)).is_err());
        assert!(vscode_path_arguments(&path, Some(0), None).is_err());
    }

    #[test]
    fn exact_filename_finds_deep_duplicates_without_changing_completion() {
        let root = std::env::temp_dir().join(format!("claudinal-files-{}", uuid::Uuid::new_v4()));
        let name = "RanchBookPanel.tsx";
        for dir in [
            "web/src/components/ranch",
            "legacy/ui",
            "node_modules/demo",
            ".git",
        ] {
            let path = root.join(dir);
            std::fs::create_dir_all(&path).unwrap();
            std::fs::write(path.join(name), "").unwrap();
            std::fs::write(path.join(format!("{name}.bak")), "").unwrap();
        }
        let cwd = root.to_str().unwrap();
        let found = project_files(cwd, name, true).unwrap();
        assert_eq!(
            found.iter().map(|f| &*f.rel).collect::<Vec<_>>(),
            [
                "legacy/ui/RanchBookPanel.tsx",
                "web/src/components/ranch/RanchBookPanel.tsx"
            ]
        );
        assert_eq!(project_files(cwd, name, false).unwrap().len(), 2);
        assert!(project_files(cwd, "../RanchBookPanel.tsx", true)
            .unwrap()
            .is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn path_exists_details_preserve_boolean_contract_and_distinguish_directory() {
        let directory = std::env::temp_dir();
        let path = directory.display().to_string();
        assert_eq!(
            path_exists(path.clone(), None).await.unwrap(),
            serde_json::json!(true)
        );
        let details = path_exists(path.clone(), Some(true)).await.unwrap();
        assert_eq!(details["path"], path);
        assert_eq!(details["kind"], "directory");
        let missing = directory.join(format!("claudinal-deleted-{}", uuid::Uuid::new_v4()));
        let missing = path_exists(missing.display().to_string(), Some(true))
            .await
            .unwrap();
        assert_eq!(missing["exists"], false);
        assert_eq!(missing["kind"], "missing");
    }

    #[test]
    fn github_desktop_protocol_path_is_percent_encoded() {
        assert_eq!(
            percent_encode_uri_component(r"C:\repo name\开发"),
            "C%3A%5Crepo%20name%5C%E5%BC%80%E5%8F%91"
        );
    }

    #[test]
    fn text_file_reader_enforces_file_utf8_and_size_boundaries() {
        let root =
            std::env::temp_dir().join(format!("claudinal-text-file-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let text_path = root.join("text.txt");
        let binary_path = root.join("binary.dat");
        std::fs::write(&text_path, "four").unwrap();
        std::fs::write(&binary_path, [0xff, 0xfe]).unwrap();

        assert_eq!(read_text_file_with_limit(&text_path, 4).unwrap(), "four");
        assert!(read_text_file_with_limit(&text_path, 3)
            .expect_err("oversized")
            .to_string()
            .contains("file is too large"));
        assert!(read_text_file_with_limit(&binary_path, 4)
            .expect_err("invalid utf8")
            .to_string()
            .contains("not valid UTF-8"));
        assert!(read_text_file_with_limit(&root, 4)
            .expect_err("directory")
            .to_string()
            .contains("not a file"));

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn package_manager_arg_validator_allows_safe_tokens() {
        for arg in [
            "upgrade",
            "Anthropic.ClaudeCode",
            "@anthropic-ai/claude-code@latest",
            "--include=optional",
            "claude-code",
            "anthropic/tap/claude-code",
        ] {
            validate_package_manager_arg(arg).expect("safe arg");
        }
    }

    #[test]
    fn package_manager_arg_validator_rejects_shell_metacharacters() {
        for arg in [
            "; rm -rf /",
            "claude && bad",
            "$(whoami)",
            "claude `id`",
            "claude code|tee",
            "claude code\nls",
            "claude\\code",
            "",
        ] {
            assert!(
                validate_package_manager_arg(arg).is_err(),
                "expected rejection: {arg}"
            );
        }
    }

    #[test]
    fn masked_proxy_url_hides_credentials() {
        assert_eq!(
            masked_proxy_url("http://user:pass@proxy.local:8080"),
            "http://***@proxy.local:8080"
        );
        assert_eq!(
            masked_proxy_url("http://proxy.local:8080"),
            "http://proxy.local:8080"
        );
    }

    #[test]
    fn npm_proxy_env_inherits_session_proxy_settings() {
        let mut env = std::collections::HashMap::new();
        env.insert("HTTPS_PROXY".into(), "http://proxy.local:8080".into());
        env.insert("NO_PROXY".into(), "localhost,127.0.0.1".into());

        add_npm_proxy_env(&mut env);

        assert_eq!(
            env.get("npm_config_proxy").map(String::as_str),
            Some("http://proxy.local:8080")
        );
        assert_eq!(
            env.get("npm_config_https_proxy").map(String::as_str),
            Some("http://proxy.local:8080")
        );
        assert_eq!(
            env.get("npm_config_noproxy").map(String::as_str),
            Some("localhost,127.0.0.1")
        );
        assert_eq!(
            env.get("npm_config_optional").map(String::as_str),
            Some("true")
        );
        assert_eq!(
            env.get("npm_config_include").map(String::as_str),
            Some("optional")
        );
    }

    #[test]
    fn claude_cli_unavailable_info_keeps_path_and_error_for_reinstall() {
        let info = claude_cli_unavailable_info(
            Some(std::path::Path::new(r"C:\Program Files\nodejs\claude.cmd")),
            Some("读取 Claude CLI 版本失败：exit 1".into()),
        );

        assert!(!info.installed);
        assert_eq!(
            info.path.as_deref(),
            Some(r"C:\Program Files\nodejs\claude.cmd")
        );
        assert_eq!(
            info.version_error.as_deref(),
            Some("读取 Claude CLI 版本失败：exit 1")
        );
        assert_eq!(info.install_command, claude_install_command_display());
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn claude_cmd_shim_runs_through_cmd_shell() {
        let invocation = claude_command_invocation(
            std::path::Path::new(r"C:\Users\tester\AppData\Roaming\npm\claude.cmd"),
            &["--version"],
        );

        assert_eq!(invocation.program, "cmd.exe");
        assert_eq!(invocation.args, vec!["/D".to_string(), "/C".to_string()]);
        assert_eq!(
            invocation.raw_arg.as_deref(),
            Some(
                r#"chcp 65001 >nul && call "C:\Users\tester\AppData\Roaming\npm\claude.cmd" --version"#
            )
        );
    }

    #[test]
    fn runtime_claude_settings_contains_only_cli_env_overrides() {
        let mut env = std::collections::HashMap::new();
        env.insert("ANTHROPIC_BASE_URL".into(), "http://127.0.0.1:1234".into());
        env.insert("ANTHROPIC_AUTH_TOKEN".into(), "claudinal-proxy".into());
        env.insert("CLAUDINAL_PROXY_API_KEY".into(), "sk-secret".into());
        env.insert("HTTP_PROXY".into(), "http://proxy.local:8080".into());
        env.insert("ANTHROPIC_MODEL".into(), "provider-main".into());
        env.insert(
            "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC".into(),
            "1".into(),
        );
        env.insert("DISABLE_TELEMETRY".into(), "1".into());
        env.insert("ENABLE_TOOL_SEARCH".into(), "true".into());
        env.insert("CLAUDE_CODE_EFFORT_LEVEL".into(), "max".into());
        env.insert("CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS".into(), "1".into());

        let raw = runtime_claude_settings_json(&env, None)
            .expect("settings json")
            .expect("settings present");
        let value: Value = serde_json::from_str(&raw).expect("valid json");
        let env = value
            .get("env")
            .and_then(Value::as_object)
            .expect("env object");

        assert_eq!(
            env.get("ANTHROPIC_BASE_URL").and_then(Value::as_str),
            Some("http://127.0.0.1:1234")
        );
        assert_eq!(
            env.get("ANTHROPIC_AUTH_TOKEN").and_then(Value::as_str),
            Some("claudinal-proxy")
        );
        assert_eq!(
            env.get("ANTHROPIC_MODEL").and_then(Value::as_str),
            Some("provider-main")
        );
        assert_eq!(
            env.get("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC")
                .and_then(Value::as_str),
            Some("1")
        );
        assert_eq!(
            env.get("DISABLE_TELEMETRY").and_then(Value::as_str),
            Some("1")
        );
        assert_eq!(
            env.get("ENABLE_TOOL_SEARCH").and_then(Value::as_str),
            Some("true")
        );
        assert_eq!(
            env.get("CLAUDE_CODE_EFFORT_LEVEL").and_then(Value::as_str),
            Some("max")
        );
        assert_eq!(
            env.get("CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS")
                .and_then(Value::as_str),
            Some("1")
        );
        assert!(env.get("CLAUDINAL_PROXY_API_KEY").is_none());
        assert!(env.get("HTTP_PROXY").is_none());
    }

    #[test]
    fn runtime_claude_settings_skips_empty_env_values() {
        let mut env = std::collections::HashMap::new();
        env.insert("ANTHROPIC_BASE_URL".into(), "   ".into());

        let raw = runtime_claude_settings_json(&env, None).expect("settings json");
        assert!(raw.is_none());
    }

    #[test]
    fn runtime_claude_settings_merges_extra_runtime_settings() {
        let mut env = std::collections::HashMap::new();
        env.insert("ANTHROPIC_MODEL".into(), "provider-main".into());
        let extra = serde_json::json!({
            "model": "opus[1m]",
            "alwaysThinkingEnabled": true,
            "env": {
                "EXTRA_FLAG": "1"
            }
        });

        let raw = runtime_claude_settings_json(&env, Some(extra))
            .expect("settings json")
            .expect("settings present");
        let value: Value = serde_json::from_str(&raw).expect("valid json");

        assert_eq!(value["model"], "opus[1m]");
        assert_eq!(value["alwaysThinkingEnabled"], true);
        assert_eq!(value["env"]["EXTRA_FLAG"], "1");
        assert_eq!(value["env"]["ANTHROPIC_MODEL"], "provider-main");
    }

    #[test]
    fn runtime_claude_settings_rejects_managed_env_keys() {
        let mut env = std::collections::HashMap::new();
        env.insert("ANTHROPIC_MODEL".into(), "provider-main".into());
        let extra = serde_json::json!({
            "env": {
                "ANTHROPIC_MODEL": "manual"
            }
        });

        let err = runtime_claude_settings_json(&env, Some(extra)).expect_err("managed key");
        assert!(err
            .to_string()
            .contains("运行时 settings.env.ANTHROPIC_MODEL 由 Claudinal 管理"));

        let extra = serde_json::json!({
            "env": {
                "CLAUDE_CODE_ATTRIBUTION_HEADER": "0"
            }
        });
        let err = runtime_claude_settings_json(&env, Some(extra)).expect_err("managed key");
        assert!(err
            .to_string()
            .contains("运行时 settings.env.CLAUDE_CODE_ATTRIBUTION_HEADER 由 Claudinal 管理"));

        let extra = serde_json::json!({
            "env": {
                "ENABLE_TOOL_SEARCH": "true"
            }
        });
        let err = runtime_claude_settings_json(&env, Some(extra)).expect_err("managed key");
        assert!(err
            .to_string()
            .contains("运行时 settings.env.ENABLE_TOOL_SEARCH 由 Claudinal 管理"));
    }

    #[test]
    fn runtime_claude_settings_omits_ultracode_when_disabled() {
        // 未选 ultracode 时不应出现 ultracode 顶级键。
        let mut env = std::collections::HashMap::new();
        env.insert("ANTHROPIC_MODEL".into(), "provider-main".into());
        let raw = runtime_claude_settings_json(&env, None)
            .expect("settings json")
            .expect("settings present");
        let value: Value = serde_json::from_str(&raw).expect("valid json");
        assert!(value.get("ultracode").is_none());
    }

    #[test]
    fn runtime_claude_settings_allows_manual_ultracode_when_switch_off() {
        // 开关关闭时不接管 ultracode 顶级键：用户手写值原样透传（不报错、不覆盖）。
        let env = std::collections::HashMap::new();
        let extra = serde_json::json!({ "ultracode": false });
        let raw = runtime_claude_settings_json(&env, Some(extra))
            .expect("settings json")
            .expect("settings present");
        let value: Value = serde_json::from_str(&raw).expect("valid json");
        assert_eq!(value["ultracode"], false);
    }

    #[test]
    fn parse_cch_seed_accepts_hex_and_decimal() {
        assert_eq!(
            parse_cch_seed("0x6E52736AC806831E").unwrap(),
            0x6e52_736a_c806_831e
        );
        assert_eq!(parse_cch_seed("42").unwrap(), 42);
    }

    #[test]
    fn parse_cch_seed_rejects_invalid_values() {
        assert!(parse_cch_seed("").is_err());
        assert!(parse_cch_seed("0x10000000000000000").is_err());
        assert!(parse_cch_seed("not-a-seed").is_err());
    }

    #[test]
    fn take_proxy_config_parses_context_1m_models() {
        let mut env = std::collections::HashMap::new();
        env.insert(
            "CLAUDINAL_PROXY_TARGET_URL".to_string(),
            "https://api.example.com".to_string(),
        );
        env.insert(
            "CLAUDINAL_PROXY_CONTEXT_1M_MODELS".to_string(),
            r#"[" provider-sonnet ", "", "claude-fable-5"]"#.to_string(),
        );

        let config = take_proxy_config(&mut env, None)
            .expect("proxy config")
            .expect("config present");

        assert_eq!(
            config.context_1m_models,
            vec!["provider-sonnet".to_string(), "claude-fable-5".to_string()]
        );
        assert!(!env.contains_key("CLAUDINAL_PROXY_CONTEXT_1M_MODELS"));
    }

    #[test]
    fn take_proxy_config_defaults_context_1m_models_to_empty() {
        let mut env = std::collections::HashMap::new();
        env.insert(
            "CLAUDINAL_PROXY_TARGET_URL".to_string(),
            "https://api.example.com".to_string(),
        );

        let config = take_proxy_config(&mut env, None)
            .expect("proxy config")
            .expect("config present");

        assert!(config.context_1m_models.is_empty());
    }

    #[test]
    fn parse_git_patch_extracts_file_hunks() {
        let raw = "\
diff --git a/src/main.rs b/src/main.rs
index 1111111..2222222 100644
--- a/src/main.rs
+++ b/src/main.rs
@@ -1,3 +1,4 @@
 fn main() {
-    println!(\"old\");
+    println!(\"new\");
+    println!(\"extra\");
 }
";

        let files = parse_git_patch(raw);
        assert_eq!(files.len(), 1);
        let file = &files[0];
        assert_eq!(file.path, "src/main.rs");
        assert_eq!(file.additions, 2);
        assert_eq!(file.deletions, 1);
        assert_eq!(file.hunks.len(), 1);
        assert_eq!(file.hunks[0].old_start, 1);
        assert_eq!(file.hunks[0].new_start, 1);
        assert_eq!(file.hunks[0].lines.len(), 5);
    }

    #[test]
    fn parse_git_status_z_keeps_rename_source() {
        let raw = "R  new name.rs\0old name.rs\0?? notes.txt\0";
        let entries = parse_git_status_z(raw);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].status, "R");
        assert_eq!(entries[0].path, "new name.rs");
        assert_eq!(entries[0].old_path.as_deref(), Some("old name.rs"));
        assert_eq!(entries[1].status, "??");
        assert_eq!(entries[1].path, "notes.txt");
    }

    #[test]
    fn cleanup_review_snapshots_respects_max_age() {
        let root =
            std::env::temp_dir().join(format!("claudinal-review-gc-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("snapshot-a").join("files")).unwrap();
        std::fs::write(root.join("snapshot-a").join("manifest.json"), "{}").unwrap();
        std::fs::write(root.join("not-a-dir.txt"), "x").unwrap();

        // 刚创建的目录在 1 小时阈值内：不回收
        assert_eq!(
            cleanup_review_snapshots_in(&root, std::time::Duration::from_secs(3600)),
            0
        );
        assert!(root.join("snapshot-a").is_dir());

        // 阈值为 0：一律视为过期；普通文件不受影响
        assert_eq!(
            cleanup_review_snapshots_in(&root, std::time::Duration::ZERO),
            1
        );
        assert!(!root.join("snapshot-a").exists());
        assert!(root.join("not-a-dir.txt").is_file());

        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn cleanup_review_snapshots_tolerates_missing_root() {
        let root = std::env::temp_dir().join(format!(
            "claudinal-review-gc-missing-{}",
            uuid::Uuid::new_v4()
        ));
        assert_eq!(
            cleanup_review_snapshots_in(&root, std::time::Duration::ZERO),
            0
        );
    }

    #[test]
    fn review_snapshot_classifies_non_git_local_changes() {
        let before = vec![ReviewSnapshotFile {
            path: "src/a.txt".into(),
            size: 3,
            modified_ms: 1,
            hash: 1,
            binary: false,
            baseline_path: Some("files/0.txt".into()),
        }];
        let mut after = std::collections::HashMap::new();
        after.insert(
            "src/a.txt".into(),
            ReviewCurrentFile {
                size: 4,
                hash: 2,
                binary: false,
                content: Some("new\n".into()),
            },
        );
        after.insert(
            "src/b.txt".into(),
            ReviewCurrentFile {
                size: 1,
                hash: 3,
                binary: false,
                content: Some("b".into()),
            },
        );

        let changes = classify_review_snapshot_changes(before, after);
        assert_eq!(changes.len(), 2);
        assert_eq!(changes[0].path, "src/a.txt");
        assert_eq!(changes[0].status, "M");
        assert_eq!(changes[1].path, "src/b.txt");
        assert_eq!(changes[1].status, "A");
    }

    #[test]
    fn git_no_index_diff_generates_patch_when_git_exists() {
        if which::which("git").is_err() {
            return;
        }
        let dir =
            std::env::temp_dir().join(format!("claudinal-no-index-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let old_path = dir.join("old.txt");
        let new_path = dir.join("new.txt");
        std::fs::write(&old_path, "old\n").unwrap();
        std::fs::write(&new_path, "new\n").unwrap();

        let patch = command_git_no_index_diff(&old_path, &new_path).unwrap();
        let files = parse_git_patch(&patch);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].additions, 1);
        assert_eq!(files[0].deletions, 1);
    }

    #[test]
    fn line_ending_only_change_detects_eol_direction() {
        assert_eq!(
            line_ending_only_change(b"a\r\nb\r\n", b"a\nb\n"),
            Some("CRLF → LF")
        );
        assert_eq!(
            line_ending_only_change(b"a\nb\n", b"a\r\nb\r\n"),
            Some("LF → CRLF")
        );
        assert_eq!(
            line_ending_only_change(b"a\r\nb\n", b"a\nb\r\n"),
            Some("混合")
        );
        assert_eq!(
            line_ending_only_change(b"a\r\nb", b"a\nb"),
            Some("CRLF → LF")
        );
        // 相同字节、内容变化、裸 CR 都不算行尾符变化
        assert_eq!(line_ending_only_change(b"a\nb\n", b"a\nb\n"), None);
        assert_eq!(line_ending_only_change(b"a\r\nb\r\n", b"a\nc\n"), None);
        assert_eq!(line_ending_only_change(b"a\r", b"a"), None);
        assert_eq!(line_ending_only_change(b"", b""), None);
    }

    #[test]
    fn review_snapshot_diff_reports_eol_only_without_hunks() {
        let dir =
            std::env::temp_dir().join(format!("claudinal-eol-only-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("files")).unwrap();
        std::fs::write(dir.join("files").join("a.txt"), "one\r\ntwo\r\n").unwrap();
        let change = ReviewSnapshotChange {
            path: "a.txt".into(),
            status: "M".into(),
            before: Some(ReviewSnapshotFile {
                path: "a.txt".into(),
                size: 10,
                modified_ms: 1,
                hash: 1,
                binary: false,
                baseline_path: Some("files/a.txt".into()),
            }),
            after: Some(ReviewCurrentFile {
                size: 8,
                hash: 2,
                binary: false,
                content: Some("one\ntwo\n".into()),
            }),
        };
        let control = ReviewControl::new(
            std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            std::time::Duration::from_secs(3),
        );
        let files = review_snapshot_changes_to_diff(&dir, &[change], &control).files;
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].eol_only.as_deref(), Some("CRLF → LF"));
        assert!(files[0].hunks.is_empty());
        assert_eq!(files[0].additions, 0);
        assert_eq!(files[0].deletions, 0);
    }

    #[test]
    fn review_snapshot_diff_preserves_completed_hunks_when_a_baseline_is_missing() {
        let dir = std::env::temp_dir().join(format!(
            "claudinal-frozen-diff-test-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let baseline = |path: &str| ReviewSnapshotFile {
            path: path.into(),
            size: 4,
            modified_ms: 0,
            hash: 1,
            binary: false,
            baseline_path: Some(path.into()),
        };
        let current = |text: &str| ReviewCurrentFile {
            size: text.len() as u64,
            hash: 2,
            binary: false,
            content: Some(text.into()),
        };
        std::fs::write(dir.join("modify.txt"), b"old\n").unwrap();
        std::fs::write(dir.join("delete.txt"), b"gone\n").unwrap();
        let changes = vec![
            ReviewSnapshotChange {
                path: "modify.txt".into(),
                status: "M".into(),
                before: Some(baseline("modify.txt")),
                after: Some(current("new\n")),
            },
            ReviewSnapshotChange {
                path: "missing.txt".into(),
                status: "M".into(),
                before: Some(baseline("missing.txt")),
                after: Some(current("new\n")),
            },
            ReviewSnapshotChange {
                path: "add.txt".into(),
                status: "A".into(),
                before: None,
                after: Some(current("added")),
            },
            ReviewSnapshotChange {
                path: "delete.txt".into(),
                status: "D".into(),
                before: Some(baseline("delete.txt")),
                after: None,
            },
        ];
        let control = ReviewControl::new(
            std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            std::time::Duration::from_secs(10),
        );
        let ReviewDiffFiles {
            files,
            patch_error: error,
            patch_notice,
        } = review_snapshot_changes_to_diff(&dir, &changes, &control);
        let baseline_bytes = std::fs::read(dir.join("modify.txt")).unwrap();
        let entries = std::fs::read_dir(&dir).unwrap().count();
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(baseline_bytes, b"old\n");
        assert_eq!(entries, 2, "diff must not write temporary copies");
        assert_eq!(files.len(), changes.len());
        assert_eq!(files[0].hunks[0].lines, ["-old", "+new"]);
        assert!(
            files[1].hunks.is_empty(),
            "missing baseline must not become an invented replacement"
        );
        assert_eq!((files[2].additions, files[2].deletions), (1, 0));
        assert_eq!((files[3].additions, files[3].deletions), (0, 1));
        assert!(error.unwrap().contains("missing.txt"));
        assert!(patch_notice.is_none());
        assert!(files.iter().all(|file| file.notice.is_none()));
    }

    #[test]
    fn review_snapshot_diff_reports_time_and_output_limits_separately() {
        let added = |path: &str, lines: usize| ReviewSnapshotChange {
            path: path.into(),
            status: "A".into(),
            before: None,
            after: Some(ReviewCurrentFile {
                size: (lines * 2) as u64,
                hash: 2,
                binary: false,
                content: Some("x\n".repeat(lines)),
            }),
        };
        let changes = vec![added("dense.txt", 60_000), added("later.txt", 3)];
        let control = |duration| {
            ReviewControl::new(
                std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
                duration,
            )
        };
        // Added files need no baseline directory at all.
        let path = std::path::Path::new("unused-review-baseline");
        let result = review_snapshot_changes_to_diff(
            path,
            &changes,
            &control(std::time::Duration::from_secs(10)),
        );
        let files = &result.files;
        assert_eq!(files[0].additions, 60_000);
        assert_eq!(files[0].hunks[0].new_lines, 50_000);
        assert_eq!(
            files[0].notice,
            Some(FileDiffNotice::Truncated {
                shown_lines: 50_000
            })
        );
        assert!(files[1].notice.is_none());
        assert!(result.patch_error.is_none());
        assert_eq!(
            result.patch_notice.as_deref(),
            Some("审查 diff 达到输出预算：dense.txt 仅显示前 50000 行")
        );
        let value = serde_json::to_value(&files[0]).unwrap();
        assert_eq!(
            value["notice"],
            serde_json::json!({"kind": "truncated", "shownLines": 50_000})
        );
        assert!(serde_json::to_value(&files[1])
            .unwrap()
            .get("notice")
            .is_none());

        let result =
            review_snapshot_changes_to_diff(path, &changes, &control(std::time::Duration::ZERO));
        assert_eq!(result.files.len(), 2);
        for file in &result.files {
            assert!(file.hunks.is_empty(), "{}", file.path);
            assert_eq!((file.additions, file.deletions), (0, 0), "{}", file.path);
            assert_eq!(file.notice, Some(FileDiffNotice::TimedOut), "{}", file.path);
        }
        assert!(result.patch_error.is_none());
        assert_eq!(
            result.patch_notice.as_deref(),
            Some("审查 diff 超出时间预算：2 个文件未生成 diff，已保留文件列表")
        );
        assert_eq!(
            serde_json::to_value(&result.files[0]).unwrap()["notice"],
            serde_json::json!({"kind": "timed_out"})
        );
    }

    #[test]
    fn review_budget_notice_names_the_first_truncated_file_and_counts_the_rest() {
        let file = |path: &str, notice| WorktreeFileDiff {
            path: path.into(),
            old_path: None,
            status: "M".into(),
            additions: 1,
            deletions: 0,
            binary: false,
            hunks: Vec::new(),
            eol_only: None,
            notice,
        };
        let files = [
            file("a.rs", None),
            file("b.rs", Some(FileDiffNotice::Truncated { shown_lines: 12 })),
            file("c.rs", Some(FileDiffNotice::Truncated { shown_lines: 0 })),
            file("d.rs", Some(FileDiffNotice::TimedOut)),
        ];
        assert_eq!(
            review_budget_notice(&files).as_deref(),
            Some("审查 diff 达到输出预算：b.rs 仅显示前 12 行，另有 1 个文件未完整显示；审查 diff 超出时间预算：1 个文件未生成 diff，已保留文件列表")
        );
        assert!(review_budget_notice(&files[..1]).is_none());
    }

    #[test]
    fn parse_git_worktree_porcelain_reads_branch_and_detached_entries() {
        let raw = "\
worktree F:/project/claudecli
HEAD c5d0f681ac1930a867a6ba3549551ebe0c91e980
branch refs/heads/main

worktree C:/Users/me/.codex/worktrees/34b8/claudecli
HEAD 49ec5009538b3e8f5a9f39e046f1f0c0aaedfeb7
branch refs/heads/codex/review-fixes-deps

worktree C:/Users/me/.gemini/worktrees/45b8/claudecli
HEAD a6d190fcb36d0933bc0737b6d516352eb9461cea
detached
prunable gitdir file points to non-existent location
";
        let entries = parse_git_worktree_porcelain(raw, "F:/project/claudecli");

        assert_eq!(entries.len(), 3);
        assert!(entries[0].current);
        assert_eq!(entries[0].branch.as_deref(), Some("main"));
        assert_eq!(
            entries[1].branch.as_deref(),
            Some("codex/review-fixes-deps")
        );
        assert!(entries[2].detached);
        assert_eq!(
            entries[2].prunable.as_deref(),
            Some("gitdir file points to non-existent location")
        );
    }

    #[test]
    fn provider_models_urls_builds_anthropic_path_candidates() {
        let urls = provider_models_urls("https://api.example.com/anthropic", "anthropic", false)
            .expect("models url");
        assert_eq!(
            urls,
            vec![
                "https://api.example.com/anthropic/models".to_string(),
                "https://api.example.com/v1/models".to_string(),
                "https://api.example.com/anthropic/v1/models".to_string()
            ]
        );
    }

    #[test]
    fn provider_models_urls_builds_official_anthropic_models_endpoint() {
        let urls = provider_models_urls("https://api.example.com", "anthropic", false)
            .expect("models url");
        assert_eq!(urls, vec!["https://api.example.com/v1/models".to_string()]);
    }

    #[test]
    fn provider_models_urls_strips_full_messages_endpoint() {
        let urls = provider_models_urls(
            "https://api.example.com/anthropic/v1/messages",
            "anthropic",
            true,
        )
        .expect("models url");
        assert_eq!(
            urls,
            vec!["https://api.example.com/anthropic/v1/models".to_string()]
        );
    }

    #[test]
    fn extract_provider_models_reads_anthropic_models_response() {
        let body = serde_json::json!({
            "data": [
                {
                    "created_at": "2026-03-18T02:00:00Z",
                    "display_name": "MiniMax-M2.7",
                    "id": "MiniMax-M2.7",
                    "type": "model"
                },
                {
                    "created_at": "2026-02-13T02:00:00Z",
                    "display_name": "MiniMax-M2.5",
                    "id": "MiniMax-M2.5",
                    "type": "model"
                }
            ],
            "first_id": "MiniMax-M2.7",
            "has_more": false,
            "last_id": "MiniMax-M2.5"
        });

        assert_eq!(
            extract_provider_models(&body),
            vec!["MiniMax-M2.7".to_string(), "MiniMax-M2.5".to_string()]
        );
    }

    #[test]
    fn extract_provider_models_reads_openai_models_response() {
        let body = serde_json::json!({
            "object": "list",
            "data": [
                { "id": "gpt-5.1", "object": "model" },
                { "id": "gpt-5.1", "object": "model" },
                { "id": "gpt-5.1-mini", "object": "model" }
            ]
        });

        assert_eq!(
            extract_provider_models(&body),
            vec!["gpt-5.1".to_string(), "gpt-5.1-mini".to_string()]
        );
    }

    #[test]
    fn merge_mcp_config_overrides_global_servers_with_project_entries() {
        let global = serde_json::json!({
            "mcpServers": {
                "shared": { "command": "global-shared" },
                "global-only": { "command": "global" }
            }
        });
        let project = serde_json::json!({
            "mcpServers": {
                "shared": { "command": "project-shared" },
                "project-only": { "command": "project" }
            }
        });

        let mut merged: Option<Value> = None;
        merge_mcp_config(&mut merged, global);
        merge_mcp_config(&mut merged, project);

        let servers = merged
            .as_ref()
            .and_then(|v| v.get("mcpServers"))
            .and_then(|v| v.as_object())
            .expect("merged mcpServers should be an object");
        assert_eq!(
            servers
                .get("shared")
                .and_then(|v| v.get("command"))
                .and_then(Value::as_str),
            Some("project-shared")
        );
        assert!(servers.contains_key("global-only"));
        assert!(servers.contains_key("project-only"));
        assert_eq!(servers.len(), 3);
    }

    #[test]
    fn merge_mcp_config_keeps_top_level_keys_and_replaces_disabled_entries() {
        let mut merged: Option<Value> = None;
        // 第一份配置带额外顶层 key（如 mcpRequiresApproval），merge 时保留
        merge_mcp_config(
            &mut merged,
            serde_json::json!({
                "mcpRequiresApproval": true,
                "mcpServers": {
                    "fs": { "command": "fs", "disabled": true }
                }
            }),
        );
        // 第二份重新 enable fs server
        merge_mcp_config(
            &mut merged,
            serde_json::json!({
                "mcpServers": {
                    "fs": { "command": "fs", "disabled": false }
                }
            }),
        );

        let value = merged.expect("merged value");
        assert_eq!(value.get("mcpRequiresApproval"), Some(&Value::Bool(true)));
        let fs = value
            .pointer("/mcpServers/fs")
            .expect("fs server should remain");
        assert_eq!(fs.get("disabled"), Some(&Value::Bool(false)));
    }

    #[test]
    fn merge_mcp_config_ignores_non_object_sources() {
        let mut merged: Option<Value> = None;
        merge_mcp_config(&mut merged, Value::Array(vec![Value::Bool(true)]));
        // 非 object 输入不应破坏 target，target 应该被初始化为空 object
        let value = merged.expect("merged should be initialized");
        assert!(value.is_object());
        assert!(value.as_object().unwrap().is_empty());
    }

    #[test]
    fn runtime_mcp_config_strips_disabled_servers() {
        let config = serde_json::json!({
            "mcpServers": {
                "alpha": { "command": "alpha" },
                "beta":  { "command": "beta", "disabled": true },
                "gamma": { "command": "gamma", "disabled": false }
            }
        });
        let runtime = runtime_mcp_config(config).expect("runtime config");
        let servers = runtime
            .get("mcpServers")
            .and_then(Value::as_object)
            .expect("mcpServers");
        assert_eq!(servers.len(), 2);
        assert!(servers.contains_key("alpha"));
        assert!(servers.contains_key("gamma"));
        assert!(!servers.contains_key("beta"));
    }

    #[test]
    fn runtime_mcp_config_returns_none_when_all_servers_disabled() {
        let config = serde_json::json!({
            "mcpServers": {
                "alpha": { "command": "alpha", "disabled": true }
            }
        });
        assert!(runtime_mcp_config(config).is_none());
    }

    #[test]
    fn runtime_mcp_config_returns_none_when_mcp_servers_missing() {
        let config = serde_json::json!({ "other": "value" });
        assert!(runtime_mcp_config(config).is_none());
    }

    #[test]
    fn mcp_config_from_value_extracts_only_mcp_servers_subtree() {
        let raw = serde_json::json!({
            "mcpServers": { "fs": { "command": "fs" } },
            "ignored": "field"
        });
        let extracted = mcp_config_from_value(&raw).expect("should extract");
        let obj = extracted.as_object().expect("object");
        assert_eq!(obj.len(), 1);
        assert!(obj.contains_key("mcpServers"));
        assert!(extracted.pointer("/mcpServers/fs").is_some());
    }

    #[test]
    fn mcp_config_from_value_returns_none_when_servers_field_missing_or_invalid() {
        assert!(mcp_config_from_value(&serde_json::json!({})).is_none());
        assert!(
            mcp_config_from_value(&serde_json::json!({ "mcpServers": "not an object" })).is_none()
        );
    }

    #[test]
    fn mcp_project_config_from_claude_json_matches_normalized_paths() {
        let claude_json = serde_json::json!({
            "projects": {
                "F:/project/claudecli": {
                    "mcpServers": { "fs": { "command": "fs" } }
                }
            }
        });
        // 路径用 Windows 反斜杠传入，归一化后能命中 forward-slash key
        let cfg = mcp_project_config_from_claude_json(&claude_json, "F:\\project\\claudecli")
            .expect("project config");
        assert!(cfg.pointer("/mcpServers/fs").is_some());
    }

    #[test]
    fn mcp_project_config_from_claude_json_falls_back_to_case_insensitive_match() {
        let claude_json = serde_json::json!({
            "projects": {
                "f:/Project/claudecli": {
                    "mcpServers": { "fs": { "command": "fs" } }
                }
            }
        });
        // 直查 key 不匹配（大小写不同），但 normalize 后应能匹配
        let cfg = mcp_project_config_from_claude_json(&claude_json, "F:/project/claudecli/")
            .expect("case-insensitive match");
        assert!(cfg.pointer("/mcpServers/fs").is_some());
    }

    #[test]
    fn mcp_project_config_from_claude_json_returns_none_when_missing() {
        let claude_json = serde_json::json!({
            "projects": {
                "F:/other/path": { "mcpServers": {} }
            }
        });
        assert!(
            mcp_project_config_from_claude_json(&claude_json, "F:/project/claudecli").is_none()
        );
    }

    #[test]
    fn normalize_claude_project_key_unifies_separators_and_trailing_slash() {
        assert_eq!(
            normalize_claude_project_key("F:\\project\\claudecli\\"),
            "F:/project/claudecli"
        );
        assert_eq!(
            normalize_claude_project_key("/Users/me/repo"),
            "/Users/me/repo"
        );
        assert_eq!(
            normalize_claude_project_key(r"\\?\F:\project\claudecli\"),
            "F:/project/claudecli"
        );
        assert_eq!(
            normalize_claude_project_key(r"\\?\UNC\server\share\repo\"),
            "//server/share/repo"
        );
    }

    #[test]
    fn claude_project_key_for_write_reuses_existing_key_variant() {
        let claude_json = serde_json::json!({
            "projects": {
                "F:\\project\\claudecli": { "mcpServers": {} }
            }
        });
        // 已有 key 用反斜杠形式存在，写入时应该复用同一个 key（避免重复 entry）
        assert_eq!(
            claude_project_key_for_write(&claude_json, "F:/project/claudecli"),
            "F:\\project\\claudecli"
        );
    }

    #[test]
    fn claude_project_key_for_write_creates_normalized_key_when_absent() {
        let claude_json = serde_json::json!({ "projects": {} });
        assert_eq!(
            claude_project_key_for_write(&claude_json, "F:\\project\\claudecli\\"),
            "F:/project/claudecli"
        );
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn claude_workspace_project_key_preserves_the_launch_drive_case() {
        let root = workspace_trust_test_dir("drive-case");
        let raw = root.display().to_string();
        let lower_drive = format!("{}{}", raw[..1].to_ascii_lowercase(), &raw[1..]);

        let key = claude_workspace_project_key(&lower_drive).unwrap();

        assert!(key.starts_with(&raw[..1].to_ascii_lowercase()));
        std::fs::remove_dir_all(root).ok();
    }

    fn workspace_trust_test_dir(label: &str) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!(
            "claudinal-workspace-trust-{label}-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(root.join(".claude")).unwrap();
        root
    }

    fn project_key_variant(project_key: &str) -> String {
        let variant = project_key.replace('/', "\\");
        if variant != project_key {
            variant
        } else {
            format!("{project_key}/")
        }
    }

    #[test]
    fn claude_workspace_trust_info_counts_allow_rules_and_requires_exact_key() {
        let root = workspace_trust_test_dir("info");
        std::fs::write(
            root.join(".claude/settings.json"),
            r#"{"permissions":{"allow":["Read","Edit"]}}"#,
        )
        .unwrap();
        std::fs::write(
            root.join(".claude/settings.local.json"),
            r#"{"permissions":{"allow":["Bash(git status)"]}}"#,
        )
        .unwrap();
        let project_key = claude_workspace_project_key(root.to_str().unwrap()).unwrap();
        let config_path = root.join("claude.json");
        std::fs::write(
            &config_path,
            serde_json::to_string(&serde_json::json!({
                "projects": {
                    project_key_variant(&project_key): {
                        "hasTrustDialogAccepted": true
                    }
                }
            }))
            .unwrap(),
        )
        .unwrap();

        let info = claude_workspace_trust_info_at(root.to_str().unwrap(), &config_path).unwrap();

        assert_eq!(info.project_key, project_key);
        assert!(!info.trusted);
        assert_eq!(info.allow_count, 3);
        assert_eq!(
            info.settings_sources,
            vec![
                ".claude/settings.json".to_string(),
                ".claude/settings.local.json".to_string()
            ]
        );
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn trust_claude_workspace_preserves_root_other_projects_and_unknown_fields() {
        let root = workspace_trust_test_dir("preserve");
        std::fs::write(
            root.join(".claude/settings.local.json"),
            r#"{"permissions":{"allow":["Edit"]}}"#,
        )
        .unwrap();
        let project_key = claude_workspace_project_key(root.to_str().unwrap()).unwrap();
        let config_path = root.join("claude.json");
        let existing = serde_json::json!({
            "theme": "dark",
            "projects": {
                project_key.clone(): {
                    "hasTrustDialogAccepted": false,
                    "mcpServers": { "fs": { "command": "fs" } },
                    "unknownProjectField": 42
                },
                "F:/other/project": {
                    "hasTrustDialogAccepted": true,
                    "keep": "yes"
                }
            }
        });
        std::fs::write(&config_path, serde_json::to_string(&existing).unwrap()).unwrap();

        let info = trust_claude_workspace_at(root.to_str().unwrap(), &config_path).unwrap();
        let written: Value =
            serde_json::from_str(&std::fs::read_to_string(&config_path).unwrap()).unwrap();

        assert!(info.trusted);
        assert_eq!(written["theme"], "dark");
        assert_eq!(
            written["projects"][&project_key]["hasTrustDialogAccepted"],
            true
        );
        assert_eq!(written["projects"][&project_key]["unknownProjectField"], 42);
        assert_eq!(
            written["projects"][&project_key]["mcpServers"]["fs"]["command"],
            "fs"
        );
        assert_eq!(written["projects"]["F:/other/project"]["keep"], "yes");
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn trust_claude_workspace_creates_exact_key_without_removing_path_variant() {
        let root = workspace_trust_test_dir("variant");
        let project_key = claude_workspace_project_key(root.to_str().unwrap()).unwrap();
        let variant = project_key_variant(&project_key);
        assert_ne!(variant, project_key);
        let config_path = root.join("claude.json");
        std::fs::write(
            &config_path,
            serde_json::to_string(&serde_json::json!({
                "projects": {
                    variant.clone(): {
                        "hasTrustDialogAccepted": false,
                        "keepVariant": "copied"
                    }
                }
            }))
            .unwrap(),
        )
        .unwrap();

        trust_claude_workspace_at(root.to_str().unwrap(), &config_path).unwrap();
        let written: Value =
            serde_json::from_str(&std::fs::read_to_string(&config_path).unwrap()).unwrap();
        let projects = written["projects"].as_object().unwrap();

        assert!(projects.contains_key(&variant));
        assert!(projects.contains_key(&project_key));
        assert_eq!(projects[&variant]["hasTrustDialogAccepted"], false);
        assert_eq!(projects[&project_key]["hasTrustDialogAccepted"], true);
        assert_eq!(projects[&project_key]["keepVariant"], "copied");
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn claude_workspace_trust_rejects_invalid_settings_and_config_shapes() {
        let root = workspace_trust_test_dir("invalid");
        let config_path = root.join("claude.json");
        std::fs::write(&config_path, "{}").unwrap();

        for (raw, expected) in [
            (r#"[]"#, "must contain a JSON object"),
            (r#"{"permissions":[]}"#, "permissions must be a JSON object"),
            (
                r#"{"permissions":{"allow":"Edit"}}"#,
                "permissions.allow must be a JSON array",
            ),
            (
                r#"{"permissions":{"allow":["Edit",42]}}"#,
                "permissions.allow entries must be strings",
            ),
        ] {
            std::fs::write(root.join(".claude/settings.json"), raw).unwrap();
            let err = claude_workspace_trust_info_at(root.to_str().unwrap(), &config_path)
                .expect_err("invalid settings should fail");
            assert!(err.to_string().contains(expected), "{err}");
        }

        std::fs::remove_file(root.join(".claude/settings.json")).unwrap();
        std::fs::write(&config_path, "[]").unwrap();
        let err = claude_workspace_trust_info_at(root.to_str().unwrap(), &config_path)
            .expect_err("invalid root config should fail");
        assert!(err.to_string().contains("must contain a JSON object"));

        std::fs::write(&config_path, r#"{"projects":[]}"#).unwrap();
        let err = claude_workspace_trust_info_at(root.to_str().unwrap(), &config_path)
            .expect_err("invalid projects field should fail on read");
        assert!(err.to_string().contains(".projects must be a JSON object"));
        let err = trust_claude_workspace_at(root.to_str().unwrap(), &config_path)
            .expect_err("invalid projects field should fail");
        assert!(err
            .to_string()
            .contains("claude json projects field must be a JSON object"));

        let project_key = claude_workspace_project_key(root.to_str().unwrap()).unwrap();
        std::fs::write(
            &config_path,
            serde_json::to_string(&serde_json::json!({
                "projects": {
                    project_key: { "hasTrustDialogAccepted": "yes" }
                }
            }))
            .unwrap(),
        )
        .unwrap();
        let err = claude_workspace_trust_info_at(root.to_str().unwrap(), &config_path)
            .expect_err("invalid trust flag should fail");
        assert!(err
            .to_string()
            .contains("hasTrustDialogAccepted must be a boolean"));
        std::fs::remove_dir_all(root).ok();
    }
}

#[tauri::command]
pub async fn read_session_transcript(cwd: String, session_id: String) -> Result<Vec<Value>> {
    read_transcript_inner(&cwd, &session_id)
}

#[tauri::command]
pub async fn find_session_input_receipts(
    cwd: String,
    inputs: Vec<crate::session::input_receipts::InputReceiptQuery>,
) -> Result<crate::session::input_receipts::InputReceiptScan> {
    tokio::task::spawn_blocking(move || {
        crate::session::input_receipts::find_session_input_receipts(&cwd, &inputs)
    })
    .await
    .map_err(|error| Error::Other(format!("input receipt scan failed: {error}")))?
}

#[tauri::command]
pub async fn read_subagent_transcript_chunk(
    cwd: String,
    session_id: String,
    agent_id: String,
    offset: Option<u64>,
    max_bytes: Option<u64>,
) -> Result<SubagentTranscriptChunk> {
    read_subagent_transcript_chunk_inner(
        &cwd,
        &session_id,
        &agent_id,
        offset.unwrap_or(0),
        max_bytes.unwrap_or(256 * 1024),
    )
}

#[tauri::command]
pub async fn delete_session_jsonl(
    collab_broker: State<'_, crate::collab::CollabBroker>,
    cwd: String,
    session_id: String,
) -> Result<()> {
    delete_jsonl_inner(&cwd, &session_id)?;
    crate::collab::store::delete_flows_for_session(&cwd, &session_id)?;
    collab_broker
        .delete_swarms_for_session(&cwd, &session_id)
        .await?;
    Ok(())
}

#[tauri::command]
pub async fn truncate_session_transcript(
    cwd: String,
    session_id: String,
    cutoff_ts_millis: u64,
) -> Result<()> {
    truncate_transcript_inner(&cwd, &session_id, cutoff_ts_millis)
}

#[tauri::command]
pub async fn read_session_sidecar(cwd: String, session_id: String) -> Result<Option<Value>> {
    read_sidecar_inner(&cwd, &session_id)
}

#[tauri::command]
pub async fn write_session_sidecar(cwd: String, session_id: String, data: Value) -> Result<()> {
    write_sidecar_inner(&cwd, &session_id, data)
}

#[tauri::command]
pub async fn patch_session_sidecar(
    cwd: String,
    session_id: String,
    patch: Value,
    set_if_missing: Option<Value>,
) -> Result<()> {
    patch_sidecar_inner(&cwd, &session_id, patch, set_if_missing)
}

#[derive(Serialize)]
pub struct FileMatch {
    pub path: String,
    pub rel: String,
    pub is_dir: bool,
}

/// @ completion is shallow. Resolving a clicked filename needs exact matches at any depth.
#[tauri::command]
pub async fn list_files(
    cwd: String,
    prefix: String,
    exact_name: Option<bool>,
) -> Result<Vec<FileMatch>> {
    tokio::task::spawn_blocking(move || project_files(&cwd, &prefix, exact_name.unwrap_or(false)))
        .await
        .map_err(|e| Error::Other(format!("查找项目文件失败: {e}")))?
}

fn project_files(cwd: &str, prefix: &str, exact: bool) -> Result<Vec<FileMatch>> {
    let root = std::path::Path::new(cwd);
    if !root.is_dir() {
        return Err(Error::Other(format!("cwd not a directory: {cwd}")));
    }
    if exact && (root.parent().is_none() || prefix.is_empty() || prefix.contains(['/', '\\'])) {
        return Ok(Vec::new());
    }
    let pat = prefix.trim().to_lowercase();
    let mut out: Vec<FileMatch> = Vec::new();
    let mut stack: Vec<(std::path::PathBuf, usize)> = vec![(root.to_path_buf(), 0)];
    const MAX_DEPTH: usize = 4;
    const MAX_RESULTS: usize = 500;
    let skip_dirs = [
        "node_modules",
        ".git",
        "target",
        "dist",
        ".next",
        ".venv",
        "venv",
    ];
    while let Some((dir, depth)) = stack.pop() {
        if out.len() >= MAX_RESULTS {
            break;
        }
        let entries = match std::fs::read_dir(&dir) {
            Ok(e) => e,
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            let path = entry.path();
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            let is_dir = file_type.is_dir() || (!exact && file_type.is_symlink() && path.is_dir());
            if exact {
                if is_dir {
                    if name.starts_with('.') {
                        continue;
                    }
                    #[cfg(windows)]
                    {
                        use std::os::windows::fs::MetadataExt;
                        if !entry
                            .metadata()
                            .is_ok_and(|meta| meta.file_attributes() & 0x400 == 0)
                        {
                            continue;
                        }
                    }
                } else if !file_type.is_file()
                    || !(name == prefix || cfg!(windows) && name.to_lowercase() == pat)
                {
                    continue;
                }
            } else if name.starts_with('.') && depth > 0 {
                continue;
            }
            if is_dir && skip_dirs.iter().any(|s| s == &name.as_str()) {
                continue;
            }
            if is_dir && (exact || depth + 1 < MAX_DEPTH) {
                stack.push((path.clone(), depth + 1));
            }
            if exact && is_dir {
                continue;
            }
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            if exact || pat.is_empty() || rel.to_lowercase().contains(&pat) {
                out.push(FileMatch {
                    path: path.display().to_string(),
                    rel,
                    is_dir,
                });
                if out.len() >= MAX_RESULTS {
                    break;
                }
            }
        }
    }
    // 文件优先 + 路径短优先
    out.sort_by(|a, b| match (a.is_dir, b.is_dir) {
        (false, true) => std::cmp::Ordering::Less,
        (true, false) => std::cmp::Ordering::Greater,
        _ => a.rel.len().cmp(&b.rel.len()),
    });
    Ok(out)
}

#[tauri::command]
pub async fn scan_global_usage() -> Result<GlobalUsage> {
    scan_usage_inner()
}

#[tauri::command]
pub async fn scan_activity_heatmap(days: u32) -> Result<Vec<ActivityCell>> {
    scan_heatmap_inner(days)
}

#[tauri::command]
pub async fn search_sessions(query: String, limit: Option<usize>) -> Result<Vec<SessionSearchHit>> {
    search_sessions_inner(&query, limit.unwrap_or(50))
}

#[tauri::command]
pub async fn session_index_diagnostics() -> Result<SessionIndexDiagnostics> {
    index_diagnostics_inner()
}

#[tauri::command]
pub async fn rebuild_session_index() -> Result<()> {
    rebuild_index_inner()
}

#[tauri::command]
pub async fn watch_sessions(
    app: AppHandle,
    watcher: State<'_, WatcherState>,
    cwd: String,
) -> Result<()> {
    watcher.watch(app, cwd)
}

#[tauri::command]
pub async fn unwatch_sessions(watcher: State<'_, WatcherState>, cwd: String) -> Result<()> {
    watcher.unwatch(&cwd);
    Ok(())
}

fn claude_settings_path(scope: &str, cwd: Option<&str>) -> Result<std::path::PathBuf> {
    match scope {
        "global" => {
            let home = dirs::home_dir().ok_or_else(|| Error::Other("home dir not found".into()))?;
            Ok(home.join(".claude").join("settings.json"))
        }
        "project" => {
            let cwd = cwd.ok_or_else(|| Error::Other("cwd required for project scope".into()))?;
            Ok(std::path::PathBuf::from(cwd)
                .join(".claude")
                .join("settings.json"))
        }
        "project-local" => {
            let cwd =
                cwd.ok_or_else(|| Error::Other("cwd required for project-local scope".into()))?;
            Ok(std::path::PathBuf::from(cwd)
                .join(".claude")
                .join("settings.local.json"))
        }
        _ => Err(Error::Other(format!("invalid scope: {scope}"))),
    }
}

fn claude_mcp_path(scope: &str, cwd: Option<&str>) -> Result<std::path::PathBuf> {
    match scope {
        "global" => {
            let home = dirs::home_dir().ok_or_else(|| Error::Other("home dir not found".into()))?;
            Ok(home.join(".claude").join("mcp.json"))
        }
        "project" => {
            let cwd = cwd.ok_or_else(|| Error::Other("cwd required for project scope".into()))?;
            Ok(std::path::PathBuf::from(cwd).join(".mcp.json"))
        }
        _ => Err(Error::Other(format!("invalid mcp scope: {scope}"))),
    }
}

fn claude_json_path() -> Result<std::path::PathBuf> {
    let home = dirs::home_dir().ok_or_else(|| Error::Other("home dir not found".into()))?;
    Ok(home.join(".claude.json"))
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeWorkspaceTrustInfo {
    pub project_key: String,
    pub trusted: bool,
    pub allow_count: usize,
    pub settings_sources: Vec<String>,
    pub config_path: String,
}

#[tauri::command]
pub async fn claude_workspace_trust_info(cwd: String) -> Result<ClaudeWorkspaceTrustInfo> {
    claude_workspace_trust_info_at(&cwd, &claude_json_path()?)
}

#[tauri::command]
pub async fn trust_claude_workspace(cwd: String) -> Result<ClaudeWorkspaceTrustInfo> {
    trust_claude_workspace_at(&cwd, &claude_json_path()?)
}

#[tauri::command]
pub async fn claude_mcp_path_for(scope: String, cwd: Option<String>) -> Result<String> {
    let p = claude_mcp_path(&scope, cwd.as_deref())?;
    Ok(p.display().to_string())
}

#[derive(Serialize)]
pub struct ClaudeJsonMcpConfigs {
    pub path: String,
    pub global: Option<Value>,
    pub project: Option<Value>,
}

#[tauri::command]
pub async fn read_claude_json_mcp_configs(cwd: Option<String>) -> Result<ClaudeJsonMcpConfigs> {
    let path = claude_json_path()?;
    if !path.is_file() {
        return Ok(ClaudeJsonMcpConfigs {
            path: path.display().to_string(),
            global: None,
            project: None,
        });
    }

    let raw = std::fs::read_to_string(&path)?;
    let value: Value = serde_json::from_str(&raw)?;
    let global = mcp_config_from_value(&value);
    let project = cwd
        .as_deref()
        .and_then(|cwd| mcp_project_config_from_claude_json(&value, cwd));

    Ok(ClaudeJsonMcpConfigs {
        path: path.display().to_string(),
        global,
        project,
    })
}

#[tauri::command]
pub async fn write_claude_json_mcp_config(
    scope: String,
    cwd: Option<String>,
    data: Value,
) -> Result<()> {
    let path = claude_json_path()?;
    let mut value = if path.is_file() {
        let raw = std::fs::read_to_string(&path)?;
        serde_json::from_str(&raw)?
    } else {
        Value::Object(Map::new())
    };

    if !value.is_object() {
        return Err(Error::Other(format!(
            "{} must contain a JSON object",
            path.display()
        )));
    }

    let mcp_servers = data
        .get("mcpServers")
        .cloned()
        .unwrap_or_else(|| Value::Object(Map::new()));
    if !mcp_servers.is_object() {
        return Err(Error::Other("mcpServers must be a JSON object".into()));
    }

    match scope.as_str() {
        "global" => {
            value
                .as_object_mut()
                .ok_or_else(|| Error::Other("claude json root must be an object".into()))?
                .insert("mcpServers".into(), mcp_servers);
        }
        "project" => {
            let cwd = cwd.ok_or_else(|| Error::Other("cwd required for project scope".into()))?;
            let target_key = claude_project_key_for_write(&value, &cwd);
            let obj = value
                .as_object_mut()
                .ok_or_else(|| Error::Other("claude json root must be an object".into()))?;
            let projects = obj
                .entry("projects")
                .or_insert_with(|| Value::Object(Map::new()));
            if !projects.is_object() {
                return Err(Error::Other(
                    "claude json projects field must be a JSON object".into(),
                ));
            }
            let project = projects
                .as_object_mut()
                .ok_or_else(|| Error::Other("claude json projects must be an object".into()))?
                .entry(target_key)
                .or_insert_with(|| Value::Object(Map::new()));
            if !project.is_object() {
                return Err(Error::Other(
                    "claude json project entry must be a JSON object".into(),
                ));
            }
            project
                .as_object_mut()
                .ok_or_else(|| Error::Other("claude json project entry must be an object".into()))?
                .insert("mcpServers".into(), mcp_servers);
        }
        _ => {
            return Err(Error::Other(format!(
                "invalid claude json mcp scope: {scope}"
            )))
        }
    }

    let text = serde_json::to_string_pretty(&value)?;
    atomic_write_str(&path, &text)?;
    Ok(())
}

#[tauri::command]
pub async fn read_claude_mcp_config(scope: String, cwd: Option<String>) -> Result<Option<Value>> {
    let path = claude_mcp_path(&scope, cwd.as_deref())?;
    if !path.is_file() {
        return Ok(None);
    }
    let raw = std::fs::read_to_string(&path)?;
    let v: Value = serde_json::from_str(&raw)?;
    Ok(Some(v))
}

fn mcp_config_from_value(value: &Value) -> Option<Value> {
    let servers = value.get("mcpServers")?;
    if !servers.is_object() {
        return None;
    }
    let mut obj = Map::new();
    obj.insert("mcpServers".into(), servers.clone());
    Some(Value::Object(obj))
}

fn mcp_project_config_from_claude_json(value: &Value, cwd: &str) -> Option<Value> {
    let projects = value.get("projects")?.as_object()?;
    let candidates = claude_project_key_candidates(cwd);
    for candidate in &candidates {
        if let Some(project) = projects.get(candidate) {
            return mcp_config_from_value(project);
        }
    }

    let normalized = normalize_claude_project_key(cwd);
    projects
        .iter()
        .find(|(key, _)| normalize_claude_project_key(key).eq_ignore_ascii_case(&normalized))
        .and_then(|(_, project)| mcp_config_from_value(project))
}

fn claude_project_key_candidates(cwd: &str) -> Vec<String> {
    let mut out = Vec::new();
    push_unique_project_key(&mut out, cwd);
    if let Ok(canonical) = std::fs::canonicalize(cwd) {
        push_unique_project_key(&mut out, &canonical.display().to_string());
    }
    out
}

fn push_unique_project_key(out: &mut Vec<String>, path: &str) {
    let normalized = normalize_claude_project_key(path);
    if !normalized.is_empty() && !out.iter().any(|item| item == &normalized) {
        out.push(normalized);
    }
}

fn normalize_claude_project_key(path: &str) -> String {
    let mut normalized = path.trim().replace('\\', "/");
    if let Some(rest) = normalized.strip_prefix("//?/UNC/") {
        normalized = format!("//{rest}");
    } else if let Some(rest) = normalized.strip_prefix("//?/") {
        normalized = rest.to_string();
    }
    while normalized.ends_with('/')
        && normalized != "/"
        && !(normalized.len() == 3 && normalized.as_bytes().get(1) == Some(&b':'))
    {
        normalized.pop();
    }
    normalized
}

fn claude_project_key_for_write(value: &Value, cwd: &str) -> String {
    if let Some(projects) = value.get("projects").and_then(Value::as_object) {
        for candidate in claude_project_key_candidates(cwd) {
            if projects.contains_key(&candidate) {
                return candidate;
            }
        }
        let normalized = normalize_claude_project_key(cwd);
        if let Some((key, _)) = projects
            .iter()
            .find(|(key, _)| normalize_claude_project_key(key).eq_ignore_ascii_case(&normalized))
        {
            return key.clone();
        }
    }
    normalize_claude_project_key(cwd)
}

fn claude_workspace_root(cwd: &str) -> Result<std::path::PathBuf> {
    let cwd = cwd.trim();
    if cwd.is_empty() {
        return Err(Error::Other("cwd is empty".into()));
    }
    let cwd_path = std::path::PathBuf::from(cwd);
    if !cwd_path.is_absolute() {
        return Err(Error::Other(format!("cwd must be absolute: {cwd}")));
    }
    if !cwd_path.is_dir() {
        return Err(Error::Other(format!("cwd not a directory: {cwd}")));
    }

    let root = git_root(cwd)
        .map(std::path::PathBuf::from)
        .unwrap_or(cwd_path);
    Ok(root)
}

fn claude_workspace_project_key(cwd: &str) -> Result<String> {
    let root = claude_workspace_root(cwd)?;
    let key = normalize_claude_project_key(&root.display().to_string());
    if key.is_empty() {
        return Err(Error::Other("Claude workspace project key is empty".into()));
    }
    Ok(key)
}

fn claude_permissions_allow_count(path: &std::path::Path) -> Result<usize> {
    if !path.is_file() {
        return Ok(0);
    }
    let raw = std::fs::read_to_string(path)?;
    let value: Value = serde_json::from_str(&raw)?;
    if !value.is_object() {
        return Err(Error::Other(format!(
            "{} must contain a JSON object",
            path.display()
        )));
    }
    let Some(permissions) = value.get("permissions") else {
        return Ok(0);
    };
    let permissions = permissions.as_object().ok_or_else(|| {
        Error::Other(format!(
            "{}.permissions must be a JSON object",
            path.display()
        ))
    })?;
    let Some(allow) = permissions.get("allow") else {
        return Ok(0);
    };
    let allow = allow.as_array().ok_or_else(|| {
        Error::Other(format!(
            "{}.permissions.allow must be a JSON array",
            path.display()
        ))
    })?;
    if allow.iter().any(|entry| !entry.is_string()) {
        return Err(Error::Other(format!(
            "{}.permissions.allow entries must be strings",
            path.display()
        )));
    }
    Ok(allow.len())
}

fn claude_workspace_trust_info_at(
    cwd: &str,
    config_path: &std::path::Path,
) -> Result<ClaudeWorkspaceTrustInfo> {
    let root = claude_workspace_root(cwd)?;
    let project_key = normalize_claude_project_key(&root.display().to_string());
    let mut allow_count = 0;
    let mut settings_sources = Vec::new();
    for name in ["settings.json", "settings.local.json"] {
        let path = root.join(".claude").join(name);
        let count = claude_permissions_allow_count(&path)?;
        if count > 0 {
            allow_count += count;
            settings_sources.push(format!(".claude/{name}"));
        }
    }

    let trusted = if config_path.is_file() {
        let raw = std::fs::read_to_string(config_path)?;
        let value: Value = serde_json::from_str(&raw)?;
        if !value.is_object() {
            return Err(Error::Other(format!(
                "{} must contain a JSON object",
                config_path.display()
            )));
        }
        match value.get("projects") {
            None => false,
            Some(projects) => {
                let projects = projects.as_object().ok_or_else(|| {
                    Error::Other(format!(
                        "{}.projects must be a JSON object",
                        config_path.display()
                    ))
                })?;
                match projects.get(&project_key) {
                    None => false,
                    Some(project) => {
                        let project = project.as_object().ok_or_else(|| {
                            Error::Other(format!(
                                "{}.projects[{project_key}] must be a JSON object",
                                config_path.display()
                            ))
                        })?;
                        match project.get("hasTrustDialogAccepted") {
                            None => false,
                            Some(Value::Bool(trusted)) => *trusted,
                            Some(_) => {
                                return Err(Error::Other(format!(
                                    "{}.projects[{project_key}].hasTrustDialogAccepted must be a boolean",
                                    config_path.display()
                                )))
                            }
                        }
                    }
                }
            }
        }
    } else {
        false
    };

    Ok(ClaudeWorkspaceTrustInfo {
        project_key,
        trusted,
        allow_count,
        settings_sources,
        config_path: config_path.display().to_string(),
    })
}

fn trust_claude_workspace_at(
    cwd: &str,
    config_path: &std::path::Path,
) -> Result<ClaudeWorkspaceTrustInfo> {
    let project_key = claude_workspace_project_key(cwd)?;
    let mut value = if config_path.is_file() {
        let raw = std::fs::read_to_string(config_path)?;
        serde_json::from_str(&raw)?
    } else {
        Value::Object(Map::new())
    };
    if !value.is_object() {
        return Err(Error::Other(format!(
            "{} must contain a JSON object",
            config_path.display()
        )));
    }

    let equivalent_project =
        value
            .get("projects")
            .and_then(Value::as_object)
            .and_then(|projects| {
                projects
                    .iter()
                    .find(|(key, project)| {
                        key.as_str() != project_key
                            && project.is_object()
                            && normalize_claude_project_key(key).eq_ignore_ascii_case(&project_key)
                    })
                    .map(|(_, project)| project.clone())
            });

    let root = value
        .as_object_mut()
        .ok_or_else(|| Error::Other("claude json root must be an object".into()))?;
    let projects = root
        .entry("projects")
        .or_insert_with(|| Value::Object(Map::new()));
    let projects = projects
        .as_object_mut()
        .ok_or_else(|| Error::Other("claude json projects field must be a JSON object".into()))?;
    let project = projects
        .entry(project_key)
        .or_insert_with(|| equivalent_project.unwrap_or_else(|| Value::Object(Map::new())));
    let project = project
        .as_object_mut()
        .ok_or_else(|| Error::Other("claude json project entry must be a JSON object".into()))?;
    project.insert("hasTrustDialogAccepted".into(), Value::Bool(true));

    let text = serde_json::to_string_pretty(&value)?;
    atomic_write_str(config_path, &text)?;
    let info = claude_workspace_trust_info_at(cwd, config_path)?;
    if !info.trusted {
        return Err(Error::Other(
            "Claude workspace trust write did not persist".into(),
        ));
    }
    Ok(info)
}

#[tauri::command]
pub async fn write_claude_mcp_config(
    scope: String,
    cwd: Option<String>,
    data: Value,
) -> Result<()> {
    let path = claude_mcp_path(&scope, cwd.as_deref())?;
    let text = serde_json::to_string_pretty(&data)?;
    atomic_write_str(&path, &text)
}

#[tauri::command]
pub async fn claude_settings_path_for(scope: String, cwd: Option<String>) -> Result<String> {
    let p = claude_settings_path(&scope, cwd.as_deref())?;
    Ok(p.display().to_string())
}

fn read_settings_object(path: &std::path::Path) -> Result<Option<Value>> {
    let raw = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let settings: Value = serde_json::from_str(&raw)?;
    if !settings.is_object() {
        return Err(Error::Other("settings.json 必须是 JSON 对象".into()));
    }
    Ok(Some(settings))
}

#[tauri::command]
pub async fn read_claude_settings(scope: String, cwd: Option<String>) -> Result<Option<Value>> {
    read_settings_object(&claude_settings_path(&scope, cwd.as_deref())?)
}

// Settings pages own individual fields. Null removes a key and nested maps
// preserve siblings written by the CLI or another page since the form opened.
fn merge_settings(target: &mut Value, patch: Map<String, Value>) -> Result<()> {
    let target = target
        .as_object_mut()
        .ok_or_else(|| Error::Other("无法合并非对象类型的设置".into()))?;
    for (key, value) in patch {
        match value {
            Value::Null => {
                target.remove(&key);
            }
            Value::Object(children) => {
                let nested = target
                    .entry(key.clone())
                    .or_insert_with(|| Value::Object(Map::new()));
                // Claude Code accepts boolean attribution as well as the legacy object.
                if key == "attribution" && nested.is_boolean() {
                    *nested = Value::Object(Map::new());
                }
                merge_settings(nested, children)?;
                if nested.as_object().is_some_and(Map::is_empty) {
                    target.remove(&key);
                }
            }
            _ => {
                target.insert(key, value);
            }
        }
    }
    Ok(())
}

fn patch_settings_file(path: &std::path::Path, patch: Map<String, Value>) -> Result<Value> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = LOCK
        .lock()
        .map_err(|_| Error::Other("配置文件写入锁异常".into()))?;
    let mut current = read_settings_object(path)?.unwrap_or_else(|| Value::Object(Map::new()));
    merge_settings(&mut current, patch)?;
    atomic_write_str(path, &serde_json::to_string_pretty(&current)?)?;
    Ok(current)
}

#[tauri::command]
pub async fn patch_claude_settings(
    scope: String,
    cwd: Option<String>,
    patch: Map<String, Value>,
) -> Result<Value> {
    patch_settings_file(&claude_settings_path(&scope, cwd.as_deref())?, patch)
}

/// CLAUDE.md 三 scope 路径解析。
/// - global → `~/.claude/CLAUDE.md`
/// - project → `<cwd>/CLAUDE.md`
/// - project-local → `<cwd>/.claude/CLAUDE.local.md`
fn claude_md_path(scope: &str, cwd: Option<&str>) -> Result<std::path::PathBuf> {
    match scope {
        "global" => {
            let home = dirs::home_dir().ok_or_else(|| Error::Other("home dir not found".into()))?;
            Ok(home.join(".claude").join("CLAUDE.md"))
        }
        "project" => {
            let cwd = cwd.ok_or_else(|| Error::Other("cwd required for project scope".into()))?;
            Ok(std::path::PathBuf::from(cwd).join("CLAUDE.md"))
        }
        "project-local" => {
            let cwd =
                cwd.ok_or_else(|| Error::Other("cwd required for project-local scope".into()))?;
            Ok(std::path::PathBuf::from(cwd)
                .join(".claude")
                .join("CLAUDE.local.md"))
        }
        _ => Err(Error::Other(format!("invalid scope: {scope}"))),
    }
}

#[tauri::command]
pub async fn claude_md_path_for(scope: String, cwd: Option<String>) -> Result<String> {
    let p = claude_md_path(&scope, cwd.as_deref())?;
    Ok(p.display().to_string())
}

#[tauri::command]
pub async fn read_claude_md(scope: String, cwd: Option<String>) -> Result<String> {
    let path = claude_md_path(&scope, cwd.as_deref())?;
    if !path.is_file() {
        return Ok(String::new());
    }
    let raw = std::fs::read_to_string(&path)?;
    Ok(raw)
}

#[tauri::command]
pub async fn write_claude_md(scope: String, cwd: Option<String>, contents: String) -> Result<()> {
    let path = claude_md_path(&scope, cwd.as_deref())?;
    atomic_write_str(&path, &contents)
}

/// Read the same OAuth credential source used by the usage client.
#[tauri::command]
pub async fn read_claude_oauth_token() -> Result<Option<String>> {
    crate::oauth_usage::read_access_token()
}

#[tauri::command]
pub async fn fetch_oauth_usage() -> Result<Value> {
    crate::oauth_usage::fetch().await
}
/// 把任意文本写入用户在系统对话框中显式选择的路径。当前唯一使用方是
/// 设置页的「导出配置」流程（`ConfigExportDialog`）：路径由 `dialog.save()`
/// 返回，文件由用户主动选择，这里不做额外的路径白名单。原子写避免半截文件。
#[tauri::command]
pub async fn write_text_file(path: String, contents: String) -> Result<()> {
    let p = std::path::PathBuf::from(&path);
    atomic_write_str(&p, &contents)
}

fn push_unique_url(urls: &mut Vec<String>, url: String) {
    if !urls.iter().any(|seen| seen == &url) {
        urls.push(url);
    }
}

fn url_origin(url: &str) -> Option<&str> {
    let scheme_end = url.find("://")?;
    let authority_start = scheme_end + 3;
    let path_start = url[authority_start..]
        .find('/')
        .map(|idx| authority_start + idx)
        .unwrap_or(url.len());
    Some(&url[..path_start])
}

fn provider_models_urls(
    request_url: &str,
    input_format: &str,
    use_full_url: bool,
) -> Result<Vec<String>> {
    let mut url = request_url.trim().trim_end_matches('/').to_string();
    if url.is_empty() {
        return Err(Error::Other("requestUrl required".into()));
    }
    if use_full_url {
        let lower = url.to_lowercase();
        for suffix in ["/chat/completions", "/messages"] {
            if lower.ends_with(suffix) {
                let keep = url.len() - suffix.len();
                url.truncate(keep);
                break;
            }
        }
    }
    if url.to_lowercase().ends_with("/models") {
        return Ok(vec![url]);
    }

    let lower = url.to_lowercase();
    let mut urls = Vec::new();
    if input_format == "anthropic" {
        if lower.ends_with("/v1") {
            push_unique_url(&mut urls, format!("{url}/models"));
        } else if lower.ends_with("/anthropic") {
            push_unique_url(&mut urls, format!("{url}/models"));
            if let Some(origin) = url_origin(&url) {
                push_unique_url(&mut urls, format!("{origin}/v1/models"));
            }
            push_unique_url(&mut urls, format!("{url}/v1/models"));
        } else {
            push_unique_url(&mut urls, format!("{url}/v1/models"));
        }
    } else {
        push_unique_url(&mut urls, format!("{url}/models"));
    }
    Ok(urls)
}

fn collect_model_ids(value: &Value, out: &mut Vec<String>) {
    if let Some(s) = value.as_str() {
        if !s.trim().is_empty() {
            out.push(s.trim().to_string());
        }
        return;
    }
    if let Some(obj) = value.as_object() {
        for key in ["id", "name", "model"] {
            if let Some(s) = obj.get(key).and_then(|x| x.as_str()) {
                if !s.trim().is_empty() {
                    out.push(s.trim().to_string());
                    return;
                }
            }
        }
    }
}

fn extract_provider_models(body: &Value) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(arr) = body.get("data").and_then(|x| x.as_array()) {
        for item in arr {
            collect_model_ids(item, &mut out);
        }
    }
    if let Some(arr) = body.get("models").and_then(|x| x.as_array()) {
        for item in arr {
            collect_model_ids(item, &mut out);
        }
    }
    if let Some(arr) = body.as_array() {
        for item in arr {
            collect_model_ids(item, &mut out);
        }
    }
    let mut unique = Vec::new();
    for id in out {
        if !unique.iter().any(|seen| seen == &id) {
            unique.push(id);
        }
    }
    unique
}

fn response_body_preview(bytes: &[u8]) -> String {
    const MAX_CHARS: usize = 1000;
    let text = String::from_utf8_lossy(bytes);
    let normalized = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut preview = normalized.chars().take(MAX_CHARS).collect::<String>();
    if normalized.chars().count() > MAX_CHARS {
        preview.push_str("...");
    }
    if preview.is_empty() {
        format!("<{} bytes non-utf8 body>", bytes.len())
    } else {
        preview
    }
}

#[tauri::command]
pub async fn fetch_provider_models(
    request_url: String,
    api_key: String,
    auth_field: String,
    input_format: String,
    use_full_url: bool,
    proxy_url: Option<String>,
    no_proxy: Option<String>,
) -> Result<Vec<String>> {
    let urls = provider_models_urls(&request_url, &input_format, use_full_url)?;
    let token = api_key.trim();
    if token.is_empty() {
        return Err(Error::Other("apiKey required".into()));
    }
    let client = crate::api_proxy::provider_client_builder(
        &request_url,
        proxy_url.as_deref().unwrap_or_default(),
        no_proxy.as_deref().unwrap_or_default(),
    )?
    .timeout(std::time::Duration::from_secs(20))
    .build()
    .map_err(|e| Error::Other(format!("http client: {e}")))?;
    let mut errors = Vec::new();
    for url in urls {
        match fetch_provider_models_from_url(&client, &url, token, &auth_field, &input_format).await
        {
            Ok(models) => return Ok(models),
            Err(err) => errors.push(err),
        }
    }
    Err(Error::Other(format!(
        "所有模型列表端点均失败: {}",
        errors.join(" | ")
    )))
}

async fn fetch_provider_models_from_url(
    client: &reqwest::Client,
    url: &str,
    token: &str,
    auth_field: &str,
    input_format: &str,
) -> std::result::Result<Vec<String>, String> {
    let mut req = client
        .get(url)
        .header("Accept", "application/json")
        .header("User-Agent", "Claudinal/0.1");
    if input_format == "anthropic" {
        req = req.header("anthropic-version", "2023-06-01");
    }
    if auth_field == "ANTHROPIC_API_KEY" && input_format != "openai-chat-completions" {
        req = req.header("x-api-key", token);
    } else {
        let bearer = token.strip_prefix("Bearer ").unwrap_or(token);
        req = req.bearer_auth(bearer);
    }
    let resp = req
        .send()
        .await
        .map_err(|e| format!("GET {url}: models request: {e}"))?;
    let status = resp.status();
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| format!("GET {url}: models response: {e}"))?;
    if !status.is_success() {
        return Err(format!(
            "GET {url}: models http {}: {}",
            status,
            response_body_preview(&bytes)
        ));
    }
    let body: Value = serde_json::from_slice(&bytes).map_err(|e| {
        format!(
            "GET {url}: models parse: {e}; body: {}",
            response_body_preview(&bytes)
        )
    })?;
    let models = extract_provider_models(&body);
    if models.is_empty() {
        return Err(format!(
            "GET {url}: 响应中未找到模型 ID: {}",
            response_body_preview(&bytes)
        ));
    }
    Ok(models)
}

#[tauri::command]
pub async fn open_path(path: String) -> Result<OpenPathResult> {
    let p = existing_path(&path)?;
    let fallback = if p.is_file() {
        p.parent().map(std::path::Path::to_path_buf)
    } else {
        None
    };
    match open_default_path(&p) {
        Ok(()) => Ok(OpenPathResult {
            action: "opened".into(),
            path,
            fallback_path: None,
        }),
        Err(err) => {
            let Some(parent) = fallback else {
                return Err(err);
            };
            open_default_path(&parent)?;
            Ok(OpenPathResult {
                action: "revealed_parent".into(),
                path,
                fallback_path: Some(parent.display().to_string()),
            })
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PathOpenTarget {
    Vscode,
    VisualStudio,
    Antigravity,
    GithubDesktop,
    DefaultApp,
    FileExplorer,
    Terminal,
    GitBash,
    Wsl,
}

const PATH_OPEN_TARGET_ORDER: [PathOpenTarget; 9] = [
    PathOpenTarget::Vscode,
    PathOpenTarget::VisualStudio,
    PathOpenTarget::Antigravity,
    PathOpenTarget::GithubDesktop,
    PathOpenTarget::DefaultApp,
    PathOpenTarget::FileExplorer,
    PathOpenTarget::Terminal,
    PathOpenTarget::GitBash,
    PathOpenTarget::Wsl,
];

fn collect_available_path_open_targets(
    mut is_available: impl FnMut(PathOpenTarget) -> bool,
) -> Vec<PathOpenTarget> {
    PATH_OPEN_TARGET_ORDER
        .into_iter()
        .filter(|target| is_available(*target))
        .collect()
}

#[cfg(target_os = "macos")]
fn macos_application_available(name: &str) -> bool {
    let bundle = format!("{name}.app");
    let mut candidates = vec![
        std::path::PathBuf::from("/Applications").join(&bundle),
        std::path::PathBuf::from("/System/Applications").join(&bundle),
    ];
    if let Some(home) = dirs::home_dir() {
        candidates.push(home.join("Applications").join(&bundle));
    }
    if candidates.into_iter().any(|candidate| candidate.is_dir()) {
        return true;
    }

    let query = format!(
        "kMDItemContentType == 'com.apple.application-bundle' && kMDItemFSName == '{bundle}'"
    );
    std::process::Command::new("mdfind")
        .arg(query)
        .output()
        .is_ok_and(|output| {
            output.status.success() && !String::from_utf8_lossy(&output.stdout).trim().is_empty()
        })
}

#[cfg(all(unix, not(target_os = "macos")))]
fn linux_url_scheme_handler_available(scheme: &str) -> bool {
    let mime = format!("x-scheme-handler/{scheme}");
    std::process::Command::new("xdg-mime")
        .args(["query", "default", &mime])
        .output()
        .is_ok_and(|output| {
            output.status.success() && !String::from_utf8_lossy(&output.stdout).trim().is_empty()
        })
}

#[cfg(target_os = "windows")]
fn windows_wsl_executable() -> Option<std::path::PathBuf> {
    let executable = which::which("wsl.exe").ok()?;
    let mut command = std::process::Command::new(&executable);
    command.args(["--list", "--quiet"]);
    hide_std_window(&mut command);
    let output = command.output().ok()?;
    if !output.status.success()
        || !output
            .stdout
            .iter()
            .any(|byte| !matches!(*byte, 0 | b'\r' | b'\n' | b' ' | b'\t'))
    {
        return None;
    }
    Some(executable)
}

fn path_open_target_available(target: PathOpenTarget) -> bool {
    match target {
        PathOpenTarget::Vscode => {
            #[cfg(target_os = "windows")]
            {
                windows_vscode_executable().is_some()
            }
            #[cfg(target_os = "macos")]
            {
                which::which("code").is_ok() || macos_application_available("Visual Studio Code")
            }
            #[cfg(all(unix, not(target_os = "macos")))]
            {
                which::which("code").is_ok()
            }
        }
        PathOpenTarget::VisualStudio => {
            #[cfg(target_os = "windows")]
            {
                windows_visual_studio_executable().is_some()
            }
            #[cfg(target_os = "macos")]
            {
                macos_application_available("Visual Studio")
            }
            #[cfg(all(unix, not(target_os = "macos")))]
            {
                false
            }
        }
        PathOpenTarget::Antigravity => {
            #[cfg(target_os = "windows")]
            {
                windows_antigravity_executable().is_some()
            }
            #[cfg(target_os = "macos")]
            {
                which::which("antigravity").is_ok() || macos_application_available("Antigravity")
            }
            #[cfg(all(unix, not(target_os = "macos")))]
            {
                which::which("antigravity").is_ok()
            }
        }
        PathOpenTarget::GithubDesktop => {
            #[cfg(target_os = "windows")]
            {
                windows_github_desktop_installed()
            }
            #[cfg(target_os = "macos")]
            {
                macos_application_available("GitHub Desktop")
            }
            #[cfg(all(unix, not(target_os = "macos")))]
            {
                which::which("xdg-open").is_ok()
                    && linux_url_scheme_handler_available("x-github-client")
            }
        }
        PathOpenTarget::DefaultApp => {
            #[cfg(target_os = "windows")]
            {
                which::which("rundll32.exe").is_ok() || which::which("explorer.exe").is_ok()
            }
            #[cfg(target_os = "macos")]
            {
                which::which("open").is_ok()
            }
            #[cfg(all(unix, not(target_os = "macos")))]
            {
                which::which("xdg-open").is_ok()
            }
        }
        PathOpenTarget::FileExplorer => {
            #[cfg(target_os = "windows")]
            {
                which::which("explorer.exe").is_ok()
            }
            #[cfg(target_os = "macos")]
            {
                which::which("open").is_ok()
            }
            #[cfg(all(unix, not(target_os = "macos")))]
            {
                which::which("xdg-open").is_ok()
            }
        }
        PathOpenTarget::Terminal => {
            #[cfg(target_os = "windows")]
            {
                which::which("wt.exe").is_ok() || which::which("powershell.exe").is_ok()
            }
            #[cfg(target_os = "macos")]
            {
                macos_application_available("Terminal")
            }
            #[cfg(all(unix, not(target_os = "macos")))]
            {
                which::which("x-terminal-emulator").is_ok()
                    || which::which("gnome-terminal").is_ok()
            }
        }
        PathOpenTarget::GitBash => {
            #[cfg(target_os = "windows")]
            {
                windows_git_bash_executable().is_some()
            }
            #[cfg(not(target_os = "windows"))]
            {
                false
            }
        }
        PathOpenTarget::Wsl => {
            #[cfg(target_os = "windows")]
            {
                windows_wsl_executable().is_some()
            }
            #[cfg(not(target_os = "windows"))]
            {
                false
            }
        }
    }
}

fn existing_path(path: &str) -> Result<std::path::PathBuf> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err(Error::Other("path is empty".into()));
    }
    let path = std::path::PathBuf::from(trimmed);
    if !path.exists() {
        return Err(Error::Other(format!("path not found: {trimmed}")));
    }
    Ok(path)
}

fn containing_directory(path: &std::path::Path) -> Result<&std::path::Path> {
    if path.is_dir() {
        return Ok(path);
    }
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .ok_or_else(|| Error::Other(format!("path has no parent: {}", path.display())))
}

fn repository_or_containing_directory(path: &std::path::Path) -> Result<std::path::PathBuf> {
    let directory = containing_directory(path)?;
    Ok(directory
        .ancestors()
        .find(|candidate| candidate.join(".git").exists())
        .unwrap_or(directory)
        .to_path_buf())
}

fn open_default_path(target: &std::path::Path) -> Result<()> {
    #[cfg(target_os = "windows")]
    {
        if target.is_dir() {
            let mut cmd = std::process::Command::new("explorer.exe");
            cmd.arg(target);
            hide_std_window(&mut cmd);
            cmd.spawn().map_err(Error::from)?;
        } else {
            let mut cmd = std::process::Command::new("rundll32.exe");
            cmd.arg("url.dll,FileProtocolHandler").arg(target);
            hide_std_window(&mut cmd);
            cmd.spawn().map_err(Error::from)?;
        }
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(target)
            .spawn()
            .map_err(Error::from)?;
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::process::Command::new("xdg-open")
            .arg(target)
            .spawn()
            .map_err(Error::from)?;
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn windows_vscode_executable() -> Option<std::path::PathBuf> {
    let mut candidates = Vec::new();
    for key in ["LOCALAPPDATA", "ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(root) = std::env::var_os(key) {
            candidates.push(
                std::path::PathBuf::from(root)
                    .join("Microsoft VS Code")
                    .join("Code.exe"),
            );
        }
    }
    for name in ["Code.exe", "code.exe", "code"] {
        if let Ok(path) = which::which(name) {
            candidates.push(path);
        }
    }
    for candidate in candidates {
        if candidate.is_file()
            && candidate
                .extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| extension.eq_ignore_ascii_case("exe"))
        {
            return Some(candidate);
        }
        let inferred = candidate
            .parent()
            .and_then(std::path::Path::parent)
            .map(|root| root.join("Code.exe"));
        if let Some(inferred) = inferred.filter(|path| path.is_file()) {
            return Some(inferred);
        }
    }
    None
}

fn vscode_path_arguments(
    path: &std::path::Path,
    line: Option<u32>,
    column: Option<u32>,
) -> Result<Vec<std::ffi::OsString>> {
    if line == Some(0) || column == Some(0) || (column.is_some() && line.is_none()) {
        return Err(Error::Other(
            "editor location requires positive line and column".into(),
        ));
    }
    if let Some(line) = line.filter(|_| !path.is_dir()) {
        let mut target = path.as_os_str().to_os_string();
        target.push(format!(":{line}:{}", column.unwrap_or(1)));
        Ok(vec!["--goto".into(), target])
    } else {
        Ok(vec![path.as_os_str().to_os_string()])
    }
}

fn open_with_vscode(path: &std::path::Path, line: Option<u32>, column: Option<u32>) -> Result<()> {
    let arguments = vscode_path_arguments(path, line, column)?;
    #[cfg(target_os = "windows")]
    {
        let executable = windows_vscode_executable()
            .ok_or_else(|| Error::Other("未找到 VS Code，请先安装或将 code 加入 PATH".into()))?;
        let mut command = std::process::Command::new(executable);
        command.args(&arguments);
        hide_std_window(&mut command);
        command.spawn().map_err(Error::from)?;
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(executable) = which::which("code") {
            std::process::Command::new(executable)
                .args(&arguments)
                .spawn()
                .map_err(Error::from)?;
            return Ok(());
        }
        if !macos_application_available("Visual Studio Code") {
            return Err(Error::Other("未找到 VS Code".into()));
        }
        let mut command = std::process::Command::new("open");
        command.args(["-a", "Visual Studio Code"]);
        if line.is_some() && !path.is_dir() {
            command.arg("--args").args(&arguments);
        } else {
            command.arg(path);
        }
        command.spawn().map_err(Error::from)?;
        Ok(())
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let executable = which::which("code")
            .map_err(|_| Error::Other("未找到 VS Code，请先安装或将 code 加入 PATH".into()))?;
        std::process::Command::new(executable)
            .args(&arguments)
            .spawn()
            .map_err(Error::from)?;
        Ok(())
    }
}

#[cfg(target_os = "windows")]
fn windows_visual_studio_executable() -> Option<std::path::PathBuf> {
    if let Ok(path) = which::which("devenv.exe") {
        if path.is_file() {
            return Some(path);
        }
    }
    let mut roots = Vec::new();
    for key in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(root) = std::env::var_os(key) {
            roots.push(std::path::PathBuf::from(root));
        }
    }
    for root in &roots {
        let vswhere = root
            .join("Microsoft Visual Studio")
            .join("Installer")
            .join("vswhere.exe");
        if vswhere.is_file() {
            let mut command = std::process::Command::new(&vswhere);
            command.args(["-latest", "-products", "*", "-property", "productPath"]);
            hide_std_window(&mut command);
            if let Ok(output) = command.output() {
                let path = std::path::PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
                if path.is_file() {
                    return Some(path);
                }
            }
        }
    }
    for root in roots {
        for year in ["2022", "2019"] {
            for edition in ["Community", "Professional", "Enterprise"] {
                let candidate = root
                    .join("Microsoft Visual Studio")
                    .join(year)
                    .join(edition)
                    .join("Common7")
                    .join("IDE")
                    .join("devenv.exe");
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

fn open_with_visual_studio(path: &std::path::Path) -> Result<()> {
    #[cfg(target_os = "windows")]
    {
        let executable = windows_visual_studio_executable()
            .ok_or_else(|| Error::Other("未找到 Visual Studio".into()))?;
        let mut command = std::process::Command::new(executable);
        command.arg(path);
        hide_std_window(&mut command);
        command.spawn().map_err(Error::from)?;
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .args(["-a", "Visual Studio"])
            .arg(path)
            .spawn()
            .map_err(Error::from)?;
        Ok(())
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = path;
        Err(Error::Other("当前平台不支持 Visual Studio 打开方式".into()))
    }
}

#[cfg(target_os = "windows")]
fn windows_antigravity_executable() -> Option<std::path::PathBuf> {
    let mut candidates = Vec::new();
    if let Some(root) = std::env::var_os("LOCALAPPDATA") {
        let root = std::path::PathBuf::from(root);
        candidates.push(
            root.join("Programs")
                .join("Antigravity")
                .join("Antigravity.exe"),
        );
        candidates.push(root.join("Antigravity").join("Antigravity.exe"));
    }
    for name in ["Antigravity.exe", "antigravity.exe", "antigravity"] {
        if let Ok(path) = which::which(name) {
            candidates.push(path);
        }
    }
    candidates.into_iter().find(|path| path.is_file())
}

fn open_with_antigravity(path: &std::path::Path) -> Result<()> {
    #[cfg(target_os = "windows")]
    {
        let executable = windows_antigravity_executable()
            .ok_or_else(|| Error::Other("未找到 Antigravity".into()))?;
        let mut command = std::process::Command::new(executable);
        command.arg(path);
        hide_std_window(&mut command);
        command.spawn().map_err(Error::from)?;
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(executable) = which::which("antigravity") {
            std::process::Command::new(executable)
                .arg(path)
                .spawn()
                .map_err(Error::from)?;
            return Ok(());
        }
        if !macos_application_available("Antigravity") {
            return Err(Error::Other("未找到 Antigravity".into()));
        }
        std::process::Command::new("open")
            .args(["-a", "Antigravity"])
            .arg(path)
            .spawn()
            .map_err(Error::from)?;
        Ok(())
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let executable =
            which::which("antigravity").map_err(|_| Error::Other("未找到 Antigravity".into()))?;
        std::process::Command::new(executable)
            .arg(path)
            .spawn()
            .map_err(Error::from)?;
        Ok(())
    }
}

fn percent_encode_uri_component(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                encoded.push(char::from(*byte));
            }
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    encoded
}

#[cfg(target_os = "windows")]
fn windows_github_desktop_installed() -> bool {
    if let Some(root) = std::env::var_os("LOCALAPPDATA") {
        if std::path::PathBuf::from(root)
            .join("GitHubDesktop")
            .join("GitHubDesktop.exe")
            .is_file()
        {
            return true;
        }
    }
    which::which("GitHubDesktop.exe").is_ok()
}

fn open_with_github_desktop(path: &std::path::Path) -> Result<()> {
    let directory = repository_or_containing_directory(path)?;
    let url = format!(
        "x-github-client://openLocalRepo/{}",
        percent_encode_uri_component(&directory.display().to_string())
    );
    #[cfg(target_os = "windows")]
    {
        if !windows_github_desktop_installed() {
            return Err(Error::Other("未找到 GitHub Desktop".into()));
        }
        let mut command = std::process::Command::new("rundll32.exe");
        command.arg("url.dll,FileProtocolHandler").arg(url);
        hide_std_window(&mut command);
        command.spawn().map_err(Error::from)?;
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(url)
            .spawn()
            .map_err(Error::from)?;
        Ok(())
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::process::Command::new("xdg-open")
            .arg(url)
            .spawn()
            .map_err(Error::from)?;
        Ok(())
    }
}

fn open_terminal(path: &std::path::Path) -> Result<()> {
    let cwd = containing_directory(path)?;
    #[cfg(target_os = "windows")]
    {
        let mut windows_terminal = std::process::Command::new("wt.exe");
        windows_terminal.arg("-d").arg(cwd);
        hide_std_window(&mut windows_terminal);
        if windows_terminal.spawn().is_ok() {
            return Ok(());
        }

        // The user explicitly selected an interactive terminal, so this fallback
        // intentionally remains visible and inherits the requested working directory.
        std::process::Command::new("powershell.exe")
            .args(["-NoExit", "-NoLogo"])
            .current_dir(cwd)
            .spawn()
            .map_err(Error::from)?;
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .args(["-a", "Terminal"])
            .arg(cwd)
            .spawn()
            .map_err(Error::from)?;
        Ok(())
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if std::process::Command::new("x-terminal-emulator")
            .current_dir(cwd)
            .spawn()
            .is_ok()
        {
            return Ok(());
        }
        std::process::Command::new("gnome-terminal")
            .arg(format!("--working-directory={}", cwd.display()))
            .spawn()
            .map_err(Error::from)?;
        Ok(())
    }
}

#[cfg(target_os = "windows")]
fn windows_git_bash_executable() -> Option<std::path::PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(path) = which::which("git-bash.exe") {
        candidates.push(path);
    }
    if let Ok(git) = which::which("git.exe") {
        if let Some(root) = git.parent().and_then(std::path::Path::parent) {
            candidates.push(root.join("git-bash.exe"));
        }
    }
    for key in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(root) = std::env::var_os(key) {
            candidates.push(
                std::path::PathBuf::from(root)
                    .join("Git")
                    .join("git-bash.exe"),
            );
        }
    }
    candidates.into_iter().find(|candidate| candidate.is_file())
}

fn open_git_bash(path: &std::path::Path) -> Result<()> {
    let cwd = containing_directory(path)?;
    #[cfg(target_os = "windows")]
    {
        let executable =
            windows_git_bash_executable().ok_or_else(|| Error::Other("未找到 Git Bash".into()))?;
        std::process::Command::new(executable)
            .current_dir(cwd)
            .spawn()
            .map_err(Error::from)?;
        Ok(())
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = cwd;
        Err(Error::Other("Git Bash 打开方式仅支持 Windows".into()))
    }
}

fn open_wsl(path: &std::path::Path) -> Result<()> {
    let cwd = containing_directory(path)?;
    #[cfg(target_os = "windows")]
    {
        let executable = windows_wsl_executable()
            .ok_or_else(|| Error::Other("未找到可用的 WSL 发行版".into()))?;
        let mut windows_terminal = std::process::Command::new("wt.exe");
        windows_terminal
            .arg("-d")
            .arg(cwd)
            .arg(&executable)
            .arg("--cd")
            .arg(cwd);
        hide_std_window(&mut windows_terminal);
        if windows_terminal.spawn().is_ok() {
            return Ok(());
        }
        std::process::Command::new(executable)
            .arg("--cd")
            .arg(cwd)
            .spawn()
            .map_err(Error::from)?;
        Ok(())
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = cwd;
        Err(Error::Other("WSL 打开方式仅支持 Windows".into()))
    }
}

fn read_text_file_with_limit(path: &std::path::Path, max_bytes: u64) -> Result<String> {
    let metadata = std::fs::metadata(path).map_err(Error::from)?;
    if !metadata.is_file() {
        return Err(Error::Other(format!(
            "path is not a file: {}",
            path.display()
        )));
    }
    if metadata.len() > max_bytes {
        return Err(Error::Other(format!(
            "file is too large to copy: {} bytes (limit {} bytes)",
            metadata.len(),
            max_bytes
        )));
    }
    let bytes = std::fs::read(path).map_err(Error::from)?;
    if bytes.len() as u64 > max_bytes {
        return Err(Error::Other(format!(
            "file is too large to copy: {} bytes (limit {} bytes)",
            bytes.len(),
            max_bytes
        )));
    }
    String::from_utf8(bytes)
        .map_err(|_| Error::Other(format!("file is not valid UTF-8 text: {}", path.display())))
}

fn reveal_existing_path(path: &std::path::Path) -> Result<()> {
    #[cfg(target_os = "windows")]
    {
        let mut command = std::process::Command::new("explorer.exe");
        if path.is_file() {
            command.arg("/select,").arg(&path);
        } else {
            command.arg(&path);
        }
        hide_std_window(&mut command);
        command.spawn().map_err(Error::from)?;
    }
    #[cfg(target_os = "macos")]
    {
        let mut command = std::process::Command::new("open");
        if path.is_file() {
            command.arg("-R");
        }
        command.arg(&path).spawn().map_err(Error::from)?;
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let target = if path.is_file() {
            containing_directory(path)?
        } else {
            path
        };
        std::process::Command::new("xdg-open")
            .arg(target)
            .spawn()
            .map_err(Error::from)?;
    }
    Ok(())
}

#[tauri::command]
pub async fn reveal_path(path: String) -> Result<()> {
    let path = existing_path(&path)?;
    reveal_existing_path(&path)
}

#[tauri::command]
pub async fn available_path_open_targets() -> Result<Vec<PathOpenTarget>> {
    tokio::task::spawn_blocking(|| collect_available_path_open_targets(path_open_target_available))
        .await
        .map_err(|error| Error::Other(format!("检测文件打开方式失败: {error}")))
}

#[tauri::command]
pub async fn open_path_with(
    path: String,
    opener: PathOpenTarget,
    line: Option<u32>,
    column: Option<u32>,
) -> Result<()> {
    let path = existing_path(&path)?;
    match opener {
        PathOpenTarget::Vscode => open_with_vscode(&path, line, column),
        PathOpenTarget::VisualStudio => open_with_visual_studio(&path),
        PathOpenTarget::Antigravity => open_with_antigravity(&path),
        PathOpenTarget::GithubDesktop => open_with_github_desktop(&path),
        PathOpenTarget::DefaultApp => open_default_path(&path),
        PathOpenTarget::FileExplorer => reveal_existing_path(&path),
        PathOpenTarget::Terminal => open_terminal(&path),
        PathOpenTarget::GitBash => open_git_bash(&path),
        PathOpenTarget::Wsl => open_wsl(&path),
    }
}

#[tauri::command]
pub async fn read_text_file(path: String) -> Result<String> {
    let path = existing_path(&path)?;
    read_text_file_with_limit(&path, MAX_TEXT_FILE_BYTES)
}

#[derive(Serialize)]
pub struct ProjectActionResult {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: i32,
}

#[tauri::command]
pub async fn run_project_action(cwd: String, command: String) -> Result<ProjectActionResult> {
    let command = command.trim();
    if command.is_empty() {
        return Err(Error::Other("project action command is empty".into()));
    }
    let root = std::path::Path::new(&cwd);
    if !root.is_dir() {
        return Err(Error::Other(format!("cwd not a directory: {cwd}")));
    }

    #[cfg(target_os = "windows")]
    let mut cmd = {
        let mut cmd = tokio::process::Command::new("cmd");
        cmd.arg("/C").arg(command);
        cmd
    };
    #[cfg(not(target_os = "windows"))]
    let mut cmd = {
        let mut cmd = tokio::process::Command::new("sh");
        cmd.arg("-lc").arg(command);
        cmd
    };

    cmd.current_dir(root)
        .env("CLAUDINAL_WORKTREE_PATH", &cwd)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    hide_tokio_window(&mut cmd);

    let output = cmd
        .output()
        .await
        .map_err(|e| Error::Other(format!("run project action: {e}")))?;
    Ok(ProjectActionResult {
        stdout: String::from_utf8_lossy(&output.stdout).to_string(),
        stderr: String::from_utf8_lossy(&output.stderr).to_string(),
        exit_code: output.status.code().unwrap_or(-1),
    })
}

/// Playwright 浏览器二进制存放目录（含 chromium/firefox/webkit 子目录）。
/// 标准路径见 https://playwright.dev/docs/browsers#managing-browser-binaries：
/// - Windows: `%USERPROFILE%\AppData\Local\ms-playwright`
/// - macOS:   `~/Library/Caches/ms-playwright`
/// - Linux:   `~/.cache/ms-playwright`
/// 用户可通过 `PLAYWRIGHT_BROWSERS_PATH` 覆盖；返回路径不保证存在。
fn playwright_browsers_default_path() -> Result<std::path::PathBuf> {
    let home = dirs::home_dir().ok_or_else(|| Error::Other("home dir not found".into()))?;
    #[cfg(target_os = "windows")]
    {
        Ok(home.join("AppData").join("Local").join("ms-playwright"))
    }
    #[cfg(target_os = "macos")]
    {
        Ok(home.join("Library").join("Caches").join("ms-playwright"))
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        Ok(home.join(".cache").join("ms-playwright"))
    }
}

#[derive(Serialize)]
pub struct PlaywrightInstallState {
    pub root_path: String,
    pub root_exists: bool,
    pub env_override: Option<String>,
    pub chromium: bool,
    pub firefox: bool,
    pub webkit: bool,
}

fn dir_has_prefix(root: &std::path::Path, prefix: &str) -> bool {
    let Ok(entries) = std::fs::read_dir(root) else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with(prefix) {
            return true;
        }
    }
    false
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyTestRequest {
    pub url: String,
    pub target: Option<String>,
    pub timeout_ms: Option<u64>,
}

#[derive(Serialize)]
pub struct ProxyTestResult {
    pub ok: bool,
    pub status: Option<u16>,
    pub latency_ms: u64,
    pub message: String,
}

/// 通过指定 proxy_url 直连一次目标 URL，返回耗时与 HTTP 状态。
/// proxy_url 形如 `http://user:pass@host:7890` / `socks5h://host:1080`。
/// target 留空走 https://api.anthropic.com（HEAD 请求，不消耗配额）。
#[tauri::command]
pub async fn test_proxy_connection(req: ProxyTestRequest) -> Result<ProxyTestResult> {
    let target = req
        .target
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("https://api.anthropic.com")
        .to_string();
    let timeout = std::time::Duration::from_millis(req.timeout_ms.unwrap_or(8_000));
    let proxy = reqwest::Proxy::all(&req.url)
        .map_err(|e| Error::Other(format!("invalid proxy url: {}", error_chain(&e))))?;
    let client = reqwest::Client::builder()
        .proxy(proxy)
        .timeout(timeout)
        .danger_accept_invalid_certs(false)
        .build()
        .map_err(|e| Error::Other(format!("http client: {}", error_chain(&e))))?;
    let start = std::time::Instant::now();
    match client
        .head(&target)
        .header("User-Agent", "Claudinal/0.1 proxy-test")
        .send()
        .await
    {
        Ok(resp) => {
            let latency = start.elapsed().as_millis() as u64;
            let status = resp.status();
            let ok = status.is_success()
                || status.is_redirection()
                || matches!(status.as_u16(), 401 | 403 | 404 | 405);
            Ok(ProxyTestResult {
                ok,
                status: Some(status.as_u16()),
                latency_ms: latency,
                message: if ok {
                    if status.is_success() || status.is_redirection() {
                        format!("连接成功 · HTTP {}", status.as_u16())
                    } else {
                        format!("连接成功，目标返回 HTTP {}", status.as_u16())
                    }
                } else {
                    format!("代理可达，但目标返回 HTTP {}", status.as_u16())
                },
            })
        }
        Err(e) => {
            let latency = start.elapsed().as_millis() as u64;
            Ok(ProxyTestResult {
                ok: false,
                status: None,
                latency_ms: latency,
                message: format!("失败：{}", error_chain(&e)),
            })
        }
    }
}

fn error_chain(err: &dyn std::error::Error) -> String {
    let mut message = err.to_string();
    let mut source = err.source();
    while let Some(err) = source {
        let detail = err.to_string();
        if !detail.is_empty() && !message.contains(&detail) {
            message.push_str(": ");
            message.push_str(&detail);
        }
        source = err.source();
    }
    message
}

#[tauri::command]
pub async fn detect_playwright_install() -> Result<PlaywrightInstallState> {
    let env_override = std::env::var("PLAYWRIGHT_BROWSERS_PATH").ok();
    let root = if let Some(path) = env_override.as_deref().filter(|s| !s.is_empty()) {
        std::path::PathBuf::from(path)
    } else {
        playwright_browsers_default_path()?
    };
    let root_exists = root.is_dir();
    let (chromium, firefox, webkit) = if root_exists {
        (
            dir_has_prefix(&root, "chromium"),
            dir_has_prefix(&root, "firefox"),
            dir_has_prefix(&root, "webkit"),
        )
    } else {
        (false, false, false)
    };
    Ok(PlaywrightInstallState {
        root_path: root.display().to_string(),
        root_exists,
        env_override,
        chromium,
        firefox,
        webkit,
    })
}

#[tauri::command]
pub async fn open_external(url: String) -> Result<()> {
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(Error::Other(format!("invalid url: {url}")));
    }
    #[cfg(target_os = "windows")]
    {
        let mut cmd = std::process::Command::new("cmd");
        cmd.args(["/c", "start", "", &url]);
        hide_std_window(&mut cmd);
        cmd.spawn().map_err(Error::from)?;
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(&url)
            .spawn()
            .map_err(Error::from)?;
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::process::Command::new("xdg-open")
            .arg(&url)
            .spawn()
            .map_err(Error::from)?;
    }
    Ok(())
}

/// 探测系统钥匙串是否可用。Linux 无 secret-service / DE 时返回 false，前端用来切降级。
#[tauri::command]
pub async fn keychain_available() -> bool {
    crate::keychain::is_available()
}

/// 写入 / 覆盖密钥；secret 为空字符串视作删除。
#[tauri::command]
pub async fn keychain_set(account: String, secret: String) -> Result<()> {
    crate::keychain::set(&account, &secret)
}

/// 读取密钥；不存在返回 None。
#[tauri::command]
pub async fn keychain_get(account: String) -> Result<Option<String>> {
    crate::keychain::get(&account)
}

/// 删除密钥；不存在视作成功（幂等）。
#[tauri::command]
pub async fn keychain_delete(account: String) -> Result<()> {
    crate::keychain::delete(&account)
}

#[tauri::command]
pub async fn auth_status() -> Result<crate::auth::AuthStatus> {
    crate::auth::auth_status().await
}

#[tauri::command]
pub async fn auth_logout() -> Result<String> {
    crate::auth::auth_logout().await
}

#[tauri::command]
pub async fn auth_start_login(
    login: State<'_, crate::auth::AuthLoginState>,
    use_console: Option<bool>,
) -> Result<()> {
    login.start_hidden(use_console.unwrap_or(false)).await
}

#[tauri::command]
pub async fn auth_cancel_login(login: State<'_, crate::auth::AuthLoginState>) -> Result<()> {
    login.cancel().await
}

#[tauri::command]
pub async fn auth_open_login_terminal(use_console: Option<bool>) -> Result<()> {
    crate::auth::open_login_terminal(use_console.unwrap_or(false))
}

#[tauri::command]
pub async fn collab_detect_providers(
    overrides: Option<Vec<crate::collab::providers::ProviderPathOverride>>,
    custom_acp_providers: Option<Vec<crate::collab::CustomAcpProviderConfig>>,
) -> Result<Vec<crate::collab::CollabProviderStatus>> {
    crate::collab::detect_providers_with_custom(overrides, custom_acp_providers).await
}

#[tauri::command]
pub async fn collab_detect_provider(
    provider: String,
    overrides: Option<Vec<crate::collab::providers::ProviderPathOverride>>,
    custom_acp_providers: Option<Vec<crate::collab::CustomAcpProviderConfig>>,
) -> Result<crate::collab::CollabProviderStatus> {
    crate::collab::detect_provider_with_custom(provider, overrides, custom_acp_providers).await
}

#[tauri::command]
pub async fn collab_probe_acp_provider(
    provider: String,
    overrides: Option<Vec<crate::collab::providers::ProviderPathOverride>>,
    custom_acp_providers: Option<Vec<crate::collab::CustomAcpProviderConfig>>,
) -> Result<crate::collab::CollabProviderStatus> {
    crate::collab::probe_acp_provider_status(provider, overrides, custom_acp_providers).await
}

#[tauri::command]
pub async fn collab_open_provider_login(
    provider: String,
    overrides: Option<Vec<crate::collab::providers::ProviderPathOverride>>,
) -> Result<()> {
    crate::collab::open_provider_login_terminal(&provider, overrides)
}

#[tauri::command]
pub async fn collab_list_swarms(
    broker: State<'_, crate::collab::CollabBroker>,
    cwd: Option<String>,
) -> Result<Vec<crate::collab::SwarmSession>> {
    broker.list_swarms(cwd.as_deref()).await
}

#[tauri::command]
pub async fn collab_read_swarm(
    broker: State<'_, crate::collab::CollabBroker>,
    swarm_id: String,
) -> Result<crate::collab::SwarmSession> {
    broker.read_swarm(&swarm_id).await
}

#[tauri::command]
pub async fn collab_create_swarm(
    broker: State<'_, crate::collab::CollabBroker>,
    req: crate::collab::CollabCreateSwarmRequest,
) -> Result<crate::collab::SwarmSession> {
    broker.create_swarm(req).await
}

#[tauri::command]
pub async fn collab_add_worker(
    broker: State<'_, crate::collab::CollabBroker>,
    req: crate::collab::CollabAddWorkerRequest,
    settings: Option<crate::collab::CollabRuntimeSettings>,
) -> Result<crate::collab::SwarmSession> {
    broker.add_worker(req, settings).await
}

#[tauri::command]
pub async fn collab_send_worker(
    broker: State<'_, crate::collab::CollabBroker>,
    req: crate::collab::CollabSendWorkerRequest,
    settings: Option<crate::collab::CollabRuntimeSettings>,
) -> Result<crate::collab::SwarmSession> {
    broker.send_to_worker(req, settings).await
}

#[tauri::command]
pub async fn collab_post_board(
    broker: State<'_, crate::collab::CollabBroker>,
    req: crate::collab::CollabPostBoardRequest,
    settings: Option<crate::collab::CollabRuntimeSettings>,
) -> Result<crate::collab::BoardMessage> {
    broker.post_board(req, settings).await
}

#[tauri::command]
pub async fn collab_cancel_worker(
    broker: State<'_, crate::collab::CollabBroker>,
    swarm_id: String,
    worker_name: String,
) -> Result<crate::collab::SwarmSession> {
    broker.cancel_worker(&swarm_id, &worker_name).await
}

#[tauri::command]
pub async fn collab_close_worker(
    broker: State<'_, crate::collab::CollabBroker>,
    swarm_id: String,
    worker_name: String,
    cleanup_worktree: Option<bool>,
) -> Result<crate::collab::SwarmSession> {
    broker
        .close_worker(&swarm_id, &worker_name, cleanup_worktree.unwrap_or(false))
        .await
}

#[tauri::command]
pub async fn collab_set_worker_config(
    broker: State<'_, crate::collab::CollabBroker>,
    swarm_id: String,
    worker_name: String,
    config_id: String,
    value: String,
    settings: Option<crate::collab::CollabRuntimeSettings>,
) -> Result<crate::collab::SwarmSession> {
    broker
        .set_worker_config(&swarm_id, &worker_name, &config_id, &value, settings)
        .await
}

#[tauri::command]
pub async fn collab_resolve_permission(
    broker: State<'_, crate::collab::CollabBroker>,
    swarm_id: String,
    request_id: String,
    option_id: Option<String>,
    cancelled: Option<bool>,
) -> Result<crate::collab::SwarmSession> {
    broker
        .resolve_permission(
            &swarm_id,
            &request_id,
            option_id.as_deref(),
            cancelled.unwrap_or(false),
        )
        .await
}

#[tauri::command]
pub async fn collab_verify_swarm(
    broker: State<'_, crate::collab::CollabBroker>,
    req: crate::collab::CollabVerifySwarmRequest,
) -> Result<crate::collab::SwarmSession> {
    broker.verify_swarm(req).await
}

#[tauri::command]
pub async fn collab_delete_swarm(
    broker: State<'_, crate::collab::CollabBroker>,
    swarm_id: String,
    discard_worktrees: Option<bool>,
) -> Result<Option<Vec<String>>> {
    broker
        .delete_swarm(&swarm_id, discard_worktrees.unwrap_or(false))
        .await
}

#[tauri::command]
pub async fn collab_list_flows(cwd: Option<String>) -> Result<Vec<crate::collab::CollabFlow>> {
    crate::collab::store::list_flows(cwd.as_deref())
}

#[tauri::command]
pub async fn claude_capabilities(
    manager: State<'_, Manager>,
    refresh: Option<bool>,
) -> Result<crate::proc::capabilities::CliCapabilities> {
    manager.refresh_capabilities(refresh.unwrap_or(false)).await
}

#[tauri::command]
pub async fn claude_installations(
    manager: State<'_, Manager>,
) -> Result<crate::proc::capabilities::CliInstallations> {
    manager.installations().await
}

#[tauri::command]
pub async fn select_claude_installation(
    manager: State<'_, Manager>,
    path: Option<String>,
) -> Result<()> {
    manager.select_installation(path).await
}

#[tauri::command]
pub fn claude_runtime_diagnostics(
    manager: State<'_, Manager>,
) -> crate::proc::diagnostics::RuntimeDiagnostics {
    manager.diagnostics()
}
