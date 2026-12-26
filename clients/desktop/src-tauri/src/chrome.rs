use tauri::{Theme, WebviewWindow, window::Color};

fn habitat_background(atmosphere: &str, dark: bool) -> Color {
    match atmosphere {
        "dusk" => Color(0xC4, 0xC0, 0xBC, 255),
        "night" => Color(0x0B, 0x0B, 0x0B, 255),
        "day" => Color(0xE8, 0xE8, 0xE8, 255),
        _ if dark => Color(0x0B, 0x0B, 0x0B, 255),
        _ => Color(0xE8, 0xE8, 0xE8, 255),
    }
}

#[tauri::command]
pub fn workspace_chrome(
    window: WebviewWindow,
    show: bool,
    dark: bool,
    _back: bool,
    _forward: bool,
    atmosphere: Option<String>,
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
        window.set_background_color(Some(habitat_background(
            atmosphere.as_deref().unwrap_or(""),
            dark,
        )))?;
        #[cfg(windows)]
        if window.is_decorated()? {
            window.set_decorations(false)?;
        }
        Ok(())
    };
    apply().map_err(|_| "The desktop window chrome could not update.".into())
}
