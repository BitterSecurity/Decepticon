use super::flags::{sorted, usages};
use super::{Chain, Command, Flag};

const NAME_WIDTH: usize = 11;

impl Command {
    fn has_available_children(&self) -> bool {
        self.children.iter().any(Command::is_available)
    }

    fn is_available(&self) -> bool {
        let shown = !self.hidden && self.name() != "help";
        shown && (self.run.is_some() || self.has_available_children())
    }

    /// Whether the help and the completions name the command.
    pub(super) fn is_listed(&self) -> bool {
        self.is_available() || self.name() == "help"
    }

    fn list_children(&self) -> String {
        let children = self.children();
        let widths = children.iter().map(|child| child.name().len());
        let width = widths.max().unwrap_or(0).max(NAME_WIDTH);
        let rows = children.iter().filter(|child| child.is_listed());
        let rows = rows.map(|child| format!("\n  {:width$} {}", child.name(), child.short));
        format!("\n\nAvailable Commands:{}", rows.collect::<String>())
    }
}

impl Chain<'_> {
    pub fn help(&self) -> String {
        let command = self.command();
        let text = match command.long.as_str() {
            "" => command.short.trim_end(),
            long => long.trim_end(),
        };
        let usage = match command.run.is_some() || !command.children.is_empty() {
            true => self.usage(),
            false => String::new(),
        };
        match text {
            "" => usage,
            text => format!("{text}\n\n{usage}"),
        }
    }

    fn use_line(&self) -> String {
        let command = self.command();
        let parents = Chain(self.0[..self.0.len() - 1].to_vec());
        let line = format!("{} {}", parents.path(), command.usage);
        match command.plain_use_line {
            true => line,
            false => line.trim_start().to_string() + " [flags]",
        }
    }

    fn usage(&self) -> String {
        let command = self.command();
        let path = self.path();
        let has_children = command.has_available_children();
        let mut text = "Usage:".to_string();
        if command.run.is_some() {
            text += &format!("\n  {}", self.use_line());
        }
        if has_children {
            text += &format!("\n  {path} [command]");
        }
        if !command.aliases.is_empty() {
            let names: Vec<&str> = command.names().collect();
            text += &format!("\n\nAliases:\n  {}", names.join(", "));
        }
        if !command.example.is_empty() {
            text += &format!("\n\nExamples:\n{}", command.example);
        }
        if has_children {
            text += &command.list_children();
        }
        text += &self.flag_tables();
        if has_children {
            text += &format!(
                "\n\nUse \"{path} [command] --help\" for more information about a command."
            );
        }
        text + "\n"
    }

    fn flag_tables(&self) -> String {
        let builtin = self.builtin_flags();
        let table = |title: &str, flags: Vec<&Flag>| match flags.is_empty() {
            true => String::new(),
            false => format!("\n\n{title}:\n{}", usages(&flags).trim_end()),
        };
        let local = sorted(self.local_flags().chain(&builtin));
        table("Flags", local) + &table("Global Flags", sorted(self.inherited_flags()))
    }
}
