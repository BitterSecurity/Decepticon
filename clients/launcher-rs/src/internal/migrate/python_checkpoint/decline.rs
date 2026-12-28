//! Ties a "no" to the database that it was about. With another one, the user
//! may not know which history a start would open.

use super::target::Target;
use super::{DECLINED_ID, has_marker};
use crate::internal::migrate::Ctx;
use crate::internal::platform::go::{Error, Result};

const BINDING: &str = "python-checkpoint-declined-target-2026-12:";
/// The place of the database's number while there is no database.
const ABSENT: &str = "absent";

pub(super) fn is_binding(id: &str) -> bool {
    id.starts_with(BINDING)
}

/// The configured Postgres, its database for the copy, and its storage.
struct Identity {
    cluster: String,
    database: String,
    storage: String,
}

impl Identity {
    fn read(ctx: &Ctx) -> Result<Self> {
        let target = Target::started(ctx, "cannot inspect Quantum target identity")?;
        let (cluster, database) = target.identity()?;
        let storage = target.storage_digest(ctx)?;
        Ok(Self {
            cluster,
            database,
            storage,
        })
    }

    fn binding(&self, database: &str) -> String {
        format!("{BINDING}{}:{database}:{}", self.cluster, self.storage)
    }
}

fn is_filled(ctx: &Ctx) -> Result<bool> {
    Target::started(ctx, "cannot inspect existing Quantum target")?.is_filled()
}

/// Records the "no", which a target with contents does not allow.
pub(super) fn record(ctx: &mut Ctx) -> Result<()> {
    if is_filled(ctx)? {
        return Err(Error::new(
            "Quantum checkpoint target has existing tables; choose Yes to verify it before recording a decision",
        ));
    }
    let identity = Identity::read(ctx)?;
    let binding = identity.binding(&identity.database);
    ctx.acks.replace(&[DECLINED_ID, &binding], is_binding)
}

/// Whether a copy was begun although the user declined it. Fails if the
/// database may be another one than at the time of the "no".
///
/// Older versions recorded a "no" without the database. Then it still counts
/// for an empty one, but nobody knows who filled one that is not empty.
pub(super) fn is_contradicted(ctx: &Ctx) -> Result<bool> {
    let is_bound = ctx.acks.entries.keys().any(|id| is_binding(id));
    if !Target::new(ctx)?.has_state(ctx)? {
        if is_bound {
            return Err(Error::new(
                "Quantum target storage recorded at the decline is unavailable; restore it before starting",
            ));
        }
        return Ok(false);
    }
    if has_marker(ctx)? {
        return Ok(true);
    }
    let is_filled = is_filled(ctx)?;
    if !is_filled && !is_bound {
        return Ok(false);
    }
    let identity = Identity::read(ctx)?;
    // The first start after the "no" creates the database.
    let is_same = [identity.database.as_str(), ABSENT]
        .iter()
        .any(|database| ctx.acked(&identity.binding(database)));
    if is_same {
        return Ok(false);
    }
    Err(Error::new(if is_bound {
        "Quantum target storage differs from the recorded decline; preserve both stores and review issue #1254 before starting"
    } else {
        "historical decline has an ambiguous nonempty Quantum target without provenance; preserve both stores and review issue #1254 before starting"
    }))
}
