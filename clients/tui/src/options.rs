//! Command line flags, which are other ways to set the environment.

use crate::env::Env;

/// The session named after `--resume`, `-r` or `--resume=`.
fn session(args: &[String]) -> Option<Option<String>> {
    let is_flag = |arg: &String| arg == "--resume" || arg == "-r" || arg.starts_with("--resume=");
    let index = args.iter().position(is_flag)?;
    let id = match args[index].strip_prefix("--resume=") {
        Some(id) => Some(id),
        None => args
            .get(index + 1)
            .map(String::as_str)
            .filter(|next| !next.starts_with('-')),
    };
    Some(id.filter(|id| !id.is_empty()).map(Into::into))
}

pub fn apply(args: &[String], env: &Env) {
    let has = |flag: &str| args.iter().any(|arg| arg == flag);
    if has("--continue") {
        env.set("DECEPTICON_RESUME_LATEST", "true");
    }
    match session(args) {
        Some(Some(id)) => env.set("DECEPTICON_THREAD_ID", id),
        Some(None) => env.set("DECEPTICON_RESUME_PICKER", "true"),
        None => {}
    }
    if has("--no-alt-screen") {
        env.set("DECEPTICON_TUI", "inline");
    }
    if has("--no-mouse") {
        env.set("DECEPTICON_MOUSE", "0");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn applied(args: &[&str]) -> Vec<(String, String)> {
        let env = Env::default();
        let args: Vec<String> = args.iter().map(|arg| (*arg).into()).collect();
        apply(&args, &env);
        env.pairs()
    }

    #[test]
    fn sets_what_each_flag_stands_for() {
        let thread = |id: &str| vec![("DECEPTICON_THREAD_ID".to_owned(), id.to_owned())];
        let picker = [("DECEPTICON_RESUME_PICKER".to_owned(), "true".to_owned())];
        assert_eq!(applied(&["x"]), []);
        assert_eq!(applied(&["--resume", "abc"]), thread("abc"));
        assert_eq!(applied(&["-r", "abc", "--resume=no"]), thread("abc"));
        assert_eq!(applied(&["--resume=abc"]), thread("abc"));
        for args in [
            &["--resume"][..],
            &["-r", "--x"],
            &["--resume="],
            &["-r", ""],
        ] {
            assert_eq!(applied(args), picker, "{args:?}");
        }
        let flags = applied(&["--continue", "--no-alt-screen", "--no-mouse"]);
        let expected = [
            ("DECEPTICON_RESUME_LATEST", "true"),
            ("DECEPTICON_TUI", "inline"),
            ("DECEPTICON_MOUSE", "0"),
        ];
        assert_eq!(flags.len(), 3);
        for (name, value) in expected {
            assert!(flags.contains(&(name.into(), value.into())), "{name}");
        }
    }
}
