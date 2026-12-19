//! Which variants of each pipeline were drawn or dispatched last time, so
//! the next launch compiles them when the pipeline state is made.
//!
//! Compute records name a threadgroup size; render records name the draw
//! state Vulkan bakes into a graphics pipeline. Both are replayed the same
//! way and differ only in the payload and the file it is kept in.
//!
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

use super::render::RenderVariantKey;

/// The magic of the hash an identity is made with.
const IDENTITY_MAGIC: &[u8; 8] = b"RMCWARM1";
const IDENTITY_SIZE: usize = 32;

/// Records kept, past which nothing new is written: a guest which dispatches
/// a fresh size every frame must not grow the file without end.
const RECORD_LIMIT: usize = 16_384;

/// Set to `0` to neither replay nor record, for a run measured against one
/// which does.
const VARIABLE: &str = "ROSEMARY_METAL_PREWARM";

/// One pipeline as the record names it.
pub(crate) type Identity = [u8; IDENTITY_SIZE];

/// What a record keeps beside the identity: one variant of the pipeline.
pub(crate) trait Variant: Copy + Eq + std::hash::Hash + 'static {
    /// The magic at the start of the file, which changes when the layout does.
    const MAGIC: &'static [u8; 8];
    const FILE: &'static str;
    const SIZE: usize;
    fn encode(&self, out: &mut Vec<u8>);
    /// `None` for damage, or for a value no draw or dispatch could have made.
    fn decode(bytes: &[u8]) -> Option<Self>;
}

impl Variant for [u32; 3] {
    const MAGIC: &'static [u8; 8] = b"RMCWARM1";
    const FILE: &'static str = "compute-variants.bin";
    const SIZE: usize = 3 * size_of::<u32>();

    fn encode(&self, out: &mut Vec<u8>) {
        for dimension in self {
            out.extend_from_slice(&dimension.to_le_bytes());
        }
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        let dimension = |at: usize| {
            let word = bytes.get(at * size_of::<u32>()..(at + 1) * size_of::<u32>())?;
            Some(u32::from_le_bytes(word.try_into().expect("four bytes")))
        };
        let size = [dimension(0)?, dimension(1)?, dimension(2)?];
        // A zero dimension is never dispatched; one here is damage.
        size.iter().all(|dimension| *dimension != 0).then_some(size)
    }
}

/// The SPIR-V, entry point and driver a compute pipeline is made from.
///
/// The driver's cache UUID is part of it because the translation is made for
/// one adapter's profile, and a size another adapter accepted may be past
/// this one's limits.
pub(crate) fn identity(words: &[u32], name: &str, driver: &[u8; 16]) -> Identity {
    let mut hasher = Sha256::new();
    hasher.update(IDENTITY_MAGIC);
    hasher.update(driver);
    hasher.update((name.len() as u64).to_le_bytes());
    hasher.update(name.as_bytes());
    for word in words {
        hasher.update(word.to_le_bytes());
    }
    hasher.finalize().into()
}

/// The shaders and state a graphics pipeline is made from, and the driver.
///
/// `state` is everything fixed at creation which Vulkan reads, flattened by
/// the caller: a record for the same shaders under other attachments is a
/// different pipeline, and would only cost a wasted compile.
pub(crate) fn render_identity(
    stages: [(&str, &[u32]); 2],
    state: &[u8],
    driver: &[u8; 16],
) -> Identity {
    let mut hasher = Sha256::new();
    hasher.update(RenderVariantKey::MAGIC);
    hasher.update(driver);
    for (name, words) in stages {
        hasher.update((name.len() as u64).to_le_bytes());
        hasher.update(name.as_bytes());
        hasher.update((words.len() as u64).to_le_bytes());
        for word in words {
            hasher.update(word.to_le_bytes());
        }
    }
    hasher.update(state);
    hasher.finalize().into()
}

pub(crate) struct Warm<V: Variant> {
    path: PathBuf,
    state: Mutex<State<V>>,
}

struct State<V: Variant> {
    records: HashSet<(Identity, V)>,
    /// Whether a write has failed, so a read-only directory is reported once
    /// rather than at every new dispatch size.
    failed: bool,
}

/// The record for this build's shader cache, or `None` where the cache or
/// the replay is disabled.
fn open_default<V: Variant>() -> Option<Warm<V>> {
    if std::env::var_os(VARIABLE).is_some_and(|value| value == "0") {
        return None;
    }
    let directory = metal_translate::cache::directory()?;
    Some(Warm::open(&directory.join(V::FILE)))
}

impl Warm<[u32; 3]> {
    pub(crate) fn get() -> Option<&'static Self> {
        static WARM: LazyLock<Option<Warm<[u32; 3]>>> = LazyLock::new(open_default);
        WARM.as_ref()
    }
}

impl Warm<RenderVariantKey> {
    pub(crate) fn get() -> Option<&'static Self> {
        static WARM: LazyLock<Option<Warm<RenderVariantKey>>> = LazyLock::new(open_default);
        WARM.as_ref()
    }
}

impl<V: Variant> Warm<V> {
    pub(crate) fn open(path: &Path) -> Self {
        let records = std::fs::read(path)
            .map(|file| decode::<V>(&file))
            .unwrap_or_default();
        Self {
            path: path.to_owned(),
            state: Mutex::new(State {
                records,
                failed: false,
            }),
        }
    }

    /// The variants recorded for `identity`, in the order of their encoding
    /// so a replay compiles the same way each launch.
    pub(crate) fn variants(&self, identity: &Identity) -> Vec<V> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut variants = state
            .records
            .iter()
            .filter(|(id, _)| id == identity)
            .map(|(_, variant)| *variant)
            .collect::<Vec<_>>();
        variants.sort_by_cached_key(|variant| {
            let mut bytes = Vec::with_capacity(V::SIZE);
            variant.encode(&mut bytes);
            bytes
        });
        variants
    }

    /// Note that `identity` was dispatched or drawn as `variant`.
    ///
    /// Appended at once rather than at exit: a guest which is killed is the
    /// usual way a game session ends, and a record lost with it is a hitch
    /// back on the next launch. The append is one small write, made only on
    /// the dispatch which has just paid for a compile far longer than it.
    pub(crate) fn record(&self, identity: &Identity, variant: V) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.failed
            || state.records.len() >= RECORD_LIMIT
            || !state.records.insert((*identity, variant))
        {
            return;
        }
        if let Err(error) = append::<V>(&self.path, &encode_record(identity, &variant)) {
            state.failed = true;
            crate::gpu::trace(format!(
                "pipeline prewarm: writing {:?} failed: {error}",
                self.path
            ));
        }
    }
}

/// Append one record, writing the magic first where the file is new or
/// empty. Records are written whole with `O_APPEND`, so two processes adding
/// to one file interleave records rather than bytes.
fn append<V: Variant>(path: &Path, record: &[u8]) -> std::io::Result<()> {
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    let mut bytes = Vec::with_capacity(V::MAGIC.len() + record.len());
    if file.metadata()?.len() == 0 {
        bytes.extend_from_slice(V::MAGIC);
    }
    bytes.extend_from_slice(record);
    file.write_all(&bytes)
}

fn encode_record<V: Variant>(identity: &Identity, variant: &V) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(IDENTITY_SIZE + V::SIZE);
    bytes.extend_from_slice(identity);
    variant.encode(&mut bytes);
    bytes
}

/// The records of a file, ignoring one a killed writer left half-written at
/// the end. A file with the wrong magic is another layout and yields nothing.
fn decode<V: Variant>(file: &[u8]) -> HashSet<(Identity, V)> {
    let Some(body) = file.strip_prefix(V::MAGIC) else {
        return HashSet::new();
    };
    body.chunks_exact(IDENTITY_SIZE + V::SIZE)
        .take(RECORD_LIMIT)
        .filter_map(|record| {
            let (identity, variant) = record.split_at(IDENTITY_SIZE);
            Some((
                identity.try_into().expect("an identity"),
                V::decode(variant)?,
            ))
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
        let warm = Warm::<[u32; 3]>::open(&path);
        assert!(warm.variants(&one).is_empty());
        warm.record(&one, [64, 1, 1]);
        warm.record(&one, [8, 8, 1]);
        warm.record(&one, [64, 1, 1]);
        warm.record(&other, [32, 1, 1]);
        let reopened = Warm::<[u32; 3]>::open(&path);
        assert_eq!(reopened.variants(&one), vec![[8, 8, 1], [64, 1, 1]]);
        assert_eq!(reopened.variants(&other), vec![[32, 1, 1]]);
        // The repeat was not written twice.
        let length = std::fs::metadata(&path).expect("the file").len() as usize;
        assert_eq!(
            length,
            <[u32; 3]>::MAGIC.len() + 3 * (IDENTITY_SIZE + <[u32; 3]>::SIZE)
        );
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
        let record = IDENTITY_SIZE + <[u32; 3]>::SIZE;
        let mut file = <[u32; 3]>::MAGIC.to_vec();
        file.extend_from_slice(&encode_record(&one, &[16, 1, 1]));
        file.extend_from_slice(&encode_record(&one, &[32, 1, 1])[..record - 1]);
        assert_eq!(
            decode::<[u32; 3]>(&file),
            HashSet::from([(one, [16, 1, 1])])
        );
        let mut zero = <[u32; 3]>::MAGIC.to_vec();
        zero.extend_from_slice(&encode_record(&one, &[0, 1, 1]));
        assert!(decode::<[u32; 3]>(&zero).is_empty());
        let mut foreign = file.clone();
        foreign[0] ^= 1;
        assert!(decode::<[u32; 3]>(&foreign).is_empty());
        assert!(decode::<[u32; 3]>(&[]).is_empty());
    }
}
