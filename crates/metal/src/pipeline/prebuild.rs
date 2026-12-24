//! Every pipeline state a game made, kept whole so the driver can compile
//! them again before the game asks.
//!
//! `warm` remembers which variants of a pipeline were drawn, and the driver's
//! pipeline cache remembers the compiles. Neither helps on the first launch,
//! or after a driver update empties the cache: the game makes its states with
//! nothing compiled and each one pays for the driver. This file holds what
//! the game passed to make them - the translated shaders and the fixed state -
//! and nothing the driver produced, so replaying it compiles every state on
//! worker threads at launch, or ahead of one with `rosemary shaders --prebuild`.
//!
//! The file names no adapter, driver or machine, so one made on a different
//! GPU replays here: that is what would let a file per game version be
//! downloaded rather than built by playing. A record the device cannot make
//! is skipped with a trace line and costs nothing else.
//!
//! Layout: the magic, then records of `tag: u8`, `length: u32`, payload. A
//! pipeline names its shaders by the SHA-256 of their record, so a shader used
//! by many pipelines is stored once. A record torn off by a killed writer is
//! ignored at the end of the file.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex};

use metal_translate::EntryArtifact;
use sha2::{Digest, Sha256};

use super::render::{
    COLOR_ATTACHMENTS, ColorAttachment, RenderPipelineDescriptor, RenderVariantKey,
};
use super::warm::Variant;
use crate::resource::{VERTEX_SLOTS, VertexAttribute, VertexLayout};

const MAGIC: &[u8; 8] = b"RMPIPE01";
const FILE: &str = "pipeline-states.bin";
/// Past this nothing new is written, so a game which makes a fresh state
/// every frame cannot fill the disk.
const FILE_LIMIT: u64 = 256 << 20;
const ID_SIZE: usize = 32;
const RECORD_HEADER: usize = 1 + size_of::<u32>();

const TAG_SHADER: u8 = 1;
const TAG_RENDER: u8 = 2;
const TAG_COMPUTE: u8 = 3;
const TAG_RENDER_VARIANT: u8 = 4;
const TAG_COMPUTE_VARIANT: u8 = 5;

/// The name of a record: the hash of its tag and payload.
pub(crate) type Id = [u8; ID_SIZE];

/// Where each kept state is in the replay: false while a worker compiles it,
/// true once done. Only so the game's own request for one can be told apart
/// as a hit, a duplicate of work in flight, or a state the replay never had.
static PHASES: LazyLock<Mutex<HashMap<Id, bool>>> = LazyLock::new(Default::default);
static ASKED_DONE: AtomicUsize = AtomicUsize::new(0);
static ASKED_IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);
static ASKED_UNKNOWN: AtomicUsize = AtomicUsize::new(0);

/// The game made the state `id` itself.
pub(crate) fn game_asked(id: &Id) {
    let phase = PHASES.lock().unwrap_or_else(|e| e.into_inner()).get(id).copied();
    let (counter, what) = match phase {
        Some(true) => (&ASKED_DONE, "already replayed"),
        Some(false) => (&ASKED_IN_FLIGHT, "compiled twice: replay has it in flight"),
        None => (&ASKED_UNKNOWN, "not in the replay"),
    };
    let n = counter.fetch_add(1, Ordering::Relaxed) + 1;
    if phase == Some(false) {
        crate::gpu::trace(format!("pipeline prebuild: game asked for a state {what} (#{n})"));
    }
}

fn asked_summary() -> String {
    format!(
        "game asked: {} replayed, {} in flight (duplicates), {} not in replay",
        ASKED_DONE.load(Ordering::Relaxed),
        ASKED_IN_FLIGHT.load(Ordering::Relaxed),
        ASKED_UNKNOWN.load(Ordering::Relaxed)
    )
}

fn id_of(tag: u8, payload: &[u8]) -> Id {
    let mut hasher = Sha256::new();
    hasher.update([tag]);
    hasher.update(payload);
    hasher.finalize().into()
}

fn record(tag: u8, payload: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(RECORD_HEADER + payload.len());
    bytes.push(tag);
    bytes.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    bytes.extend_from_slice(payload);
    bytes
}

pub(crate) struct Store {
    path: PathBuf,
    state: Mutex<State>,
}

struct State {
    known: HashSet<Id>,
    length: u64,
    failed: bool,
}

impl Store {
    pub(crate) fn get() -> Option<&'static Self> {
        static STORE: LazyLock<Option<Store>> = LazyLock::new(|| {
            if std::env::var_os("ROSEMARY_METAL_PREWARM").is_some_and(|value| value == "0") {
                return None;
            }
            let directory = metal_translate::cache::directory()?;
            Some(Store::open(&directory.join(FILE)))
        });
        STORE.as_ref()
    }

    pub(crate) fn open(path: &Path) -> Self {
        let file = std::fs::read(path).unwrap_or_default();
        let mut known = HashSet::new();
        let mut length = 0;
        // A file which is not this layout is left alone rather than appended to.
        let foreign = !file.is_empty() && !file.starts_with(MAGIC);
        if file.starts_with(MAGIC) {
            length = file.len() as u64;
            for (tag, payload) in records(&file) {
                known.insert(id_of(tag, payload));
            }
        }
        Self {
            path: path.to_owned(),
            state: Mutex::new(State {
                known,
                length,
                failed: foreign,
            }),
        }
    }

    /// Keep a render pipeline state, returning its name for variants.
    pub(crate) fn render(
        &self,
        vertex: &EntryArtifact,
        fragment: &EntryArtifact,
        descriptor: &RenderPipelineDescriptor,
        layouts: &[VertexLayout; VERTEX_SLOTS],
        attributes: &[VertexAttribute; VERTEX_SLOTS],
    ) -> Id {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::new();
        let vertex = state.shader(vertex, &mut out);
        let fragment = state.shader(fragment, &mut out);
        let mut payload = Vec::new();
        payload.extend_from_slice(&vertex);
        payload.extend_from_slice(&fragment);
        encode_state(&mut payload, descriptor, layouts, attributes);
        let id = state.add(TAG_RENDER, &payload, &mut out);
        state.flush(&self.path, &out);
        id
    }

    pub(crate) fn compute(&self, entry: &EntryArtifact) -> Id {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::new();
        let shader = state.shader(entry, &mut out);
        let id = state.add(TAG_COMPUTE, &shader, &mut out);
        state.flush(&self.path, &out);
        id
    }

    pub(crate) fn render_variant(&self, pipeline: &Id, variant: &RenderVariantKey) {
        let mut payload = pipeline.to_vec();
        variant.encode(&mut payload);
        self.variant(TAG_RENDER_VARIANT, &payload);
    }

    pub(crate) fn compute_variant(&self, pipeline: &Id, size: [u32; 3]) {
        let mut payload = pipeline.to_vec();
        size.encode(&mut payload);
        self.variant(TAG_COMPUTE_VARIANT, &payload);
    }

    fn variant(&self, tag: u8, payload: &[u8]) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::new();
        state.add(tag, payload, &mut out);
        state.flush(&self.path, &out);
    }
}

impl State {
    /// Named by content every time: a freed library's address is reused, and a
    /// state kept under another shader's name crashes the driver on replay.
    fn shader(&mut self, entry: &EntryArtifact, out: &mut Vec<u8>) -> Id {
        let payload = metal_translate::cache::encode_entry(entry);
        self.add(TAG_SHADER, &payload, out)
    }

    /// Queue a record in `out` unless it is already kept.
    fn add(&mut self, tag: u8, payload: &[u8], out: &mut Vec<u8>) -> Id {
        let id = id_of(tag, payload);
        if self.known.insert(id) {
            out.extend_from_slice(&record(tag, payload));
        }
        id
    }

    fn flush(&mut self, path: &Path, out: &[u8]) {
        if out.is_empty() || self.failed || self.length >= FILE_LIMIT {
            return;
        }
        let mut bytes = Vec::with_capacity(MAGIC.len() + out.len());
        if self.length == 0 {
            bytes.extend_from_slice(MAGIC);
        }
        bytes.extend_from_slice(out);
        // Whole records with `O_APPEND`, so two processes interleave records
        // and never bytes.
        let written = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .and_then(|mut file| file.write_all(&bytes));
        match written {
            Ok(()) => self.length += bytes.len() as u64,
            Err(error) => {
                self.failed = true;
                crate::gpu::trace(format!(
                    "pipeline prebuild: writing {path:?} failed: {error}"
                ));
            }
        }
    }
}

/// The records of a file, stopping at a torn one.
fn records(file: &[u8]) -> impl Iterator<Item = (u8, &[u8])> {
    let mut rest = file.strip_prefix(MAGIC.as_slice()).unwrap_or_default();
    std::iter::from_fn(move || {
        let tag = *rest.first()?;
        let length = u32::from_le_bytes(rest.get(1..RECORD_HEADER)?.try_into().ok()?) as usize;
        let payload = rest.get(RECORD_HEADER..RECORD_HEADER.checked_add(length)?)?;
        rest = &rest[RECORD_HEADER + length..];
        Some((tag, payload))
    })
}

fn encode_state(
    out: &mut Vec<u8>,
    descriptor: &RenderPipelineDescriptor,
    layouts: &[VertexLayout; VERTEX_SLOTS],
    attributes: &[VertexAttribute; VERTEX_SLOTS],
) {
    let mut word = |value: u64| out.extend_from_slice(&value.to_le_bytes());
    word(descriptor.sample_count);
    word(descriptor.input_topology);
    word(descriptor.depth_format);
    word(descriptor.stencil_format);
    word(u64::from(descriptor.alpha_to_coverage));
    word(u64::from(descriptor.alpha_to_one));
    word(u64::from(descriptor.rasterization));
    for color in &descriptor.colors {
        word(color.pixel_format);
        word(u64::from(color.blending));
        word(color.source_rgb);
        word(color.destination_rgb);
        word(color.rgb_operation);
        word(color.source_alpha);
        word(color.destination_alpha);
        word(color.alpha_operation);
        word(color.write_mask);
    }
    for layout in layouts {
        word(layout.stride);
        word(layout.step_function);
        word(layout.step_rate);
    }
    for attribute in attributes {
        word(attribute.format);
        word(attribute.offset);
        word(attribute.buffer_index);
    }
}

struct RenderRecord {
    vertex: Id,
    fragment: Id,
    descriptor: RenderPipelineDescriptor,
    layouts: [VertexLayout; VERTEX_SLOTS],
    attributes: [VertexAttribute; VERTEX_SLOTS],
}

// SAFETY: the descriptor's object fields are all null, so there is nothing
// behind them to share.
unsafe impl Sync for RenderRecord {}

fn decode_render(payload: &[u8]) -> Option<RenderRecord> {
    let vertex: Id = payload.get(..ID_SIZE)?.try_into().ok()?;
    let fragment: Id = payload.get(ID_SIZE..2 * ID_SIZE)?.try_into().ok()?;
    let mut words = payload[2 * ID_SIZE..]
        .as_chunks::<{ size_of::<u64>() }>()
        .0
        .iter()
        .map(|word| u64::from_le_bytes(*word));
    let count = 7 + COLOR_ATTACHMENTS * 9 + VERTEX_SLOTS * 6;
    if payload[2 * ID_SIZE..].len() != count * size_of::<u64>() {
        return None;
    }
    let mut next = || words.next();
    let sample_count = next()?;
    let input_topology = next()?;
    let depth_format = next()?;
    let stencil_format = next()?;
    let alpha_to_coverage = next()? != 0;
    let alpha_to_one = next()? != 0;
    let rasterization = next()? != 0;
    let mut colors = [ColorAttachment::default(); COLOR_ATTACHMENTS];
    for color in &mut colors {
        *color = ColorAttachment {
            pixel_format: next()?,
            blending: next()? != 0,
            source_rgb: next()?,
            destination_rgb: next()?,
            rgb_operation: next()?,
            source_alpha: next()?,
            destination_alpha: next()?,
            alpha_operation: next()?,
            write_mask: next()?,
        };
    }
    let mut layouts = [VertexLayout::default(); VERTEX_SLOTS];
    for layout in &mut layouts {
        *layout = VertexLayout {
            stride: next()?,
            step_function: next()?,
            step_rate: next()?,
        };
    }
    let mut attributes = [VertexAttribute::default(); VERTEX_SLOTS];
    for attribute in &mut attributes {
        *attribute = VertexAttribute {
            format: next()?,
            offset: next()?,
            buffer_index: next()?,
        };
    }
    Some(RenderRecord {
        vertex,
        fragment,
        // The object fields are what the guest's own descriptor held; making
        // a pipeline reads none of them.
        descriptor: RenderPipelineDescriptor {
            vertex_buffers: std::ptr::null_mut(),
            fragment_buffers: std::ptr::null_mut(),
            vertex_function: std::ptr::null_mut(),
            fragment_function: std::ptr::null_mut(),
            vertex_descriptor: std::ptr::null_mut(),
            colors,
            depth_format,
            stencil_format,
            sample_count,
            alpha_to_coverage,
            alpha_to_one,
            rasterization,
            input_topology,
            color_objects: std::ptr::null_mut(),
        },
        layouts,
        attributes,
    })
}

/// Replay the kept pipeline states in the background if the driver has nothing
/// compiled for them, so the game finds them made when it asks. With a warm
/// cache they cost a lookup each and the game's own creation is as cheap.
pub(crate) fn start(gpu: &'static crate::gpu::Gpu) {
    if !gpu.pipeline_cache_cold() || Store::get().is_none() {
        return;
    }
    // Few threads at low priority: the game is loading beside them, and an
    // integrated GPU's driver compiles on the same cores.
    let threads = (std::thread::available_parallelism().map_or(1, |n| n.get()) / 4).clamp(1, 2);
    let spawned = std::thread::Builder::new()
        .name("metal:prebuild".to_owned())
        .spawn(move || {
            let started = std::time::Instant::now();
            let report = run_with(gpu, threads, true);
            crate::gpu::trace(format!(
                "pipeline prebuild: {} render, {} compute states, {} variants, {} skipped, {:.1}s; {}",
                report.render,
                report.compute,
                report.variants,
                report.skipped,
                started.elapsed().as_secs_f64(),
                asked_summary()
            ));
            crate::gpu::milestone("pipeline prebuild finished");
        });
    if let Err(error) = spawned {
        crate::gpu::trace(format!("pipeline prebuild: no thread: {error}"));
    }
}

/// What a replay did.
#[derive(Debug, Default)]
pub struct Report {
    pub render: usize,
    pub compute: usize,
    pub variants: usize,
    /// Records which could not be made here, or were damaged.
    pub skipped: usize,
}

/// Make every kept pipeline state on `threads` workers and drop it again, so
/// the driver has compiled each into the device's pipeline cache.
pub(crate) fn replay(gpu: &'static crate::gpu::Gpu, threads: usize) -> Report {
    run_with(gpu, threads, false)
}

fn run_with(gpu: &'static crate::gpu::Gpu, threads: usize, low_priority: bool) -> Report {
    let Some(store) = Store::get() else {
        return Report::default();
    };
    let file = std::fs::read(&store.path).unwrap_or_default();
    run(gpu, &file, threads, low_priority)
}

/// Lower the calling thread's priority, where the host lets a thread have its own.
fn lower_priority() {
    #[cfg(target_os = "linux")]
    {
        /// Nice value of a replay thread: behind the game's, ahead of idle.
        const REPLAY_NICE: libc::c_int = 10;
        // SAFETY: `gettid` and `setpriority` take no pointers; failure leaves
        // the priority as it was.
        unsafe {
            let tid = libc::syscall(libc::SYS_gettid) as libc::id_t;
            libc::setpriority(libc::PRIO_PROCESS, tid, REPLAY_NICE);
        }
    }
}

fn run(gpu: &'static crate::gpu::Gpu, file: &[u8], threads: usize, low_priority: bool) -> Report {
    let mut shaders: HashMap<Id, EntryArtifact> = HashMap::new();
    let mut render = Vec::new();
    let mut compute = Vec::new();
    let mut render_variants: HashMap<Id, Vec<RenderVariantKey>> = HashMap::new();
    let mut compute_variants: HashMap<Id, Vec<[u32; 3]>> = HashMap::new();
    let mut report = Report::default();
    for (tag, payload) in records(file) {
        let id = id_of(tag, payload);
        let kept = match tag {
            TAG_SHADER => metal_translate::cache::decode_entry(payload)
                .map(|entry| drop(shaders.insert(id, entry))),
            TAG_RENDER => decode_render(payload).map(|record| render.push((id, record))),
            TAG_COMPUTE => payload
                .try_into()
                .ok()
                .map(|shader: Id| compute.push((id, shader))),
            TAG_RENDER_VARIANT | TAG_COMPUTE_VARIANT => {
                let split = payload
                    .split_at_checked(ID_SIZE)
                    .and_then(|(pipeline, rest)| Some((Id::try_from(pipeline).ok()?, rest)));
                split.and_then(|(pipeline, rest)| {
                    if tag == TAG_RENDER_VARIANT {
                        render_variants
                            .entry(pipeline)
                            .or_default()
                            .push(RenderVariantKey::decode(rest)?);
                    } else {
                        compute_variants
                            .entry(pipeline)
                            .or_default()
                            .push(<[u32; 3]>::decode(rest)?);
                    }
                    Some(())
                })
            }
            _ => None,
        };
        if kept.is_none() {
            report.skipped += 1;
        }
    }
    let total = render.len() + compute.len();
    let next = AtomicUsize::new(0);
    let made = Mutex::new(Report::default());
    std::thread::scope(|scope| {
        for _ in 0..threads.max(1) {
            scope.spawn(|| {
                if low_priority {
                    lower_priority();
                }
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    if index >= total {
                        return;
                    }
                    let key = if index < render.len() {
                        render[index].0
                    } else {
                        compute[index - render.len()].0
                    };
                    PHASES.lock().unwrap_or_else(|e| e.into_inner()).insert(key, false);
                    let outcome = if index < render.len() {
                        let (id, record) = &render[index];
                        make_render(
                            gpu,
                            record,
                            &shaders,
                            render_variants.get(id).map_or(&[][..], Vec::as_slice),
                        )
                    } else {
                        let (id, shader) = &compute[index - render.len()];
                        make_compute(
                            gpu,
                            shader,
                            &shaders,
                            compute_variants.get(id).map_or(&[][..], Vec::as_slice),
                        )
                    };
                    PHASES.lock().unwrap_or_else(|e| e.into_inner()).insert(key, true);
                    let mut made = made.lock().unwrap_or_else(|e| e.into_inner());
                    match outcome {
                        Some((variants, is_render)) => {
                            made.variants += variants;
                            if is_render {
                                made.render += 1;
                            } else {
                                made.compute += 1;
                            }
                        }
                        None => made.skipped += 1,
                    }
                }
            });
        }
    });
    let made = made.into_inner().unwrap_or_else(|e| e.into_inner());
    Report {
        render: made.render,
        compute: made.compute,
        variants: made.variants,
        skipped: report.skipped + made.skipped,
    }
}

/// The variants compiled and `true`, or `None` where the state could not be made.
fn make_render(
    gpu: &'static crate::gpu::Gpu,
    record: &RenderRecord,
    shaders: &HashMap<Id, EntryArtifact>,
    variants: &[RenderVariantKey],
) -> Option<(usize, bool)> {
    let vertex = shaders.get(&record.vertex)?;
    let fragment = shaders.get(&record.fragment)?;
    let state = match super::render::RenderPipeline::new(
        gpu,
        vertex,
        fragment,
        &record.descriptor,
        &record.layouts,
        &record.attributes,
    ) {
        Ok(state) => state,
        Err(reason) => {
            crate::gpu::trace(format!("pipeline prebuild: render state skipped: {reason}"));
            return None;
        }
    };
    state.compile_ahead_now();
    let count = state.compile_recorded(variants);
    // The dealloc a guest's release runs, which owns the teardown.
    let object = crate::object::make(c"RosemaryMTLRenderPipelineState", state);
    objc::arc::release(object);
    Some((count, true))
}

fn make_compute(
    gpu: &'static crate::gpu::Gpu,
    shader: &Id,
    shaders: &HashMap<Id, EntryArtifact>,
    sizes: &[[u32; 3]],
) -> Option<(usize, bool)> {
    let entry = shaders.get(shader)?;
    let state = match super::compute::ComputePipeline::new(gpu, std::ptr::null_mut(), entry) {
        Ok(state) => state,
        Err(reason) => {
            crate::gpu::trace(format!(
                "pipeline prebuild: compute state skipped: {reason}"
            ));
            return None;
        }
    };
    state.compile_ahead_now();
    let count = state.compile_recorded(sizes);
    let object = crate::object::make(c"RosemaryMTLComputePipelineState", state);
    objc::arc::release(object);
    Some((count, false))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let directory = std::env::temp_dir().join(format!(
            "rosemary-prebuild-test-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).expect("a scratch directory");
        directory.join(FILE)
    }

    fn state_record() -> Vec<u8> {
        let mut layouts = [VertexLayout::default(); VERTEX_SLOTS];
        layouts[3].stride = 48;
        let mut attributes = [VertexAttribute::default(); VERTEX_SLOTS];
        attributes[1] = VertexAttribute {
            format: 30,
            offset: 12,
            buffer_index: 3,
        };
        let mut colors = [ColorAttachment::default(); COLOR_ATTACHMENTS];
        colors[0].pixel_format = 80;
        colors[0].blending = true;
        colors[0].write_mask = 15;
        let descriptor = RenderPipelineDescriptor {
            vertex_buffers: std::ptr::null_mut(),
            fragment_buffers: std::ptr::null_mut(),
            vertex_function: std::ptr::null_mut(),
            fragment_function: std::ptr::null_mut(),
            vertex_descriptor: std::ptr::null_mut(),
            colors,
            depth_format: 252,
            stencil_format: 0,
            sample_count: 4,
            alpha_to_coverage: true,
            alpha_to_one: false,
            rasterization: true,
            input_topology: 3,
            color_objects: std::ptr::null_mut(),
        };
        let mut payload = [1u8; 2 * ID_SIZE].to_vec();
        encode_state(&mut payload, &descriptor, &layouts, &attributes);
        payload
    }

    #[test]
    fn a_render_state_survives_its_record() {
        let record = decode_render(&state_record()).expect("a state");
        assert_eq!(record.vertex, [1; ID_SIZE]);
        assert_eq!(record.descriptor.sample_count, 4);
        assert!(record.descriptor.alpha_to_coverage && !record.descriptor.alpha_to_one);
        assert_eq!(record.descriptor.colors[0].pixel_format, 80);
        assert!(record.descriptor.colors[0].blending);
        assert_eq!(record.layouts[3].stride, 48);
        assert_eq!(record.attributes[1].buffer_index, 3);
        assert_eq!(record.descriptor.input_topology, 3);
    }

    #[test]
    fn a_truncated_state_is_refused() {
        let mut payload = state_record();
        payload.pop();
        assert!(decode_render(&payload).is_none());
        assert!(decode_render(&payload[..10]).is_none());
    }

    #[test]
    fn records_are_kept_once_and_a_torn_tail_is_ignored() {
        let path = scratch("once");
        let store = Store::open(&path);
        let mut state = store.state.lock().expect("state");
        let mut out = Vec::new();
        let one = state.add(TAG_COMPUTE, &[7; ID_SIZE], &mut out);
        let again = state.add(TAG_COMPUTE, &[7; ID_SIZE], &mut out);
        assert_eq!(one, again);
        state.add(TAG_COMPUTE, &[8; ID_SIZE], &mut out);
        state.flush(&path, &out);
        drop(state);
        let mut file = std::fs::read(&path).expect("the file");
        let whole = file.len();
        assert_eq!(whole, MAGIC.len() + 2 * (RECORD_HEADER + ID_SIZE));
        file.extend_from_slice(&record(TAG_COMPUTE, &[9; ID_SIZE])[..10]);
        assert_eq!(records(&file).count(), 2);
        // A reopened store knows what the file holds and does not write it again.
        let reopened = Store::open(&path);
        assert_eq!(reopened.state.lock().expect("state").known.len(), 2);
        let _ = std::fs::remove_dir_all(path.parent().expect("a directory"));
    }

    #[test]
    fn a_shader_at_a_reused_address_is_kept_under_its_own_name() {
        let path = scratch("reused");
        let store = Store::open(&path);
        let mut entry = EntryArtifact {
            name: "first".to_owned(),
            stage: metal_translate::ir::Stage::Kernel,
            words: vec![1, 2, 3],
            resources: Vec::new(),
            required: metal_translate::RequiredFeatures {
                capabilities: Vec::new(),
                extensions: Vec::new(),
            },
            vertex_inputs: Vec::new(),
            varyings: Vec::new(),
        };
        let first = store.compute(&entry);
        entry.words = vec![4, 5, 6];
        let second = store.compute(&entry);
        assert_ne!(first, second);
        let file = std::fs::read(&path).expect("the file");
        let kept = records(&file)
            .filter(|(tag, _)| *tag == TAG_SHADER)
            .filter_map(|(_, payload)| metal_translate::cache::decode_entry(payload))
            .collect::<Vec<_>>();
        assert_eq!(kept.len(), 2);
        assert_eq!(kept[1], entry);
        let _ = std::fs::remove_dir_all(path.parent().expect("a directory"));
    }

    #[test]
    fn a_file_with_another_magic_holds_nothing() {
        let mut file = MAGIC.to_vec();
        file.extend_from_slice(&record(TAG_COMPUTE, &[1; ID_SIZE]));
        file[0] ^= 1;
        assert_eq!(records(&file).count(), 0);
    }
}
