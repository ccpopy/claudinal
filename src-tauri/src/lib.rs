mod api_proxy;
mod app_paths;
mod auth;
mod buddy;
mod child_process;
mod collab;
mod commands;
mod computer_use;
mod error;
mod fs_atomic;
mod keychain;
mod local_daemon;
mod network_proxy;
mod oauth_reset;
mod oauth_reset_ledger;
mod oauth_usage;
mod permission_mcp;
mod plugins;
mod proc;
mod review_diff;
mod review_snapshot;
mod session;
mod startup;

use tauri::{
    webview::{PageLoadEvent, WebviewWindowBuilder},
    Manager,
};

#[cfg(target_os = "windows")]
fn updater_builder() -> tauri_plugin_updater::Builder {
    let builder = tauri_plugin_updater::Builder::new();
    let Ok(exe) = std::env::current_exe() else {
        return builder;
    };
    let Some(dir) = exe.parent() else {
        return builder;
    };
    // NSIS `/D=` must be the last installer argument. The updater plugin appends
    // builder-level args after config-level args, so this pins updates to the
    // currently running install directory, including custom directories.
    builder.installer_arg(format!("/D={}", dir.display()))
}

#[cfg(not(target_os = "windows"))]
fn updater_builder() -> tauri_plugin_updater::Builder {
    tauri_plugin_updater::Builder::new()
}

pub fn run_permission_mcp_server() -> error::Result<()> {
    permission_mcp::run_stdio_mcp_server()
}

pub fn run_collab_mcp_server() -> error::Result<()> {
    collab::run_stdio_mcp_server()
}

pub fn run_computer_use_mcp_server() -> error::Result<()> {
    computer_use::run_mcp_stdio()
}

pub fn run_computer_use_window_worker() -> error::Result<()> {
    computer_use::run_window_worker()
}

pub fn run() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
                tracing_subscriber::EnvFilter::new("info,claudecli_desktop_lib=debug")
            }),
        )
        .with_target(false)
        .init();

    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            tracing::info!("another app launch received; activating existing window");
            startup::focus_existing_window(app);
        }))
        .plugin(tauri_plugin_process::init())
        .plugin(updater_builder().build())
        .register_uri_scheme_protocol(startup::PROTOCOL, |_ctx, _request| startup::response())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .manage(proc::Manager::new())
        .manage(auth::AuthLoginState::new())
        .manage(permission_mcp::PermissionMcpBridge::new())
        .manage(collab::CollabBroker::new())
        .manage(session::WatcherState::new())
        .on_page_load(|webview, payload| {
            if webview.label() != "splash" || payload.event() != PageLoadEvent::Finished {
                return;
            }

            tracing::info!("startup splash loaded; scheduling main window creation");
            let app = webview.app_handle().clone();
            if app.get_webview_window("main").is_some() {
                tracing::debug!("main window already exists");
                return;
            }

            let Some(config) = app
                .config()
                .app
                .windows
                .iter()
                .find(|window| window.label == "main")
                .cloned()
            else {
                tracing::error!("main window config not found");
                return;
            };

            tauri::async_runtime::spawn(async move {
                tokio::task::yield_now().await;
                let app_for_main_thread = app.clone();
                if let Err(err) = app.run_on_main_thread(move || {
                    tracing::info!("creating main window");
                    match WebviewWindowBuilder::from_config(&app_for_main_thread, &config)
                        .and_then(|builder| builder.build())
                    {
                        Ok(_) => tracing::info!("main window created"),
                        Err(err) => tracing::error!("failed to create main window: {err}"),
                    }
                }) {
                    tracing::error!("failed to schedule main window creation: {err}");
                }
            });
        })
        .setup(|app| {
            computer_use::init(app.handle().clone())?;
            app.state::<collab::CollabBroker>()
                .init(app.handle().clone());
            // 后台回收上次运行残留的审查快照临时目录（崩溃 / 直接关窗会泄漏）
            std::thread::spawn(commands::cleanup_stale_review_snapshots);
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            startup::frontend_ready,
            buddy::get_buddy_bones,
            commands::app_runtime_info,
            commands::detect_claude_cli,
            commands::claude_cli_version_info,
            commands::install_claude_cli,
            commands::update_claude_cli,
            commands::run_claude_cli_package_manager_upgrade,
            commands::claude_workspace_trust_info,
            commands::trust_claude_workspace,
            commands::spawn_session,
            computer_use::computer_use_status,
            computer_use::computer_use_install_driver,
            computer_use::computer_use_set_driver_path,
            computer_use::computer_use_list_apps,
            computer_use::computer_use_set_enabled,
            computer_use::computer_use_set_foreground_keys,
            computer_use::computer_use_request_app,
            computer_use::computer_use_respond,
            computer_use::computer_use_revoke_app,
            computer_use::computer_use_take_back,
            commands::claude_capabilities,
            commands::claude_installations,
            commands::select_claude_installation,
            commands::claude_runtime_diagnostics,
            local_daemon::local_daemon_status,
            local_daemon::read_local_daemon_tasks,
            local_daemon::read_local_daemon_logs,
            commands::resolve_permission_request,
            commands::send_user_message,
            commands::send_skill_invocation,
            commands::stop_session,
            commands::generate_session_title,
            commands::interrupt_session,
            commands::detect_effort_levels,
            commands::get_session_runtime_settings,
            commands::apply_session_runtime_settings,
            commands::get_session_context_usage,
            commands::preview_session_rewind,
            commands::rewind_session_files,
            commands::create_dir,
            commands::scratch_default_dir,
            commands::path_exists,
            commands::resolve_local_path,
            commands::default_workspace_root,
            commands::list_dir,
            commands::list_project_sessions,
            commands::find_session_input_receipts,
            commands::list_recent_sessions_all,
            commands::git_worktree_status,
            commands::worktree_diff,
            commands::review_snapshot_start,
            commands::review_snapshot_freeze,
            commands::review_snapshot_finish,
            commands::review_snapshot_cancel,
            commands::git_branch_list,
            commands::git_checkout_branch,
            commands::git_worktree_list,
            commands::git_suggest_worktree_path,
            commands::git_create_worktree,
            commands::git_remove_worktree,
            commands::normalize_proxy_url_for_http_client,
            commands::github_cli_status,
            commands::read_session_transcript,
            commands::read_subagent_transcript_chunk,
            commands::delete_session_jsonl,
            commands::truncate_session_transcript,
            commands::read_session_sidecar,
            commands::write_session_sidecar,
            commands::patch_session_sidecar,
            commands::watch_sessions,
            commands::unwatch_sessions,
            commands::list_files,
            commands::claude_settings_path_for,
            commands::read_claude_settings,
            commands::write_claude_settings,
            commands::claude_mcp_path_for,
            commands::read_claude_json_mcp_configs,
            commands::write_claude_json_mcp_config,
            commands::read_claude_mcp_config,
            commands::write_claude_mcp_config,
            commands::claude_md_path_for,
            commands::read_claude_md,
            commands::write_claude_md,
            commands::read_claude_oauth_token,
            commands::fetch_oauth_usage,
            oauth_reset::consume_claude_usage_reset,
            commands::fetch_provider_models,
            commands::scan_global_usage,
            commands::scan_activity_heatmap,
            commands::search_sessions,
            commands::session_index_diagnostics,
            commands::rebuild_session_index,
            commands::open_path,
            commands::reveal_path,
            commands::available_path_open_targets,
            commands::open_path_with,
            commands::read_text_file,
            commands::run_project_action,
            commands::open_external,
            commands::detect_playwright_install,
            commands::test_proxy_connection,
            commands::write_text_file,
            commands::keychain_available,
            commands::keychain_set,
            commands::keychain_get,
            commands::keychain_delete,
            commands::auth_status,
            commands::auth_logout,
            commands::auth_start_login,
            commands::auth_cancel_login,
            commands::auth_open_login_terminal,
            commands::collab_detect_providers,
            commands::collab_detect_provider,
            commands::collab_probe_acp_provider,
            commands::collab_open_provider_login,
            commands::collab_list_swarms,
            commands::collab_read_swarm,
            commands::collab_create_swarm,
            commands::collab_add_worker,
            commands::collab_send_worker,
            commands::collab_post_board,
            commands::collab_cancel_worker,
            commands::collab_close_worker,
            commands::collab_set_worker_config,
            commands::collab_resolve_permission,
            commands::collab_verify_swarm,
            commands::collab_delete_swarm,
            commands::collab_list_flows,
            plugins::list_installed_plugins,
            plugins::list_marketplaces,
            plugins::list_skills,
            plugins::expand_skill_command,
            plugins::install_builtin_skill,
            plugins::install_skill_from_path,
            plugins::run_plugin_command,
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|app, event| {
            if matches!(
                event,
                tauri::RunEvent::ExitRequested { .. } | tauri::RunEvent::Exit
            ) {
                computer_use::revoke_all(app, "application_shutdown");
                app.state::<collab::CollabBroker>().shutdown_sync();
                app.state::<proc::Manager>().shutdown();
            }
        });
}
