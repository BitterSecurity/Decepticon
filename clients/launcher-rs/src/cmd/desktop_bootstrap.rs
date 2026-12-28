use crate::internal::config::{self, Env};
use crate::internal::migrate;
use crate::internal::platform::go::Result;

/// Creates the service configuration for a first start from the desktop app.
/// The key of the model provider is never part of it.
pub fn bootstrap_desktop_env() -> Result<()> {
    if config::env_exists() {
        return Ok(());
    }
    let secrets = config::new_installation_secrets()
        .map_err(|err| err.wrap("generate service credentials"))?;
    let values = Env::from(
        [
            ("DECEPTICON_MODEL_PROFILE", "eco".to_owned()),
            ("DECEPTICON_TELEMETRY", "off".to_owned()),
            ("LANGSMITH_TRACING", "false".to_owned()),
            ("LITELLM_MASTER_KEY", secrets.litellm_master_key),
            ("LITELLM_SALT_KEY", secrets.litellm_salt_key),
            ("DECEPTICON_QUANTUM_API_TOKEN", secrets.quantum_api_token),
            ("POSTGRES_PASSWORD", secrets.postgres_password),
            ("NEO4J_PASSWORD", secrets.neo4j_password),
            ("BHCE_POSTGRES_PASSWORD", secrets.bhce_postgres_password),
            ("BHCE_NEO4J_PASSWORD", secrets.bhce_neo4j_password),
            (
                "BHCE_DEFAULT_ADMIN_PASSWORD",
                secrets.bhce_default_admin_password,
            ),
            ("BHCE_JWT_SIGNING_KEY", secrets.bhce_jwt_signing_key),
        ]
        .map(|(key, value)| (key.to_owned(), value)),
    );
    config::write_env_from_embed(config::env_path(), &values)
        .map_err(|err| err.wrap("write private service config"))?;
    migrate::mark_acked(&config::decepticon_home(), migrate::TELEMETRY_POLICY_ID)
        .map_err(|err| err.wrap("record telemetry setting"))
}

#[cfg(test)]
mod tests {
    use super::bootstrap_desktop_env;
    use crate::internal::platform::testenv::TestEnv;

    #[test]
    fn the_service_settings_are_private_and_hold_no_model_key() {
        let home = tempfile::tempdir().unwrap();
        let key = "test-key-with-enough-characters";
        let mut env = TestEnv::lock();
        env.set("DECEPTICON_HOME", home.path())
            .set("DECEPTICON_DESKTOP_API_KEY", key);
        bootstrap_desktop_env().unwrap();

        let path = home.path().join(".env");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains(key));
        for setting in [
            "DECEPTICON_TELEMETRY=off",
            "LANGSMITH_TRACING=false",
            "DECEPTICON_MODEL_PROFILE=eco",
            "LITELLM_MASTER_KEY=sk-",
            "DECEPTICON_QUANTUM_API_TOKEN=",
            "POSTGRES_PASSWORD=",
            "BHCE_JWT_SIGNING_KEY=",
        ] {
            assert!(text.contains(setting), "missing {setting}");
        }
        assert!(!text.contains("\nBHCE_NEO4J_PASSWORD=\n"));
        assert!(!text.contains("\nDECEPTICON_QUANTUM_API_TOKEN=\n"));

        std::fs::write(&path, "USER_SETTING=keep\n").unwrap();
        bootstrap_desktop_env().unwrap();
        let kept = std::fs::read_to_string(&path).unwrap();
        assert_eq!(kept, "USER_SETTING=keep\n");
    }
}
