use super::instance;
use crate::shell::log_once;
use compass_log::Recurring;
use gtk::glib::{self, SourceId};
use std::cell::RefCell;
use std::io::{ErrorKind, Result};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;
use std::{fs, process};

const REST: Duration = Duration::from_secs(10);

// WebKit looks at the limit every 5 s at most.
const UNTIL_SEEN: Duration = Duration::from_secs(6);

const CGROUPS: &str = "/sys/fs/cgroup";
const NO_LIMIT: &str = "max";
const PAGE: u64 = 4096;
const INIT: u32 = 1;

static LIMITING: Mutex<Recurring> = Mutex::new(Recurring::new());
static LIFTING: Mutex<Recurring> = Mutex::new(Recurring::new());

thread_local! {
    static STEP: RefCell<Option<SourceId>> = const { RefCell::new(None) };
    static LIMIT: RefCell<Option<Limit>> = const { RefCell::new(None) };
}

pub fn bar_hidden() {
    if lift() {
        after(REST, release);
    }
}

pub fn bar_shown() {
    lift();
}

// WebKit gives its caches back when the launcher's cgroup is almost full.
fn release() {
    let limited = own_cgroup().and_then(|own| match own {
        Some(folder) => Limit::set(&folder),
        None => Ok(None),
    });
    let outcome = limited.map(|limit| {
        if limit.is_some() {
            LIMIT.set(limit);
            after(UNTIL_SEEN, end);
        }
    });
    log_once(
        &LIMITING,
        "the memory of the hidden bar is not given back",
        outcome,
    );
}

fn end() {
    lift();
    // SAFETY: it takes no pointer, and glibc allows it at any time and on any thread.
    unsafe { libc::malloc_trim(0) };
}

fn lift() -> bool {
    if let Some(step) = STEP.take() {
        step.remove();
    }
    let outcome = LIMIT.with_borrow_mut(|limit| {
        if let Some(set) = limit {
            set.lift()?;
        }
        *limit = None;
        Result::Ok(())
    });
    let lifted = outcome.is_ok();
    if !lifted {
        after(UNTIL_SEEN, || {
            lift();
        });
    }
    log_once(&LIFTING, "the launcher's memory stays limited", outcome);
    lifted
}

fn after(time: Duration, step: fn()) {
    let id = glib::timeout_add_local_once(time, move || {
        STEP.take();
        step();
    });
    STEP.set(Some(id));
}

struct Limit {
    file: PathBuf,
    value: String,
}

impl Limit {
    // None where somebody else has set one, which WebKit heeds as well.
    fn set(cgroup: &Path) -> Result<Option<Self>> {
        let file = cgroup.join("memory.high");
        if fs::read_to_string(&file)?.trim_end() != NO_LIMIT {
            return Ok(None);
        }
        let used = fs::read_to_string(cgroup.join("memory.current"))?;
        let Ok(used) = used.trim_end().parse() else {
            return Ok(None);
        };
        let value = just_over(used).to_string();
        fs::write(&file, &value)?;
        Ok(Some(Self { file, value }))
    }

    fn lift(&self) -> Result<()> {
        match fs::read_to_string(&self.file) {
            Ok(value) if value.trim_end() == self.value => fs::write(&self.file, NO_LIMIT),
            Err(error) if error.kind() != ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }
}

// WebKit gives everything back from 95 % on. The kernel keeps whole pages.
fn just_over(used: u64) -> u64 {
    (used / 100 * 103) / PAGE * PAGE
}

// None where other programs share it, as in a terminal: they would be limited too.
fn own_cgroup() -> Result<Option<PathBuf>> {
    let listed = fs::read_to_string("/proc/self/cgroup")?;
    let Some(unit) = unit_in(&listed) else {
        return Ok(None);
    };
    let folder = Path::new(CGROUPS).join(unit);
    let members = fs::read_to_string(folder.join("cgroup.procs"))?;
    Ok(are_all_of(process::id(), &members, parent_of).then_some(folder))
}

fn unit_in(listed: &str) -> Option<&str> {
    let path = listed.lines().find_map(|line| line.strip_prefix("0::/"))?;
    let unit = path.rsplit('/').next()?;
    unit.contains(instance::NAME).then_some(path)
}

fn are_all_of(launcher: u32, members: &str, parent_of: impl Fn(u32) -> Option<u32>) -> bool {
    members.lines().all(|member| {
        let mut ancestor = member.parse().ok();
        while let Some(pid) = ancestor.filter(|pid| *pid != launcher) {
            ancestor = parent_of(pid).filter(|parent| *parent > INIT);
        }
        ancestor.is_some()
    })
}

fn parent_of(pid: u32) -> Option<u32> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (_, after_name) = stat.rsplit_once(')')?;
    after_name.split_whitespace().nth(1)?.parse().ok()
}

#[cfg(test)]
mod tests;
