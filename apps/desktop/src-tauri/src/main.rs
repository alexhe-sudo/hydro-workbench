#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod commands;
mod state;

use tauri::Manager;
use tauri_plugin_dialog::{DialogExt, MessageDialogKind};

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| match state::AppState::initialize() {
            Ok(app_state) => {
                app.manage(app_state);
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
            commands::get_scenario_cost,
            commands::preview_scenario_patch,
            commands::branch_scenario,
            commands::run_scenario,
            commands::compare_scenarios,
            commands::preview_report,
            commands::export_report_docx,
            commands::open_path_in_explorer,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Hydro-Workbench desktop application");
}
