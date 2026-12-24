use anyhow::{bail, Result};
use nix::unistd::geteuid;
use std::ffi::OsString;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

pub(super) const SERVICE_SOCKET: &str = "/run/compass/compass.sock";

const OVERRIDE: &str = "COMPASS_SOCKET";
const RUNTIME_DIRECTORY: &str = "XDG_RUNTIME_DIR";
const SOCKET_NAME: &str = "compass.sock";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Endpoint {
    pub(super) path: PathBuf,
    pub(super) is_service: bool,
}

impl Endpoint {
    pub(super) fn at(path: PathBuf) -> Self {
        Self {
            is_service: path == Path::new(SERVICE_SOCKET),
            path,
        }
    }
}

struct Choice {
    named: Option<PathBuf>,
    own: Option<PathBuf>,
}

pub(super) fn foreground_socket() -> Result<PathBuf> {
    from_environment()?.for_foreground()
}

pub(super) fn client_endpoints() -> Result<Vec<Endpoint>> {
    Ok(from_environment()?.for_client())
}

fn from_environment() -> Result<Choice> {
    let owner = |directory: &Path| std::fs::metadata(directory).ok().map(|found| found.uid());
    choose(
        std::env::var_os(OVERRIDE),
        std::env::var_os(RUNTIME_DIRECTORY),
        owner,
        geteuid().as_raw(),
    )
}

fn choose(
    named: Option<OsString>,
    runtime: Option<OsString>,
    owner: impl Fn(&Path) -> Option<u32>,
    user: u32,
) -> Result<Choice> {
    let named = named.map(PathBuf::from);
    if let Some(path) = named.as_ref().filter(|path| !path.is_absolute()) {
        bail!("{OVERRIDE} must be an absolute path, not {path:?}");
    }
    let own = runtime
        .map(PathBuf::from)
        .filter(|directory| directory.is_absolute() && owner(directory) == Some(user))
        .map(|directory| directory.join(SOCKET_NAME));
    Ok(Choice { named, own })
}

impl Choice {
    fn for_foreground(self) -> Result<PathBuf> {
        match self.named.or(self.own) {
            Some(path) => Ok(path),
            None => bail!(
                "{RUNTIME_DIRECTORY} does not name a folder that belongs to this account, so \
                 there is no private place for the socket; set {OVERRIDE} to an absolute path"
            ),
        }
    }

    fn for_client(self) -> Vec<Endpoint> {
        let paths = match self.named {
            Some(path) => vec![path],
            None => self
                .own
                .into_iter()
                .chain([PathBuf::from(SERVICE_SOCKET)])
                .collect(),
        };
        paths.into_iter().map(Endpoint::at).collect()
    }
}

#[cfg(test)]
mod tests;
