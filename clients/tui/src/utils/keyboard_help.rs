//! The shortcut reference shown by `?`, `/shortcuts` and `/help`.

pub const KEYBOARD_HELP: [&str; 10] = [
    "Keyboard shortcuts",
    "Enter send · Shift+Enter / Alt+Enter / Ctrl+J newline · \\ then Enter newline",
    "↑/↓ history or multiline movement · ←/→ move · Home/End line start/end",
    "Ctrl+←/→ / Alt+B/F move by word · Backspace/Delete remove a character",
    "Ctrl/Alt+Backspace delete previous word · Ctrl+Delete / Alt+D delete next word",
    "Ctrl+A/E line start/end · Ctrl+K/U cut to line end/start · Ctrl+W cut previous token",
    "Ctrl+Y paste last cut · Ctrl+_ undo · Ctrl+R search history · Ctrl+G external editor",
    "Tab complete · Alt+P model picker · Ctrl+O transcript · ? show/hide this help",
    "Esc close menu/search first; otherwise pause active run · send a follow-up to continue · /resume sessions",
    "Ctrl+C pause; twice cancel · idle Ctrl+C clear/exit · empty Ctrl+D twice exit",
];
