//! Which threadgroup sizes each compute pipeline was dispatched with last
//! time, so the next launch compiles them when the pipeline state is made.
//!
//! A Metal compute pipeline is compiled whole when it is made, and the
//! threadgroup size is an argument of each dispatch. Vulkan bakes the size
//! into the pipeline as a specialization constant, so every compute variant
//! here was compiled by the first dispatch that asked for it: on the thread
//! encoding the frame, which is the hitch. The persistent `VkPipelineCache`
//! makes that compile cheaper on a second launch, but it still happens there,
//! once per size, every launch.
//!
//! A record is a hint about which variant to build, never data that goes
//! into one: the variant is compiled from the pipeline the guest made, with
//! its own module and layout. A stale or colliding record therefore costs one
//! wasted compile at creation and cannot change what a dispatch runs.

use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use sha2::{Digest, Sha256};

/// The file magic, which changes when the record layout does.
const MAGIC: &[u8; 8] = b"RMCWARM1";
const IDENTITY_SIZE: usize = 32;
const RECORD_SIZE: usize = IDENTITY_SIZE + 3 * size_of::<u32>();

/// Records kept, past which nothing new is written: a guest which dispatches
/// a fresh size every frame must not grow the file without end.
const RECORD_LIMIT: usize = 16_384;

/// Set to `0` to neither replay nor record, for a run measured against one
/// which does.
const VARIABLE: &str = "ROSEMARY_METAL_PREWARM";

/// One compute pipeline as the record names it.
pub(crate) type Identity = [u8; IDENTITY_SIZE];
type Record = (Identity, [u32; 3]);

/// The SPIR-V, entry point and driver a compute pipeline is made from.
///
/// The driver's cache UUID is part of it because the translation is made for
/// one adapter's profile, and a size another adapter accepted may be past
/// this one's limits.
pub(crate) fn identity(words: &[u32], name: &str, driver: &[u8; 16]) -> Identity {
    let mut hasher = Sha256::new();
    hasher.update(MAGIC);
    hasher.update(driver);
    hasher.update((name.len() as u64).to_le_bytes());
    hasher.update(name.as_bytes());
    for word in words {
        hasher.update(word.to_le_bytes());
    }
    hasher.finalize().into()
}

pub(crate) struct Warm {
    path: PathBuf,
    state: Mutex<State>,
}

struct State {
    records: HashSet<Record>,
    /// Whether a write has failed, so a read-only directory is reported once
    /// rather than at every new dispatch size.
    failed: bool,
}

impl Warm {
    /// The record for this build's shader cache, or `None` where the cache or
    /// the replay is disabled.
    pub(crate) fn get() -> Option<&'static Self> {
        static WARM: LazyLock<Option<Warm>> = LazyLock::new(|| {
            if std::env::var_os(VARIABLE).is_some_and(|value| value == "0") {
                return None;
            }
            let directory = metal_translate::cache::directory()?;
            Some(Warm::open(&directory.join("compute-variants.bin")))
        });
        WARM.as_ref()
    }

    pub(crate) fn open(path: &Path) -> Self {
        let records = std::fs::read(path)
            .map(|file| decode(&file))
            .unwrap_or_default();
        Self {
            path: path.to_owned(),
            state: Mutex::new(State {
                records,
                failed: false,
            }),
        }
    }

    /// The sizes recorded for `identity`.
    pub(crate) fn sizes(&self, identity: &Identity) -> Vec<[u32; 3]> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut sizes = state
            .records
            .iter()
            .filter(|(id, _)| id == identity)
            .map(|(_, size)| *size)
            .collect::<Vec<_>>();
        sizes.sort_unstable();
        sizes
    }

    /// Note that `identity` was dispatched with `size`.
    ///
    /// Appended at once rather than at exit: a guest which is killed is the
    /// usual way a game session ends, and a record lost with it is a hitch
    /// back on the next launch. The append is one small write, made only on
    /// the dispatch which has just paid for a compile far longer than it.
    pub(crate) fn record(&self, identity: &Identity, size: [u32; 3]) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.failed
            || state.records.len() >= RECORD_LIMIT
            || !state.records.insert((*identity, size))
        {
            return;
        }
        if let Err(error) = append(&self.path, &encode_record(identity, size)) {
            state.failed = true;
            crate::gpu::trace(format!(
                "compute prewarm: writing {:?} failed: {error}",
                self.path
            ));
        }
    }
}

/// Append one record, writing the magic first where the file is new or
/// empty. Records are written whole with `O_APPEND`, so two processes adding
/// to one file interleave records rather than bytes.
fn append(path: &Path, record: &[u8]) -> std::io::Result<()> {
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    let mut bytes = Vec::with_capacity(MAGIC.len() + record.len());
    if file.metadata()?.len() == 0 {
        bytes.extend_from_slice(MAGIC);
    }
    bytes.extend_from_slice(record);
    file.write_all(&bytes)
}

fn encode_record(identity: &Identity, size: [u32; 3]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(RECORD_SIZE);
    bytes.extend_from_slice(identity);
    for dimension in size {
        bytes.extend_from_slice(&dimension.to_le_bytes());
    }
    bytes
}

/// The records of a file, ignoring one a killed writer left half-written at
/// the end. A file with the wrong magic is another layout and yields nothing.
fn decode(file: &[u8]) -> HashSet<Record> {
    let Some(body) = file.strip_prefix(MAGIC) else {
        return HashSet::new();
    };
    body.chunks_exact(RECORD_SIZE)
        .take(RECORD_LIMIT)
        .filter_map(|record| {
            let (identity, size) = record.split_at(IDENTITY_SIZE);
            let mut dimensions = size
                .chunks_exact(size_of::<u32>())
                .map(|bytes| u32::from_le_bytes(bytes.try_into().expect("four bytes")));
            let size = [dimensions.next()?, dimensions.next()?, dimensions.next()?];
            // A zero dimension is never dispatched; one here is damage.
            size.iter()
                .all(|dimension| *dimension != 0)
                .then(|| (identity.try_into().expect("an identity"), size))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let directory =
            std::env::temp_dir().join(format!("rosemary-warm-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).expect("a scratch directory");
        directory.join("compute-variants.bin")
    }

    #[test]
    fn a_recorded_size_is_replayed_by_the_next_open() {
        let path = scratch("replay");
        let one = identity(&[0x0723_0203, 1, 2], "main0", &[7; 16]);
        let other = identity(&[0x0723_0203, 1, 3], "main0", &[7; 16]);
        let warm = Warm::open(&path);
        assert!(warm.sizes(&one).is_empty());
        warm.record(&one, [64, 1, 1]);
        warm.record(&one, [8, 8, 1]);
        warm.record(&one, [64, 1, 1]);
        warm.record(&other, [32, 1, 1]);
        let reopened = Warm::open(&path);
        assert_eq!(reopened.sizes(&one), vec![[8, 8, 1], [64, 1, 1]]);
        assert_eq!(reopened.sizes(&other), vec![[32, 1, 1]]);
        // The repeat was not written twice.
        let length = std::fs::metadata(&path).expect("the file").len() as usize;
        assert_eq!(length, MAGIC.len() + 3 * RECORD_SIZE);
        let _ = std::fs::remove_dir_all(path.parent().expect("a directory"));
    }

    #[test]
    fn the_identity_names_the_driver_and_entry_point() {
        let words = [0x0723_0203, 1, 2];
        let base = identity(&words, "main0", &[7; 16]);
        assert_ne!(base, identity(&words, "main1", &[7; 16]));
        assert_ne!(base, identity(&words, "main0", &[8; 16]));
        assert_ne!(base, identity(&[0x0723_0203, 1, 3], "main0", &[7; 16]));
        assert_eq!(base, identity(&words, "main0", &[7; 16]));
    }

    #[test]
    fn a_torn_or_foreign_file_is_not_trusted() {
        let one = identity(&[1], "a", &[0; 16]);
        let mut file = MAGIC.to_vec();
        file.extend_from_slice(&encode_record(&one, [16, 1, 1]));
        file.extend_from_slice(&encode_record(&one, [32, 1, 1])[..RECORD_SIZE - 1]);
        assert_eq!(decode(&file), HashSet::from([(one, [16, 1, 1])]));
        let mut zero = MAGIC.to_vec();
        zero.extend_from_slice(&encode_record(&one, [0, 1, 1]));
        assert!(decode(&zero).is_empty());
        let mut foreign = file.clone();
        foreign[0] ^= 1;
        assert!(decode(&foreign).is_empty());
        assert!(decode(&[]).is_empty());
    }
}
