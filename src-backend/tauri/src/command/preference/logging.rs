use logging::LogEntry;

#[tauri::command]
pub fn get_logs() -> Vec<LogEntry> {
    logging::get_logs()
}
