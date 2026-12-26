use crate::search::{classify, ServiceState, REPLY_DEADLINE};
use anyhow::anyhow;
use compass_core::condition::conditions_or_legacy;
use compass_core::{path_identity_key, Condition, Severity};
use compass_service::{settle_status, Reply, Request, Status, VolumeStatus};
use serde::Serialize;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct DriveName {
    pub path: String,
    pub label: Option<String>,
    pub file_system: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum IndexStatus {
    Up {
        entries: usize,
        complete: bool,
        indexing: bool,
        volumes: Vec<Volume>,
        conditions: Vec<Condition>,
    },
    Down {
        severity: Severity,
        code: &'static str,
        message: String,
    },
    Failed {
        message: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Volume {
    #[serde(flatten)]
    pub status: VolumeStatus,
    pub conditions: Vec<Condition>,
}

pub fn ask() -> IndexStatus {
    let mut reply = compass_service::request_with_timeout(Request::Status, REPLY_DEADLINE);
    if let Ok(Reply::Status(status)) = &mut reply {
        settle_status(status);
    }
    read(reply)
}

fn read(reply: anyhow::Result<Reply>) -> IndexStatus {
    if let ServiceState::Down {
        severity,
        code,
        message,
    } = classify(&reply)
    {
        return IndexStatus::Down {
            severity,
            code,
            message,
        };
    }
    let failure = match reply {
        Ok(Reply::Status(status)) => return up(status),
        Ok(Reply::Error(message)) => anyhow!(message),
        Ok(Reply::Search(_) | Reply::Ack) => {
            anyhow!("the service sent an unexpected reply to a status request")
        }
        Err(error) => error,
    };
    IndexStatus::Failed {
        message: format!("{failure:#}"),
    }
}

fn up(status: Status) -> IndexStatus {
    let keys: Vec<String> = status
        .volumes
        .iter()
        .map(|volume| path_identity_key(&volume.path))
        .collect();
    let mut volumes: Vec<Volume> = status
        .volumes
        .into_iter()
        .map(|status| Volume {
            status,
            conditions: Vec::new(),
        })
        .collect();
    let mut elsewhere = Vec::new();
    for condition in conditions_or_legacy(&status.conditions, &status.warnings) {
        match owner(&keys, condition.path.as_deref()) {
            Some(at) => volumes[at].conditions.push(condition),
            None => elsewhere.push(condition),
        }
    }
    IndexStatus::Up {
        entries: status.indexed_entries,
        complete: status.complete,
        indexing: status.indexing,
        volumes,
        conditions: elsewhere,
    }
}

fn owner(volumes: &[String], path: Option<&str>) -> Option<usize> {
    let path = path_identity_key(path?);
    let holds = |volume: &String| {
        // The root folder of Linux is the one key that ends in a slash.
        path.strip_prefix(volume.trim_end_matches('/'))
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    };
    (0..volumes.len())
        .filter(|&at| holds(&volumes[at]))
        .max_by_key(|&at| volumes[at].len())
}

#[cfg(test)]
mod tests;
