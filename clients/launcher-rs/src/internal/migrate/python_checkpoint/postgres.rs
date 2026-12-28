//! Starts the stack's Postgres, but only the one whose data the user already
//! has: a changed Compose configuration must not hide an existing database.

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::engine;
use crate::internal::infracontrol::gofs::eval_symlinks;
use crate::internal::infracontrol::{compose_project_name, user_compose_override_file};
use crate::internal::migrate::Ctx;
use crate::internal::platform::go::{self, Command, Context, Error, Result, quote};
use crate::internal::platform::gojson::{self, go_struct};

const DATA: &str = "/var/lib/postgresql/data";
const PORT: &str = "5432/tcp";

go_struct! {
    struct Model {
        services: BTreeMap<String, ServiceModel> = "Services", "services";
        volumes: BTreeMap<String, Volume> = "Volumes", "volumes";
    }
}
go_struct! {
    struct ServiceModel {
        volumes: Vec<MountModel> = "Volumes", "volumes";
    }
}
go_struct! {
    struct MountModel {
        kind: String = "Type", "type";
        source: String = "Source", "source";
        target: String = "Target", "target";
    }
}
go_struct! {
    struct Volume {
        name: String = "Name", "name";
    }
}
go_struct! {
    struct Container {
        config: Config = "Config", "Config";
        host: HostConfig = "HostConfig", "HostConfig";
        state: State = "State", "State";
        network: NetworkSettings = "NetworkSettings", "NetworkSettings";
        mounts: Vec<Mount> = "Mounts", "Mounts";
    }
}
go_struct! {
    struct Config {
        labels: BTreeMap<String, String> = "Labels", "Labels";
    }
}
go_struct! {
    struct HostConfig {
        ports: BTreeMap<String, Vec<Binding>> = "PortBindings", "PortBindings";
    }
}
go_struct! {
    struct NetworkSettings {
        ports: BTreeMap<String, Vec<Binding>> = "Ports", "Ports";
    }
}
go_struct! {
    struct State {
        running: bool = "Running", "Running";
    }
}
go_struct! {
    struct Binding {
        ip: String = "HostIP", "HostIp";
        port: String = "HostPort", "HostPort";
    }
}
go_struct! {
    struct Mount {
        kind: String = "Type", "Type";
        name: String = "Name", "Name";
        source: String = "Source", "Source";
        destination: String = "Destination", "Destination";
    }
}

/// Where the configured Postgres keeps its data.
enum Storage {
    Volume(String),
    Bind(PathBuf),
}

fn fail<T>(message: impl Into<String>) -> Result<T> {
    Err(Error::new(message))
}

/// The Postgres service of the installation's Compose project.
struct Service<'a, 'b> {
    ctx: &'a Ctx<'b>,
    engine: String,
    compose_file: PathBuf,
    port: i64,
}

/// Returns once `is_ready` and the answer comes from the configured container.
pub(super) fn start(ctx: &Ctx, port: i64, is_ready: &dyn Fn() -> bool) -> Result<()> {
    let engine = engine().ok_or_else(|| {
        Error::new("postgres is not reachable and no container runtime is available")
    })?;
    let compose_file = ctx.home.join("docker-compose.yml");
    std::fs::metadata(&compose_file).map_err(|err| {
        Error::file("stat", &compose_file, &err).wrap("postgres Compose file is unavailable")
    })?;
    let service = Service {
        ctx,
        engine,
        compose_file,
        port,
    };
    let storage = service.storage()?;
    let ids = service.ids();
    let ids = ids.map_err(|err| err.wrap("inspect postgres Compose service"))?;
    match ids.as_slice() {
        [] => service.create(&storage, is_ready)?,
        [id] => {
            let running = service.verify(id, &storage)?;
            if is_ready() {
                if running {
                    return service.verify_ready(id);
                }
                return fail(
                    "reachable postgres endpoint does not belong to the configured Compose container",
                );
            }
            if !running {
                service.launch(Command::new(&service.engine, &["start", id]))?;
            }
        }
        _ => {
            return fail("multiple postgres Compose containers; review storage before migration");
        }
    }
    service.wait(&storage, is_ready)
}

impl Service<'_, '_> {
    fn compose(&self, command: &[&str]) -> Command {
        let project = compose_project_name();
        let file = self.compose_file.to_string_lossy();
        let env = self.ctx.env_path.to_string_lossy();
        let changes = user_compose_override_file(&self.compose_file);
        let changes = changes.map(|path| path.to_string_lossy().into_owned());
        let mut args = vec!["compose", "-p", &project, "-f", &file, "--env-file", &env];
        if let Some(changes) = &changes {
            args.extend(["-f", changes]);
        }
        args.extend(command);
        Command::new(&self.engine, &args).dir(&self.ctx.home)
    }

    /// The containers of the service, stopped ones too.
    fn ids(&self) -> Result<Vec<String>> {
        let listed = output(self.compose(&["ps", "-a", "-q", "postgres"]))?;
        Ok(words(&listed))
    }

    fn launch(&self, command: Command) -> Result<()> {
        let output = command.combined_output(&Context::background());
        output.result.map_err(|err| {
            let text = String::from_utf8_lossy(&output.stdout);
            Error::new(format!("start postgres: {err}: {}", text.trim()))
        })
    }

    fn create(&self, storage: &Storage, is_ready: &dyn Fn() -> bool) -> Result<()> {
        if is_ready() {
            return fail(
                "reachable postgres endpoint has no container in the configured Compose project",
            );
        }
        self.refuse_orphaned_volume(storage)?;
        self.launch(self.compose(&["up", "-d", "postgres"]))
    }

    fn wait(&self, storage: &Storage, is_ready: &dyn Fn() -> bool) -> Result<()> {
        let ids = self.ids().unwrap_or_default();
        let [id] = ids.as_slice() else {
            return fail("cannot verify started postgres Compose container");
        };
        if !self.verify(id, storage)? {
            return fail("postgres Compose container did not remain running");
        }
        let deadline = Instant::now() + Duration::from_secs(45);
        while Instant::now() < deadline {
            if is_ready() {
                return self.verify_ready(id);
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        fail("postgres did not become ready")
    }

    /// Checks again, because the container may have changed while it started.
    fn verify_ready(&self, id: &str) -> Result<()> {
        if self.ids().unwrap_or_default() != [id] {
            return fail("postgres Compose container changed before migration");
        }
        if !self.verify(id, &self.storage()?)? {
            return fail("postgres Compose container stopped before migration");
        }
        Ok(())
    }

    /// A removed container can leave its data volume behind. Starting with
    /// other storage must not hide those records.
    fn refuse_orphaned_volume(&self, storage: &Storage) -> Result<()> {
        let name = format!("{}_postgres_data", compose_project_name());
        if matches!(storage, Storage::Volume(used) if *used == name) {
            return Ok(());
        }
        let list = ["volume", "ls", "--format", "{{.Name}}"];
        let listed = output(Command::new(&self.engine, &list))
            .map_err(|err| err.wrap("list postgres data volumes"))?;
        if !words(&listed).contains(&name) {
            return Ok(());
        }
        let found = output(Command::new(&self.engine, &["volume", "inspect", &name]))
            .map_err(|err| err.wrap("verify existing postgres data volume"))?;
        go_struct! {
            struct Found {
                name: String = "Name", "Name";
            }
        }
        match gojson::unmarshal::<Vec<Found>>(&found).as_deref() {
            Ok([volume]) if volume.name == name => fail(format!(
                "existing default postgres data volume {} is not configured; review storage before migration",
                quote(&name)
            )),
            _ => fail("cannot verify existing postgres data volume"),
        }
    }

    fn storage(&self) -> Result<Storage> {
        let model = output(self.compose(&["config", "--format", "json"]))
            .map_err(|err| err.wrap("render postgres Compose storage"))?;
        let mut model: Model =
            gojson::unmarshal(&model).map_err(|err| err.wrap("decode postgres Compose storage"))?;
        let service = model.services.remove("postgres").unwrap_or_default();
        let mut mounts = service.volumes.into_iter().filter(|m| m.target == DATA);
        let mount = mounts.next().unwrap_or_default();
        if !mount.kind.is_empty() && mounts.next().is_some() {
            return fail("multiple postgres data mounts in Compose configuration");
        }
        match mount.kind.as_str() {
            "volume" => {
                let volume = model.volumes.remove(&mount.source).unwrap_or_default();
                if volume.name.is_empty() {
                    return fail("postgres data volume name is unavailable");
                }
                Ok(Storage::Volume(volume.name))
            }
            "bind" => {
                let source = go::clean(Path::new(&mount.source));
                if !eval_symlinks(&source).is_ok_and(|real| real == source) {
                    return fail("postgres data bind path is missing or contains a symlink");
                }
                Ok(Storage::Bind(source))
            }
            kind => fail(format!(
                "missing or unsupported postgres data mount type {}",
                quote(kind)
            )),
        }
    }

    /// Whether the container runs. Fails unless it has the configured settings,
    /// storage and port.
    fn verify(&self, id: &str, storage: &Storage) -> Result<bool> {
        let hash = self.config_hash()?;
        let container = output(Command::new(&self.engine, &["inspect", id]))
            .map_err(|err| err.wrap("inspect postgres container"))?;
        let container = gojson::unmarshal::<Vec<Container>>(&container).ok();
        let Some([container]) = container.as_deref() else {
            return fail("cannot verify postgres container identity");
        };
        let label = container
            .config
            .labels
            .get("com.docker.compose.config-hash");
        if label != Some(&hash) {
            return fail(
                "postgres Compose configuration changed; review existing database storage before migration",
            );
        }
        container.check_storage(storage)?;
        if !container.exposes(&self.port.to_string()) {
            return fail("postgres Compose container does not expose the configured loopback port");
        }
        Ok(container.state.running)
    }

    /// Compose stores this hash of its settings on each container.
    fn config_hash(&self) -> Result<String> {
        let shown = output(self.compose(&["config", "--hash", "postgres"]))
            .map_err(|err| err.wrap("render postgres Compose configuration"))?;
        let hash = match words(&shown).as_slice() {
            [service, hash] if service == "postgres" && hash.len() == 64 => hash.clone(),
            _ => return fail("cannot verify postgres Compose configuration hash"),
        };
        match hash.bytes().find(|byte| !byte.is_ascii_hexdigit()) {
            None => Ok(hash),
            Some(byte) => fail(format!(
                "invalid postgres Compose configuration hash: encoding/hex: invalid byte: U+{byte:04X} '{}'",
                char::from(byte)
            )),
        }
    }
}

impl Container {
    /// The hash leaves out the real name of a volume, so that a changed
    /// external volume has to be noticed here.
    fn check_storage(&self, storage: &Storage) -> Result<()> {
        let mut mounts = self.mounts.iter().filter(|m| m.destination == DATA);
        let empty = Mount::default();
        let mount = mounts.next().unwrap_or(&empty);
        if !mount.kind.is_empty() && mounts.next().is_some() {
            return fail("multiple postgres data mounts on existing container");
        }
        match (mount.kind.as_str(), storage) {
            ("volume", Storage::Volume(name)) if mount.name == *name => Ok(()),
            ("volume", Storage::Volume(_)) => {
                fail("postgres data volume changed; review existing storage before migration")
            }
            ("bind", Storage::Bind(source)) => {
                if eval_symlinks(Path::new(&mount.source)).is_ok_and(|real| real == *source) {
                    return Ok(());
                }
                fail("postgres data bind path cannot be verified against the existing container")
            }
            _ => fail("postgres data mount type changed; review existing storage before migration"),
        }
    }

    fn exposes(&self, port: &str) -> bool {
        let ports = if self.state.running {
            &self.network.ports
        } else {
            &self.host.ports
        };
        let local =
            |ip: IpAddr| ip.to_canonical().is_loopback() || ip.to_canonical().is_unspecified();
        ports.get(PORT).is_some_and(|bindings| {
            bindings.iter().any(|binding| {
                binding.port == port
                    && (binding.ip.is_empty() || binding.ip.parse().is_ok_and(local))
            })
        })
    }
}

fn output(command: Command) -> Result<Vec<u8>> {
    let output = command.output(&Context::background());
    output.result.map(|()| output.stdout)
}

fn words(text: &[u8]) -> Vec<String> {
    let text = String::from_utf8_lossy(text);
    text.split_whitespace().map(str::to_owned).collect()
}
