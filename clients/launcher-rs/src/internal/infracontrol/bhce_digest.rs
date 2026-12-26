use std::hint::black_box;
use std::path::Path;
use std::sync::LazyLock;

use argon2::{Algorithm, Argon2, Params, Version};
use base64::Engine as _;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
use regex::Regex;

use super::Error;
use super::cgroup::bhce_cgroup_memory_available;
use super::error::wrap;
use super::memory::available_memory;

const DIGEST_LENGTH: usize = 16;
const SAFETY_MARGIN: u64 = 256 * 1024 * 1024;

static PARAMETERS: LazyLock<Result<Regex, regex::Error>> =
    LazyLock::new(|| Regex::new(r"^m=([0-9]+),t=([0-9]+),p=([0-9]+)$"));

/// Go's `base64.StdEncoding`: padding is required, stray trailing bits are not
/// an error.
const STANDARD: GeneralPurpose = GeneralPurpose::new(
    &base64::alphabet::STANDARD,
    GeneralPurposeConfig::new()
        .with_decode_allow_trailing_bits(true)
        .with_decode_padding_mode(DecodePaddingMode::RequireCanonical),
);

struct DigestParameters {
    memory: u32,
    iterations: u32,
    threads: u8,
}

/// Reports how many bytes this process may still allocate.
pub type FreeMemory = fn() -> Result<u64, Error>;

/// Checks `secret` against the persisted BloodHound v9.2.2 auth secret, not
/// against the startup-only default admin setting. Unknown formats are rejected.
pub fn verify_bhce_admin_digest(
    method: &str,
    encoded: &str,
    secret: &str,
    free_memory: FreeMemory,
) -> Result<(), Error> {
    if method != "argon2" {
        return Err(Error::new("unsupported BHCE admin digest method"));
    }
    let parts: Vec<&str> = encoded.split('$').collect();
    let ["", "argon2id", "v=19", parameters, salt, expected] = parts[..] else {
        return Err(Error::new("invalid BHCE admin digest"));
    };
    let parameters = parse_parameters(parameters)?;
    let salt = decode(salt).ok_or_else(|| Error::new("invalid BHCE admin digest salt"))?;
    let expected =
        decode(expected).ok_or_else(|| Error::new("invalid BHCE admin digest length"))?;
    if free_memory()? < u64::from(parameters.memory) * 1024 + SAFETY_MARGIN {
        return Err(Error::new(
            "not enough free memory to verify BHCE admin credential safely",
        ));
    }
    let actual = derive(&parameters, secret, &salt)?;
    if !constant_time_equal(&actual, &expected) {
        return Err(Error::new(
            "BHCE admin password does not match its persisted account; refusing ad activation",
        ));
    }
    Ok(())
}

fn parse_parameters(text: &str) -> Result<DigestParameters, Error> {
    let captures = PARAMETERS
        .as_ref()
        .ok()
        .and_then(|re| re.captures(text))
        .ok_or_else(|| Error::new("invalid BHCE admin digest parameters"))?;
    let invalid = |name: &str| Error::new(format!("invalid BHCE admin {name} parameter"));
    let memory: u32 = captures[1].parse().map_err(|_| invalid("memory"))?;
    let iterations: u32 = captures[2].parse().map_err(|_| invalid("iteration"))?;
    let threads: u8 = captures[3].parse().map_err(|_| invalid("thread"))?;
    let safe =
        (8..=10 * 1024 * 1024).contains(&memory) && (1..=20).contains(&iterations) && threads != 0;
    if !safe {
        return Err(Error::new("unsafe BHCE admin digest parameters"));
    }
    Ok(DigestParameters {
        memory,
        iterations,
        threads,
    })
}

fn decode(text: &str) -> Option<[u8; DIGEST_LENGTH]> {
    // Go's decoder skips line breaks inside the text.
    let text: String = text.chars().filter(|c| !matches!(c, '\r' | '\n')).collect();
    STANDARD.decode(text).ok()?.try_into().ok()
}

/// The least of the host's available memory and what this cgroup has left.
pub fn free_memory() -> Result<u64, Error> {
    let mut free = available_memory().map_err(|error| {
        wrap(
            "cannot measure free memory for BHCE admin verification",
            error,
        )
    })?;
    if cfg!(target_os = "linux") {
        let cgroup_free = bhce_cgroup_memory_available(
            Path::new("/sys/fs/cgroup"),
            Path::new("/proc/self/cgroup"),
            Path::new("/proc/self/mountinfo"),
        )
        .map_err(|error| {
            wrap(
                "cannot measure cgroup memory for BHCE admin verification",
                error,
            )
        })?;
        free = free.min(cgroup_free);
    }
    Ok(free)
}

fn derive(
    parameters: &DigestParameters,
    secret: &str,
    salt: &[u8],
) -> Result<[u8; DIGEST_LENGTH], Error> {
    let cannot = |error: argon2::Error| wrap("cannot derive BHCE admin digest", error);
    let params = Params::new(
        parameters.memory,
        parameters.iterations,
        parameters.threads.into(),
        Some(DIGEST_LENGTH),
    )
    .map_err(cannot)?;
    let mut derived = [0; DIGEST_LENGTH];
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(secret.as_bytes(), salt, &mut derived)
        .map_err(cannot)?;
    Ok(derived)
}

fn constant_time_equal(left: &[u8; DIGEST_LENGTH], right: &[u8; DIGEST_LENGTH]) -> bool {
    let difference = left
        .iter()
        .zip(right)
        .fold(0, |seen, (a, b)| black_box(seen | (a ^ b)));
    difference == 0
}
