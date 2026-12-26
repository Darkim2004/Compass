mod access;
pub mod condition;
mod filter;
mod index;
pub mod input;
mod matcher;
mod model;
pub mod native;
mod path;
mod postings;
mod query;
mod rank;
mod store;

#[cfg(test)]
mod tests;

pub use access::{Access, Account, Reach};
pub use condition::{conditions_or_legacy, Condition, Severity};
pub use index::{Census, Counts, MemoryReport, NoPath, SearchIndex, Sight, VolumeId, Way};
pub use model::{attribute, Entry, Found, Response, SearchRequest, Unopened, UnopenedDrive};
pub use path::{descendant_key_range, fold, path_identity_key, PathRule};
pub use rank::{Scorer, CLASS_STEP, MIN_CLASS_GAP};
pub use store::{
    not_as_kept, store_fault, Checkpoint, ExportedVolume, FileName, Kept, LeftOut, NameVisitor,
    NotAsKept, Recovery, Store, StoreFault, VolumeChange, VolumeImage, SCHEMA_VERSION,
};

pub(crate) use filter::{parse_attribute_filter, parse_date_filter, parse_size_filter};
pub(crate) use model::{parse_kind, EntryKind};
pub(crate) use path::{fold_chars, fold_eq, is_under_as_spelled};
pub(crate) use query::{
    compare_names, contains_glob_meta, default_max_edits, normalize_extensions, trigram_keys,
    validate_query, Glob, PathFilter,
};
