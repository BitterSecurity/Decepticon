# Local environment files

[environment.json](environment.json) records how the launcher reads a file
with `LoadEnv` and how the TUI reads the same file for its model picker with
Node 24. Each input is synthetic. Expected maps contain only fixture keys.
Never include a real environment file or a dump of the process environment.

For portable values, use one assignment per line, quote values containing
a hash, put comments on separate lines and omit the shell export prefix.
The launcher removes matching outer quotes but keeps inline comments and
literal escape sequences. Node interprets unquoted hashes as comments and
expands escaped newlines in double quotes.

The launcher returns file entries. The TUI overlays its process environment
on file entries, including explicit empty overrides. This comparison covers
local reads only. It does not describe shell execution or Compose expansion.
Without `DECEPTICON_COMPOSE_ENV_FILE`, the TUI reads `.env` under
`DECEPTICON_HOME` (or `/decepticon-home` when unset). An explicit Compose file
path takes precedence over that home path. A missing selected file leaves only
the process environment.
