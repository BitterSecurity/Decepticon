use crate::internal::platform::go::{self, Result};

/// The service credentials of a new launcher-managed installation.
///
/// The BloodHound CE values are made along with the others, so that no
/// installation falls back to the public Compose defaults.
#[derive(Clone)]
pub struct InstallationSecrets {
    pub litellm_master_key: String,
    pub litellm_salt_key: String,
    /// Authenticates clients of the local agent API.
    pub quantum_api_token: String,
    pub postgres_password: String,
    pub neo4j_password: String,
    pub bhce_postgres_password: String,
    pub bhce_neo4j_password: String,
    pub bhce_default_admin_password: String,
    pub bhce_jwt_signing_key: String,
}

/// Makes an independent credential for every service that would otherwise
/// inherit a public development default.
pub fn new_installation_secrets() -> Result<InstallationSecrets> {
    let master = generate("LiteLLM master key", 32)?;
    let salt = generate("LiteLLM salt key", 32)?;
    let admin = generate("BHCE default admin password", 16)?;
    Ok(InstallationSecrets {
        litellm_master_key: format!("sk-{master}"),
        litellm_salt_key: format!("sk-{salt}"),
        quantum_api_token: new_quantum_api_token()?,
        postgres_password: generate("Postgres password", 24)?,
        neo4j_password: generate("Neo4j password", 32)?,
        bhce_postgres_password: generate("BHCE Postgres password", 24)?,
        bhce_neo4j_password: generate("BHCE Neo4j password", 32)?,
        // BloodHound's password policy wants mixed classes and a symbol.
        bhce_default_admin_password: format!("Bhce-{admin}-9!"),
        bhce_jwt_signing_key: generate("BHCE JWT signing key", 32)?,
    })
}

pub fn new_quantum_api_token() -> Result<String> {
    generate("Quantum API token", 32)
}

fn generate(what: &str, byte_length: usize) -> Result<String> {
    go::random_hex(byte_length).map_err(|err| {
        err.wrap("read operating-system randomness")
            .wrap(format!("generate {what}"))
    })
}
