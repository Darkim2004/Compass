use anyhow::{Context, Result};
use semver::Version;
use std::fs::File;
use std::path::Path;
use std::process::{Command, Stdio};

const LAUNCHER: &str = "/usr/bin/compass-ui";
const PKEXEC: &str = "/usr/bin/pkexec";
const QUESTION_DISMISSED: i32 = 126;
const NOT_AUTHORIZED: i32 = 127;
const NOT_AUTHORIZED_TEXT: &str = "Error executing command as another user: Not authorized";
const REASON_LINES: usize = 2;

const DEB: Format = Format {
    extension: "deb",
    target: "linux-x86_64-deb",
    version: &[
        "dpkg-query",
        "-W",
        "-f",
        "${db:Status-Status} ${Version}",
        "compass",
    ],
};

const RPM: Format = Format {
    extension: "rpm",
    target: "linux-x86_64-rpm",
    version: &["rpm", "-q", "--qf", "installed %{VERSION}", "compass"],
};

// Each of them leaves an installed package alone that is newer than the file. `dnf install` does not.
const MANAGERS: [Manager; 3] = [
    Manager {
        format: DEB,
        install: &[
            "/usr/bin/apt-get",
            "install",
            "-y",
            "-o",
            "DPkg::Lock::Timeout=60",
        ],
    },
    Manager {
        format: RPM,
        install: &["/usr/bin/dnf", "upgrade", "-y"],
    },
    Manager {
        format: RPM,
        install: &[
            "/usr/bin/zypper",
            "--non-interactive",
            "install",
            "--allow-unsigned-rpm",
        ],
    },
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Format {
    extension: &'static str,
    target: &'static str,
    version: &'static [&'static str],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Manager {
    format: Format,
    install: &'static [&'static str],
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Installed,
    Declined,
    Failed(String),
}

// To be asked at the start: once the file is replaced, the running program has no path any more.
pub fn is_launcher_of_package() -> bool {
    std::env::current_exe().is_ok_and(|path| path == Path::new(LAUNCHER))
}

// The one that can put a new version in the place of the installed one. It starts other programs.
pub fn manager() -> Option<Manager> {
    if !Path::new(PKEXEC).exists() {
        return None;
    }
    MANAGERS
        .into_iter()
        .find(|manager| Path::new(manager.install[0]).exists() && manager.installed().is_some())
}

// What the release feed calls the package of this manager, or any of them when there is none.
pub fn feed_target(manager: Option<Manager>) -> &'static str {
    manager.map_or(DEB, |manager| manager.format).target
}

impl Manager {
    pub fn extension(self) -> &'static str {
        self.format.extension
    }

    // For as long as the question for the password is open, and the installation after it.
    pub fn install(self, package: &Path, release: &Version, output: &Path) -> Outcome {
        match self.installed() {
            None => return Outcome::Failed("the installed package cannot be read".into()),
            Some(installed) if installed >= *release => return Outcome::Installed,
            Some(_) => {}
        }
        match self.run(package, output) {
            Ok(code) => {
                let said = std::fs::read(output).unwrap_or_default();
                let said = String::from_utf8_lossy(&said);
                match outcome(code, self.installed().as_ref(), release, &said) {
                    Outcome::Declined if is_forbidden() => {
                        Outcome::Failed("this system does not let your account do it".into())
                    }
                    outcome => outcome,
                }
            }
            Err(error) => Outcome::Failed(format!("{error:#}")),
        }
    }

    fn installed(self) -> Option<Version> {
        let (program, arguments) = self.format.version.split_first()?;
        let answer = Command::new(program).args(arguments).output().ok()?;
        let answer = answer.status.success().then_some(answer.stdout)?;
        installed_version(std::str::from_utf8(&answer).ok()?)
    }

    // The output goes to a file: a pipe would break under the package manager if the launcher ended.
    fn run(self, package: &Path, output: &Path) -> Result<Option<i32>> {
        let context = || format!("cannot write {}", output.display());
        if let Some(folder) = output.parent() {
            std::fs::create_dir_all(folder).with_context(context)?;
        }
        let said = File::create(output).with_context(context)?;
        let status = Command::new(PKEXEC)
            .arg("--disable-internal-agent")
            .args(self.install)
            .arg(package)
            .stdin(Stdio::null())
            .stdout(said.try_clone().with_context(context)?)
            .stderr(said)
            .status()
            .with_context(|| format!("cannot run {PKEXEC}"))?;
        Ok(status.code())
    }
}

// An installation that was interrupted has a version too, but not the word before it.
fn installed_version(answer: &str) -> Option<Version> {
    let version = answer.trim().strip_prefix("installed ")?;
    Version::parse(&version.replace('~', "-")).ok()
}

// Then the system asked nobody for a password.
fn is_forbidden() -> bool {
    let answer = Command::new("pkcheck")
        .args(["--action-id", "org.freedesktop.policykit.exec"])
        .args(["--process", &std::process::id().to_string()])
        .output();
    answer.is_ok_and(|answer| answer.status.code() == Some(1))
}

// Plasma's question ends as not authorized when it is cancelled, as after wrong passwords.
fn is_declined(code: Option<i32>, said: &str) -> bool {
    code == Some(QUESTION_DISMISSED)
        || code == Some(NOT_AUTHORIZED) && said.contains(NOT_AUTHORIZED_TEXT)
}

// The exit codes tell little: zypper has some for a success, and 0 for a package that it left out.
fn outcome(
    code: Option<i32>,
    installed: Option<&Version>,
    release: &Version,
    said: &str,
) -> Outcome {
    if is_declined(code, said) {
        Outcome::Declined
    } else if installed.is_some_and(|installed| installed >= release) {
        Outcome::Installed
    } else {
        Outcome::Failed(reason(said))
    }
}

fn reason(said: &str) -> String {
    let lines: Vec<&str> = said
        .lines()
        .filter_map(|line| line.trim_end().rsplit('\r').next())
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    if lines.is_empty() {
        return "the package manager gave no reason".into();
    }
    lines[lines.len().saturating_sub(REASON_LINES)..].join(" ")
}

#[cfg(test)]
mod tests;
