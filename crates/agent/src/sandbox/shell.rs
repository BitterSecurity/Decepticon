//! Shell argument quoting for commands sent to the sandbox daemon.

pub(crate) fn shell_quote(value: &str) -> String {
    if !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_/@%+=:,.-".contains(&byte))
    {
        return value.into();
    }
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}
