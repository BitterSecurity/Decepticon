//! Undoes what the installation script adds to the start files of shells:
//!
//! ```text
//! # decepticon
//! export PATH="$HOME/.local/bin:$PATH"      # bash and zsh
//! fish_add_path $HOME/.local/bin            # fish
//! ```

use std::path::Path;

use crate::internal::platform::go;

const FILES: [&str; 4] = [".bashrc", ".profile", ".zshrc", ".config/fish/config.fish"];

pub(super) fn clean() {
    let Ok(home) = go::user_home_dir() else {
        return;
    };
    for file in FILES {
        clean_file(&go::join(&[&home, Path::new(file)]));
    }
}

/// Changes nothing without the marker line, so that lines about the same
/// directory that the user wrote stay.
pub(super) fn clean_file(path: &Path) {
    let Ok(content) = go::read_file(path) else {
        return;
    };
    let Ok(lines) = go::scan_lines(&content) else {
        return;
    };
    if let Some(kept) = without_block(&lines) {
        let mut content = kept.join(&b'\n');
        content.push(b'\n');
        // The line does no harm if it stays.
        let _ = go::write_file(path, &content, 0o644);
    }
}

fn without_block<'a>(lines: &[&'a [u8]]) -> Option<Vec<&'a [u8]>> {
    let mut kept: Vec<&[u8]> = Vec::new();
    let mut at = 0;
    while let Some(line) = lines.get(at) {
        let next = lines.get(at + 1);
        if trimmed(line) != "# decepticon" || !next.is_some_and(|next| adds_path(next)) {
            kept.push(line);
            at += 1;
            continue;
        }
        // The script puts an empty line before the block.
        kept.pop_if(|line| trimmed(line).is_empty());
        at += 2;
    }
    (kept.len() < lines.len()).then_some(kept)
}

fn trimmed(line: &[u8]) -> String {
    String::from_utf8_lossy(line).trim().to_string()
}

fn adds_path(line: &[u8]) -> bool {
    let line = trimmed(line);
    let adds = line.starts_with("export PATH=") || line.starts_with("fish_add_path ");
    adds && line.contains(".local/bin")
}
