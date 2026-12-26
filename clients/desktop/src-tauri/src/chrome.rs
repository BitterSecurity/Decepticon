use tauri::{Theme, WebviewWindow};

#[tauri::command]
pub fn workspace_chrome(
    window: WebviewWindow,
    show: bool,
    dark: bool,
    _back: bool,
    _forward: bool,
) -> Result<(), String> {
    let apply = || -> tauri::Result<()> {
        if !show {
            window.set_theme(None)?;
            #[cfg(windows)]
            window.set_decorations(true)?;
            return Ok(());
        }
        let theme = if dark { Theme::Dark } else { Theme::Light };
        window.set_theme(Some(theme))?;
        #[cfg(windows)]
        if window.is_decorated()? {
            window.set_decorations(false)?;
        }
        Ok(())
    };
    apply().map_err(|_| "The desktop window chrome could not update.".into())
}