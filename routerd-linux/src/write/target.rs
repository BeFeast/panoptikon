//! The files of the write adapter below its root directory.
//!
//! | Path | Content | Survives a reboot |
//! |---|---|---|
//! | `/etc/unbound/panoptikon-routerd/<digest>/` | Artifact for DNS | Yes |
//! | `/etc/panoptikon-routerd/dnsmasq/<digest>/` | Artifact for DHCP | Yes |
//! | `/etc/panoptikon-routerd/nftables/<digest>/` | Artifact for firewall and NAT | Yes |
//! | `/run/systemd/system/<unit>.d/90-panoptikon-routerd.conf` | The switch: which artifact the daemon reads | **No** |
//! | `/run/panoptikon-routerd/services/<resource>` | Which artifact the daemon has loaded | No |
//!
//! An artifact is the configuration file, the section it was made from and a manifest with the
//! SHA-256 of both. Its name is the digest of the manifest. Unbound may read only below
//! `/etc/unbound` and `/var/lib/unbound` under the AppArmor profile of Debian, so its artifacts
//! are there. An artifact that nothing points to does nothing.
//!
//! The switch is one file on tmpfs, so replacing it is atomic, and a reboot forgets a change
//! that nobody has confirmed. The configuration of the platform is never touched: without the
//! switch the unit reads that one again.

use std::collections::BTreeMap;
use std::fs::{self, DirBuilder, File, OpenOptions, Permissions};
use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};

use routerd_engine::canonical::{sha256, to_canonical};
use routerd_protocol::common::{ResourceKind, Sha256};
use routerd_protocol::desired_state::{Resources, Section};
use routerd_protocol::{ErrorCode, ProtocolError};
use serde::{Deserialize, Serialize};

use super::command::{ConfigPath, Daemon};
use super::render;

const FORMAT: u32 = 1;
pub(super) const SECTION: &str = "section.json";
const MANIFEST: &str = "manifest.json";
/// More than the largest document.
const MAX_FILE: u64 = 64 * 1024 * 1024;
/// Prefix of a directory that is not complete.
const PARTIAL: &str = ".partial-";
/// Prefix of a directory with a file to check. The number of the process follows.
const SCRATCH: &str = "check-";
/// In place of a digest, while the daemon may run anything.
const UNSETTLED: &str = "unsettled";
/// Directory for the PID file, which systemd makes.
const DNSMASQ_RUNTIME: &str = "panoptikon-dnsmasq";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Manifest {
    format: u32,
    resource: ResourceKind,
    files: BTreeMap<String, Sha256>,
}

impl Manifest {
    pub(super) fn text(
        resource: ResourceKind,
        files: &BTreeMap<String, String>,
    ) -> Result<String, ProtocolError> {
        let mut digests = BTreeMap::new();
        for (name, text) in files {
            digests.insert(name.clone(), sha256(text.as_bytes())?);
        }
        to_canonical(&Self {
            format: FORMAT,
            resource,
            files: digests,
        })
    }

    pub(super) fn read(
        directory: &Path,
        digest: &Sha256,
        resource: ResourceKind,
        names: &[&str],
    ) -> Option<BTreeMap<String, String>> {
        let manifest = read(&directory.join(MANIFEST)).ok()??;
        if sha256(manifest.as_bytes()).ok()? != *digest {
            return None;
        }
        let manifest: Self = serde_json::from_str(&manifest).ok()?;
        if manifest.format != FORMAT
            || manifest.resource != resource
            || manifest.files.len() != names.len()
        {
            return None;
        }
        let mut files = BTreeMap::new();
        for &name in names {
            let expected = manifest.files.get(name)?;
            let text = read(&directory.join(name)).ok()??;
            if sha256(text.as_bytes()).ok()? != *expected {
                return None;
            }
            files.insert(name.to_owned(), text);
        }
        Some(files)
    }
}

/// Compiled form of one section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Artifact {
    daemon: Daemon,
    digest: Sha256,
    /// Without the manifest.
    files: BTreeMap<String, String>,
    manifest: String,
}

/// The section of a daemon alone, if the document manages it.
pub(super) fn managed_section(resources: &Resources, daemon: Daemon) -> Option<Resources> {
    let mut only = Resources::default();
    let managed = match daemon {
        Daemon::Dns => {
            only.dns_resolver = resources.dns_resolver.clone();
            matches!(only.dns_resolver, Some(Section::Managed(_)))
        }
        Daemon::Dhcp => {
            only.dhcp_v4 = resources.dhcp_v4.clone();
            matches!(only.dhcp_v4, Some(Section::Managed(_)))
        }
    };
    managed.then_some(only)
}

impl Artifact {
    /// `None` if the document does not manage the resource. The same section always gives the
    /// same artifact.
    pub fn compile(daemon: Daemon, resources: &Resources) -> Result<Option<Self>, ProtocolError> {
        let Some(section) = managed_section(resources, daemon) else {
            return Ok(None);
        };
        let config = match (daemon, &section.dns_resolver, &section.dhcp_v4) {
            (Daemon::Dns, Some(Section::Managed(dns)), _) => render::unbound(dns)?,
            (Daemon::Dhcp, _, Some(Section::Managed(dhcp))) => render::dnsmasq(dhcp)?,
            _ => return Ok(None),
        };
        let files = BTreeMap::from([
            (daemon.config_name().to_owned(), config),
            (SECTION.to_owned(), to_canonical(&section)?),
        ]);
        let manifest = Manifest::text(daemon.kind(), &files)?;
        Ok(Some(Self {
            daemon,
            digest: sha256(manifest.as_bytes())?,
            manifest,
            files,
        }))
    }

    pub fn digest(&self) -> &Sha256 {
        &self.digest
    }

    /// The file that the daemon reads.
    pub fn config(&self) -> &str {
        &self.files[self.daemon.config_name()]
    }
}

/// Which artifact a daemon has loaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Loaded {
    /// It never had one, or was handed back.
    Never,
    /// Somebody stopped in the middle of a change.
    Unsettled,
    Artifact(Sha256),
}

/// Where a daemon reads its configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Switch {
    /// The configuration of the platform.
    Off,
    Artifact(Sha256),
    /// The file has something else in it.
    Unknown,
}

fn failed(what: &str, error: &io::Error) -> ProtocolError {
    ProtocolError::new(ErrorCode::ApplyFailed, format!("{what}: {}", error.kind()))
}

/// Create the directories that are missing, each one durable in its parent. The daemons read
/// them as other users, whatever the umask of this process is.
fn make_directory(path: &Path) -> io::Result<()> {
    if path.is_dir() {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        make_directory(parent)?;
        match DirBuilder::new().mode(0o755).create(path) {
            Ok(()) => fs::set_permissions(path, Permissions::from_mode(0o755))?,
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
        sync(parent)?;
    }
    Ok(())
}

fn sync(directory: &Path) -> io::Result<()> {
    File::open(directory)?.sync_all()
}

fn write_new(path: &Path, text: &str) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .open(path)?;
    // As for the directories.
    file.set_permissions(Permissions::from_mode(0o644))?;
    file.write_all(text.as_bytes())?;
    file.sync_all()
}

/// A name that no other process uses. The number after the prefix is that of this process.
fn unique(prefix: &str) -> String {
    static COUNT: AtomicU64 = AtomicU64::new(0);
    let n = COUNT.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}{}-{n}", process::id())
}

/// Temporary file, `fsync`, `rename`, `fsync` of the directory.
pub(super) fn replace(path: &Path, text: &str) -> io::Result<()> {
    let parent = path.parent().ok_or(ErrorKind::InvalidInput)?;
    make_directory(parent)?;
    let new = parent.join(unique(PARTIAL));
    let written = write_new(&new, text).and_then(|()| fs::rename(&new, path));
    if written.is_err() {
        let _ = fs::remove_file(&new);
    }
    written?;
    sync(parent)
}

pub(super) fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
        Ok(()) => path.parent().map_or(Ok(()), sync),
    }
}

/// `None` if there is no such file.
pub(super) fn read(path: &Path) -> io::Result<Option<String>> {
    let file = match File::open(path) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        file => file?,
    };
    let mut text = String::new();
    let read = file.take(MAX_FILE + 1).read_to_string(&mut text)?;
    if read as u64 > MAX_FILE {
        return Err(ErrorKind::FileTooLarge.into());
    }
    Ok(Some(text))
}

/// A directory with one configuration to check, which goes away with this value.
pub(super) struct Scratch {
    directory: PathBuf,
    pub config: ConfigPath,
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.directory);
    }
}

/// Remove the scratch directories of processes that were killed.
fn remove_left_overs(parent: &Path) {
    let is_left = |name: &str| {
        let process = name.strip_prefix(SCRATCH)?.split_once('-')?.0;
        let process: u32 = process.parse().ok()?;
        Some(!Path::new("/proc").join(process.to_string()).exists())
    };
    for entry in fs::read_dir(parent).into_iter().flatten().flatten() {
        if entry.file_name().to_str().and_then(is_left) == Some(true) {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

/// The directory that stands for `/`. Tests have one of their own.
#[derive(Debug, Clone)]
pub struct TargetRoot(PathBuf);

impl TargetRoot {
    /// An error if the path is not absolute.
    pub fn new(root: impl Into<PathBuf>) -> Result<Self, ProtocolError> {
        let root = root.into();
        if root.is_absolute() {
            Ok(Self(root))
        } else {
            Err(ProtocolError::new(
                ErrorCode::Internal,
                "the root directory of the adapter has to be absolute",
            ))
        }
    }

    /// `path` as the daemons see it, which is without the root.
    pub(super) fn at(&self, path: &str) -> PathBuf {
        self.0.join(path.trim_start_matches('/'))
    }

    /// Whether the root key is there. With DNSSEC and without it Unbound does not start.
    pub(super) fn has_trust_anchor(&self) -> bool {
        let key = read(&self.at(render::TRUST_ANCHOR));
        key.is_ok_and(|key| key.is_some_and(|key| !key.trim().is_empty()))
    }

    fn artifacts(daemon: Daemon) -> &'static str {
        match daemon {
            Daemon::Dns => "/etc/unbound/panoptikon-routerd",
            Daemon::Dhcp => "/etc/panoptikon-routerd/dnsmasq",
        }
    }

    /// The switch of a daemon.
    pub fn switch_path(&self, daemon: Daemon) -> PathBuf {
        let unit = daemon.unit();
        self.at(&format!(
            "/run/systemd/system/{unit}.d/90-panoptikon-routerd.conf"
        ))
    }

    fn loaded_path(&self, daemon: Daemon) -> PathBuf {
        let name = daemon.kind().as_str();
        self.at(&format!("/run/panoptikon-routerd/services/{name}"))
    }

    fn directory(&self, daemon: Daemon, digest: &Sha256) -> PathBuf {
        self.at(Self::artifacts(daemon)).join(digest.as_str())
    }

    /// The configuration file of a stored artifact.
    pub fn config_path(&self, daemon: Daemon, digest: &Sha256) -> ConfigPath {
        ConfigPath(self.directory(daemon, digest).join(daemon.config_name()))
    }

    /// Text of the switch: a drop-in for the unit of the package, with paths as the daemon
    /// sees them.
    ///
    /// The other commands of the packages are for the configuration of the platform. Those of
    /// Unbound also copy and mount files for the chroot of that one. They would run at every
    /// revert too. One of them puts the root key in its place, so that has to happen before.
    /// `ExecReload` stays, because it only sends a signal.
    fn drop_in(daemon: Daemon, digest: &Sha256, program: &str) -> String {
        let config = format!(
            "{}/{digest}/{}",
            Self::artifacts(daemon),
            daemon.config_name()
        );
        let header = "# Written by panoptikon-routerd. A reboot removes it.\n[Service]\n";
        match daemon {
            Daemon::Dns => {
                format!(
                    "{header}ExecStartPre=\nExecStart=\nExecStart={program} -d -p -c {config}\n\
                     ExecStopPost=\n"
                )
            }
            // With this type systemd knows whether dnsmasq has accepted its configuration.
            Daemon::Dhcp => format!(
                "{header}Type=forking\nPIDFile=/run/{DNSMASQ_RUNTIME}/dnsmasq.pid\n\
                 RuntimeDirectory={DNSMASQ_RUNTIME}\nExecStartPre=\nExecStart=\n\
                 ExecStart={program} --conf-file={config} \
                 --pid-file=/run/{DNSMASQ_RUNTIME}/dnsmasq.pid\nExecStartPost=\nExecStop=\n"
            ),
        }
    }

    pub(super) fn switch(&self, daemon: Daemon) -> Result<Switch, ProtocolError> {
        let text = match read(&self.switch_path(daemon)) {
            Ok(None) => return Ok(Switch::Off),
            Ok(Some(text)) => text,
            // Not UTF-8, so nobody here has written it.
            Err(error) if error.kind() == ErrorKind::InvalidData => return Ok(Switch::Unknown),
            Err(error) => return Err(unreadable(&error)),
        };
        let before = format!("{}/", Self::artifacts(daemon));
        let digest = text
            .split_once(&before)
            .and_then(|(_, rest)| rest.get(..64))
            .and_then(|digest| Sha256::new(digest).ok())
            .filter(|digest| {
                let mut programs = daemon.tool().paths().iter();
                programs.any(|program| Self::drop_in(daemon, digest, program) == text)
            });
        Ok(digest.map_or(Switch::Unknown, Switch::Artifact))
    }

    /// Let the daemon read this artifact from its next start on, or the configuration of the
    /// platform. `program` is where the daemon is.
    pub(super) fn set_switch(
        &self,
        daemon: Daemon,
        artifact: Option<(&Sha256, &str)>,
    ) -> Result<(), ProtocolError> {
        let path = self.switch_path(daemon);
        match artifact {
            Some((digest, program)) => replace(&path, &Self::drop_in(daemon, digest, program)),
            None => remove(&path),
        }
        .map_err(|error| failed("the configuration cannot be switched", &error))
    }

    pub(super) fn loaded(&self, daemon: Daemon) -> Result<Loaded, ProtocolError> {
        let found = read(&self.loaded_path(daemon)).map_err(|error| unreadable(&error))?;
        Ok(match found {
            None => Loaded::Never,
            Some(text) => Sha256::new(text).map_or(Loaded::Unsettled, Loaded::Artifact),
        })
    }

    pub(super) fn set_loaded(&self, daemon: Daemon, to: &Loaded) -> Result<(), ProtocolError> {
        let path = self.loaded_path(daemon);
        match to {
            Loaded::Never => remove(&path),
            Loaded::Unsettled => replace(&path, UNSETTLED),
            Loaded::Artifact(digest) => replace(&path, digest.as_str()),
        }
        .map_err(|error| failed("the state of the daemon cannot be recorded", &error))
    }

    /// The section that a stored artifact was made from. `None` if a file is missing, was
    /// changed or does not belong there.
    pub(super) fn section(&self, daemon: Daemon, digest: &Sha256) -> Option<Resources> {
        let directory = self.directory(daemon, digest);
        let files = Manifest::read(
            &directory,
            digest,
            daemon.kind(),
            &[daemon.config_name(), SECTION],
        )?;
        serde_json::from_str(&files[SECTION]).ok()
    }

    /// Store an artifact, in one step. It changes nothing for the daemon.
    pub(super) fn store(&self, artifact: &Artifact) -> Result<(), ProtocolError> {
        let Artifact { daemon, digest, .. } = artifact;
        if self.section(*daemon, digest).is_some() {
            return Ok(());
        }
        let parent = self.at(Self::artifacts(*daemon));
        Self::publish(&parent, digest, &artifact.files, &artifact.manifest)
    }

    pub(super) fn publish(
        parent: &Path,
        digest: &Sha256,
        files: &BTreeMap<String, String>,
        manifest: &str,
    ) -> Result<(), ProtocolError> {
        let directory = parent.join(digest.as_str());
        let partial = parent.join(unique(PARTIAL));
        let write = || {
            make_directory(&partial)?;
            for (name, text) in files {
                write_new(&partial.join(name), text)?;
            }
            write_new(&partial.join(MANIFEST), manifest)?;
            sync(&partial)?;
            // A damaged one with this name.
            match fs::remove_dir_all(&directory) {
                Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
                _ => {}
            }
            fs::rename(&partial, &directory)?;
            sync(parent)
        };
        let written = write();
        if written.is_err() {
            let _ = fs::remove_dir_all(&partial);
        }
        written.map_err(|error| failed("the artifact cannot be written", &error))
    }

    /// Remove every artifact but these. The one that the daemon reads has to be one of them, so
    /// that a revert needs no space on the disk. An error leaves some, which does no harm.
    ///
    /// Only in a step, which has the engine lock. It would remove what another one is writing.
    pub(super) fn clean(&self, daemon: Daemon, keep: &[&Sha256]) {
        Self::prune(&self.at(Self::artifacts(daemon)), keep);
    }

    pub(super) fn prune(parent: &Path, keep: &[&Sha256]) {
        let entries = fs::read_dir(parent);
        for entry in entries.into_iter().flatten().flatten() {
            let name = entry.file_name();
            let ours = name.to_str().is_some_and(|name| {
                name.starts_with(PARTIAL) || Sha256::new(name).is_ok_and(|d| !keep.contains(&&d))
            });
            if ours {
                let _ = fs::remove_dir_all(entry.path());
            }
        }
    }

    /// The configuration of an artifact in a directory of its own, for a checker.
    pub(super) fn scratch(&self, artifact: &Artifact) -> Result<Scratch, ProtocolError> {
        self.scratch_text(artifact.daemon.config_name(), artifact.config())
    }

    pub(super) fn scratch_text(&self, name: &str, text: &str) -> Result<Scratch, ProtocolError> {
        let parent = self.at("/run/panoptikon-routerd");
        remove_left_overs(&parent);
        let directory = parent.join(unique(SCRATCH));
        let config = ConfigPath(directory.join(name));
        let scratch = Scratch { directory, config };
        make_directory(&scratch.directory)
            .and_then(|()| write_new(scratch.config.as_path(), text))
            .map_err(|error| {
                let message = format!("nothing can be checked: {}", error.kind());
                ProtocolError::new(ErrorCode::AdapterCheckFailed, message)
            })?;
        Ok(scratch)
    }
}

fn unreadable(error: &io::Error) -> ProtocolError {
    let message = format!("the state of the services cannot be read: {}", error.kind());
    ProtocolError::new(ErrorCode::AdapterCheckFailed, message)
}
