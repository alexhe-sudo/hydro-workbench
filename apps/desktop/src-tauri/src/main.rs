#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod commands;
mod state;

use hydro_host::client::HydroServerClient;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tauri::{Emitter, Manager};
use tauri_plugin_dialog::{DialogExt, MessageDialogKind};

struct BridgeStop(Arc<AtomicBool>);

fn spawn_server_bridge(
    client: Arc<HydroServerClient>,
    app_handle: tauri::AppHandle,
) -> Arc<AtomicBool> {
    let stop = Arc::new(AtomicBool::new(false));

    let status_client = Arc::clone(&client);
    let status_handle = app_handle.clone();
    let status_stop = Arc::clone(&stop);
    drop(tauri::async_runtime::spawn_blocking(move || {
        while !status_stop.load(Ordering::Acquire) {
            let status = status_client.connection_info();
            let _ = status_handle.emit("hydro://server-status", &status);
            for _ in 0..10 {
                if status_stop.load(Ordering::Acquire) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }));

    let event_client = Arc::clone(&client);
    let event_handle = app_handle;
    let event_stop = Arc::clone(&stop);
    drop(tauri::async_runtime::spawn_blocking(move || {
        while !event_stop.load(Ordering::Acquire) {
            let stop_flag = Arc::clone(&event_stop);
            let _ = event_client.stream_events_until(stop_flag, |event| {
                let _ = event_handle.emit("hydro://server-event", &event);
            });
            if event_stop.load(Ordering::Acquire) {
                break;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    }));
    stop
}

fn main() {
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| match state::AppState::initialize() {
            Ok(app_state) => {
                let client = Arc::clone(&app_state.client);
                app.manage(app_state);
                let stop = spawn_server_bridge(client, app.handle().clone());
                app.manage(BridgeStop(stop));
                Ok(())
            }
            Err(err) => {
                eprintln!("Hydro-Workbench 初始化失败: {err}");
                let log_path = std::env::temp_dir().join("hydro-workbench-startup-error.log");
                let _ = std::fs::write(&log_path, format!("Hydro-Workbench 初始化失败:\n{err}\n"));
                app.dialog()
                    .message(format!(
                        "Hydro-Workbench 初始化失败：\n{err}\n\n错误日志已写入：{}",
                        log_path.display()
                    ))
                    .title("Hydro-Workbench 启动错误")
                    .kind(MessageDialogKind::Error)
                    .blocking_show();
                Err(std::io::Error::other(err).into())
            }
        })
        .invoke_handler(tauri::generate_handler![
            commands::get_bootstrap_info,
            commands::list_projects,
            commands::create_project_from_inp,
            commands::list_scenario_tree,
            commands::get_scenario_network_view,
            commands::get_network_meta,
            commands::get_network_geometry,
            commands::get_result_meta,
            commands::get_result_slice,
            commands::get_result_series,
            commands::get_scenario_cost,
            commands::preview_scenario_patch,
            commands::branch_scenario,
            commands::run_scenario,
            commands::cancel_scenario_run,
            commands::compare_scenarios,
            commands::preview_report,
            commands::export_report_docx,
            commands::export_report_pdf,
            commands::compare_observations,
            commands::open_path_in_explorer,
            commands::get_server_status,
            commands::sync_events_since,
            commands::optimize_scenario,
            commands::get_project_constraints,
            commands::confirm_project_constraint,
            commands::revoke_project_constraint,
            commands::supersede_project_constraint,
            commands::list_pending_ai_patches,
            commands::approve_ai_patch,
            commands::reject_ai_patch,
            commands::list_patch_drafts,
            commands::search_standards,
            commands::resolve_run_rule_evidence,
            commands::install_sample_standards_pack,
            commands::list_project_memory,
            commands::propose_project_memory,
            commands::review_project_memory,
            commands::list_project_evidence,
            commands::import_project_evidence,
            commands::review_project_evidence,
            commands::create_import_session,
            commands::add_import_source,
            commands::get_import_status,
            commands::list_import_layers,
            commands::set_import_mapping,
            commands::set_import_crs,
            commands::analyze_import,
            commands::list_import_issues,
            commands::get_import_geometry,
            commands::preview_import_repairs,
            commands::apply_import_repairs,
            commands::undo_import_repair,
            commands::list_import_remaps,
            commands::review_import_dependencies,
            commands::preview_import_export,
            commands::commit_import,
            commands::cancel_import,
        ])
        .build(tauri::generate_context!())
        .expect("error while building Hydro-Workbench desktop application");
    app.run(|app_handle, event| {
        if let tauri::RunEvent::Exit = event
            && let Some(stop) = app_handle.try_state::<BridgeStop>()
        {
            stop.0.store(true, Ordering::Release);
        }
    });
}

#[cfg(test)]
mod p0_j_ipc_tests;

#[cfg(test)]
mod phase_0d3_ipc;

#[cfg(test)]
mod phase_0d5_ipc;
