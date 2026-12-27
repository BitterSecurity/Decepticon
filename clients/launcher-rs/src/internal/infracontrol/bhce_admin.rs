use super::bhce_digest::verify_bhce_admin_digest;
use super::error::wrap;
use super::gostd::unquote;
use super::{Context, DockerComposeBackend, Error};
use crate::internal::config;

pub(super) const LEGACY_BHCE_ADMIN_PASSWORD: &str = "DecepticonBhceLocal2026!";

const ADMIN_PASSWORD_KEY: &str = "BHCE_DEFAULT_ADMIN_PASSWORD";
const DIGEST_LIMIT: usize = 1024;
const CONTAINER_ENV_LIMIT: usize = 65536;

const ADMIN_DIGEST_SQL: &str = "SELECT LEFT(s.digest_method, 32) || '|' || LEFT(s.digest, 512) \
FROM public.auth_secrets s JOIN public.users u ON u.id = s.user_id \
WHERE u.principal_name = :'admin_principal' LIMIT 2;\n";

fn is_published(password: &str) -> bool {
    password.is_empty() || password == LEGACY_BHCE_ADMIN_PASSWORD
}

impl DockerComposeBackend {
    fn load_env(&self) -> Result<config::Env, Error> {
        config::load_env(&self.env_file).map_err(|error| Error::new(error.to_string()))
    }

    /// Returns the admin password to activate BHCE with. An existing account must
    /// match the configured secret; a new installation never starts with the
    /// published default.
    pub(super) fn prepare_bhce_admin_for_activation(&self, ctx: &Context) -> Result<String, Error> {
        let env = self
            .load_env()
            .map_err(|error| wrap("read BHCE configuration", error))?;
        let current = env.get(ADMIN_PASSWORD_KEY).map_or("", |value| value.trim());
        let probed = match &self.probe_bhce_installation {
            Some(probe) => probe(ctx),
            None => self.has_bhce_installation(ctx),
        };
        let installed = probed.map_err(|error| {
            wrap(
                "cannot verify BHCE admin installation; refusing ad activation",
                error,
            )
        })?;
        if installed {
            self.verify_existing_admin(ctx, current)?;
            return Ok(current.to_owned());
        }
        if !is_published(current) {
            return Ok(current.to_owned());
        }
        self.replace_published_admin()
    }

    fn verify_existing_admin(&self, ctx: &Context, current: &str) -> Result<(), Error> {
        if is_published(current) {
            return Err(Error::new(
                "BHCE admin credential is absent or published; refusing ad activation. \
                 Changing .env alone does not rotate an existing account",
            ));
        }
        let (method, digest) = self.bhce_admin_digest(ctx).map_err(|error| {
            wrap(
                "cannot verify persisted BHCE admin; refusing ad activation",
                error,
            )
        })?;
        verify_bhce_admin_digest(&method, &digest, current, self.free_memory)
    }

    fn replace_published_admin(&self) -> Result<String, Error> {
        let secrets = config::new_installation_secrets()
            .map_err(|error| wrap("generate BHCE admin credential", error))?;
        let password = secrets.bhce_default_admin_password;
        config::set_env_key(&self.env_file, ADMIN_PASSWORD_KEY, &password)
            .map_err(|error| wrap("persist BHCE admin credential", error))?;
        Ok(password)
    }

    /// Runs one query through psql in the postgres container. `variables` are
    /// bound by psql, never spliced into the SQL.
    fn run_psql(
        &self,
        ctx: &Context,
        database: &str,
        variables: &[String],
        sql: &str,
    ) -> Result<Vec<u8>, Error> {
        let mut args = self.base_args();
        args.extend(
            [
                "exec",
                "-T",
                "postgres",
                "psql",
                "-X",
                "-v",
                "ON_ERROR_STOP=1",
                "--username",
                "decepticon",
                "--dbname",
                database,
                "-t",
                "-A",
            ]
            .map(str::to_owned),
        );
        args.extend_from_slice(variables);
        if let Some(runner) = &self.run_bhce_query {
            return runner(ctx, &args, sql);
        }
        let answer = self.command(&args)?.stdin_bytes(sql).combined_output(ctx);
        answer.result.map(|()| answer.stdout)
    }

    fn query_installation(
        &self,
        ctx: &Context,
        database: &str,
        variables: &[String],
        sql: &str,
    ) -> Result<bool, Error> {
        let answer = self
            .run_psql(ctx, database, variables, &format!("{sql}\n"))
            .map_err(|error| wrap("query BHCE installation state", error))?;
        match String::from_utf8_lossy(&answer).trim() {
            "t" => Ok(true),
            "f" => Ok(false),
            _ => Err(Error::new("unexpected BHCE installation state response")),
        }
    }

    pub(super) fn has_bhce_installation(&self, ctx: &Context) -> Result<bool, Error> {
        let env = self.load_env()?;
        let db = config::get(&env, "BHCE_POSTGRES_DB", "bloodhound");
        let query = |database: &str, sql: &str| self.query_installation(ctx, database, &[], sql);
        let bound = ["-v".to_owned(), format!("bhce_db={db}")];
        let exists = "SELECT EXISTS (SELECT 1 FROM pg_database WHERE datname = :'bhce_db')";
        if !self.query_installation(ctx, "litellm", &bound, exists)? {
            return Ok(false);
        }
        if query(
            &db,
            "SELECT to_regclass('public.installations') IS NOT NULL",
        )? && query(&db, "SELECT EXISTS (SELECT 1 FROM public.installations)")?
        {
            return Ok(true);
        }
        if !query(&db, "SELECT to_regclass('public.users') IS NOT NULL")? {
            return Ok(false);
        }
        query(&db, "SELECT EXISTS (SELECT 1 FROM public.users)")
    }

    /// The digest method and digest of the one persisted admin account.
    fn bhce_admin_digest(&self, ctx: &Context) -> Result<(String, String), Error> {
        let env = self.load_env()?;
        let db = config::get(&env, "BHCE_POSTGRES_DB", "bloodhound");
        let principal = config::get(&env, "BHCE_DEFAULT_ADMIN_USERNAME", "admin");
        let bound = ["-v".to_owned(), format!("admin_principal={principal}")];
        let answer = self.run_psql(ctx, &db, &bound, ADMIN_DIGEST_SQL)?;
        if answer.len() > DIGEST_LIMIT {
            return Err(Error::new("BHCE admin digest response is too large"));
        }
        let answer = String::from_utf8_lossy(&answer);
        let row = answer.trim();
        if row.contains('\n') {
            return Err(Error::new("expected one BHCE admin account"));
        }
        match row.split_once('|') {
            Some((method, digest)) if !method.is_empty() && !digest.is_empty() => {
                Ok((method.to_owned(), digest.to_owned()))
            }
            _ => Err(Error::new("missing BHCE admin digest")),
        }
    }

    /// Refuses to activate a container that would recreate its admin account on
    /// the next start.
    pub(super) fn reject_persisted_bhce_recreate(&self, ctx: &Context) -> Result<(), Error> {
        let mut args = self.base_args();
        args.extend(["ps", "-aq", "bhce"].map(str::to_owned));
        let listed = self.command(&args)?.output(ctx);
        listed.result.map_err(|error| {
            wrap(
                "cannot inspect existing BHCE container; refusing ad activation",
                error,
            )
        })?;
        let listed = String::from_utf8_lossy(&listed.stdout);
        let mut ids = listed.split_whitespace();
        let Some(id) = ids.next() else {
            return Ok(());
        };
        if ids.next().is_some() {
            return Err(Error::new(
                "ambiguous BHCE containers; refusing ad activation",
            ));
        }
        if bhce_recreate_enabled(&self.container_env(ctx, id)?) {
            return Err(Error::new(
                "existing BHCE container has one-time admin recreation enabled; refusing ad activation",
            ));
        }
        Ok(())
    }

    /// The container's environment. It holds secrets, so it stays in memory and
    /// never appears in an error.
    fn container_env(&self, ctx: &Context, id: &str) -> Result<Vec<String>, Error> {
        let format = r#"{{range .Config.Env}}{{printf "%q\n" .}}{{end}}"#;
        let args = ["inspect", "--format", format, id].map(str::to_owned);
        let inspected = self.engine_command(&args)?.output(ctx);
        inspected.result.map_err(|error| {
            wrap(
                "cannot inspect BHCE reset state; refusing ad activation",
                error,
            )
        })?;
        if inspected.stdout.len() > CONTAINER_ENV_LIMIT {
            return Err(Error::new(
                "BHCE container environment is too large; refusing ad activation",
            ));
        }
        String::from_utf8_lossy(&inspected.stdout)
            .trim()
            .split('\n')
            .map(|line| {
                unquote(line)
                    .ok_or_else(|| Error::new("ambiguous BHCE reset state; refusing ad activation"))
            })
            .collect()
    }
}

/// Whether any entry asks BHCE to recreate its admin. Only an explicit `false`
/// is off, whatever the case of the name.
pub(super) fn bhce_recreate_enabled<S: AsRef<str>>(entries: &[S]) -> bool {
    entries.iter().any(|entry| {
        let (key, value) = match entry.as_ref().split_once('=') {
            Some((key, value)) => (key, Some(value)),
            None => (entry.as_ref(), None),
        };
        key.eq_ignore_ascii_case("bhe_recreate_default_admin")
            && !value.is_some_and(|value| value.trim().eq_ignore_ascii_case("false"))
    })
}
