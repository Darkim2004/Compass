use serde::Serialize;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum CheckOutcome {
    Latest { version: String },
    Found { version: String },
    Failed { message: String },
    Busy,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum UpdateStatus {
    Idle,
    Checking,
    Downloading {
        version: String,
        progress: Option<u8>,
    },
    Ready {
        version: String,
    },
    Available {
        version: String,
    },
    Installing {
        version: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct UpdateSnapshot {
    pub seq: u64,
    pub status: UpdateStatus,
}
