use tauri::AppHandle;

// Belldandy Desktop disables upstream auto-update polling so official Hoshi releases never overwrite the fork.
#[tauri::command]
pub async fn check_update(_app: AppHandle) -> Result<Option<String>, String> {
    Ok(None)
}

#[tauri::command]
pub async fn install_update(_app: AppHandle) -> Result<(), String> {
    Ok(())
}
