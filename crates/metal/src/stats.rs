use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use static_init::dynamic;

macro_rules! counters {
    ($($name:ident = $label:literal),* $(,)?) => {
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        pub enum Counter { $($name),* }
        const COUNTERS: usize = [$(Counter::$name),*].len();
        const NAMES: [&str; COUNTERS] = [$($label),*];
    };
}

counters!(
    CommandBuffers = "command_buffers",
    Draws = "draws",
    Dispatches = "dispatches",
    Blits = "blits",
    Encoders = "encoders",
    Barriers = "barriers",
    PassSplits = "pass_splits",
    EmptyPasses = "empty_passes_skipped",
    DescriptorSets = "descriptor_sets",
    PushDescriptorWrites = "push_descriptor_writes",
    BuffersCreated = "buffers_created",
    BufferBytes = "buffer_bytes",
    SetBytesCalls = "set_bytes_calls",
    SetBytesBytes = "set_bytes_bytes",
    TexturesCreated = "textures_created",
    PipelinesCreated = "pipelines_created",
    RenderPassesCreated = "render_passes_created",
    RenderPassMicros = "render_pass_micros",
    DescriptorLayoutsCreated = "descriptor_layouts_created",
    DescriptorLayoutMicros = "descriptor_layout_micros",
    SubmitMicros = "submit_micros",
    SubmitLockMicros = "submit_lock_micros",
    SubmitFlushMicros = "submit_flush_micros",
    SubmitDriverMicros = "submit_driver_micros",
    SubmissionQueueDepth = "submission_queue_depth_peak",
    FenceWaitMicros = "fence_wait_micros",
    FenceWakeToRetiredMicros = "fence_wake_to_retired_micros",
    DrawableVended = "drawable_vended",
    DrawablePressure = "drawable_pressure",
    DrawableReclaimed = "drawable_reclaimed",
    InFlightContexts = "in_flight_contexts_peak",
    ContextPressure = "context_pressure",
    InFlightTransientPeakBytes = "in_flight_transient_peak_bytes",
    PresentMicros = "present_micros",
    PresentAcquireMicros = "present_acquire_micros",
    PresentAcquireCalls = "present_acquire_calls",
    PresentAcquireTimeouts = "present_acquire_timeouts",
    PresentAcquireWaitMicros = "present_acquire_wait_micros",
    PresentAcquireWaitCalls = "present_acquire_wait_calls",
    PresentRecordMicros = "present_record_micros",
    PresentImageCopies = "present_image_copies",
    PresentSubmitMicros = "present_submit_micros",
    QueuePresentMicros = "queue_present_micros",
    QueuePresentCalls = "queue_present_calls",
    QueuePresentLockMicros = "queue_present_lock_micros",
    QueuePresentDriverMicros = "queue_present_driver_micros",
    ReadbackMicros = "readback_micros",
    BlitMicros = "blit_micros",
    Frames = "frames",
    BufferMicros = "buffer_micros",
    BufferPeakBytes = "buffer_peak_bytes",
    BufferZeroMicros = "buffer_zero_micros",
    BufferBlockMicros = "buffer_block_micros",
    BindMicros = "bind_micros",
    PipelineMicros = "pipeline_micros",
    PipelinePeakMicros = "pipeline_micros_peak",
    PipelinesAtEncode = "pipelines_at_encode",
    PipelineAtEncodePeakMicros = "pipeline_at_encode_micros_peak",
    PipelinesPrewarmed = "pipelines_prewarmed",
    FrameGapPeakMicros = "frame_gap_micros_peak",
    QueueMicros = "queue_micros",
    GpuMicros = "gpu_micros",
    ImmediateCalls = "immediate_calls",
    ImmediateMicros = "immediate_micros",
    DeferredTransfers = "deferred_transfers",
    CopySnapshots = "copy_snapshots",
    Handlers = "completion_handlers",
    HandlerQueueMicros = "completion_handler_queue_micros",
    HandlerQueuePeakMicros = "completion_handler_queue_micros_peak",
    HandlerRunMicros = "completion_handler_run_micros",
    NextDrawableMicros = "next_drawable_micros",
    GuestPresentGapPeakMicros = "guest_present_gap_micros_peak",
);

#[allow(clippy::declare_interior_mutable_const)]
const ZERO: AtomicU64 = AtomicU64::new(0);
static VALUES: [AtomicU64; COUNTERS] = [ZERO; COUNTERS];
/// Running sums that `tick` never resets, so a frame spike can be blamed on
/// what was counted since the frame before it.
static TOTALS: [AtomicU64; COUNTERS] = [ZERO; COUNTERS];

fn env_on(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|value| value != "0")
}

/// `ROSEMARY_METAL_FRAMETRACE`: per-second frame-time percentiles, and one
/// line per late frame naming what the counters did while it was late.
#[inline(always)]
pub fn frame_trace() -> bool {
    #[dynamic]
    static ON: bool = env_on("ROSEMARY_METAL_FRAMETRACE");

    *ON
}

#[inline(always)]
pub fn enabled() -> bool {
    #[dynamic]
    static ON: bool = env_on("ROSEMARY_METAL_STATS") || env_on("ROSEMARY_METAL_FRAMETRACE");

    *ON
}

pub fn add(counter: Counter, amount: u64) {
    if enabled() {
        VALUES[counter as usize].fetch_add(amount, Ordering::Relaxed);
        if frame_trace() {
            TOTALS[counter as usize].fetch_add(amount, Ordering::Relaxed);
        }
    }
}

pub fn count(counter: Counter) {
    add(counter, 1);
}

/// Keep the largest value a counter has been offered this interval.
pub fn peak(counter: Counter, amount: u64) {
    if enabled() {
        VALUES[counter as usize].fetch_max(amount, Ordering::Relaxed);
    }
}

/// Late-frame bookkeeping: gaps this interval, and a smoothed typical gap.
struct Pacing {
    last: Option<Instant>,
    typical_micros: f64,
    gaps: Vec<u64>,
    seen: [u64; COUNTERS],
}

static PACING: std::sync::Mutex<Pacing> = std::sync::Mutex::new(Pacing {
    last: None,
    typical_micros: 0.0,
    gaps: Vec::new(),
    seen: [0; COUNTERS],
});

/// A gap is late when it is well past the recent typical one, and past what a
/// 60 Hz display can excuse.
const LATE_FACTOR: f64 = 1.5;
const LATE_FLOOR_MICROS: u64 = 20_000;
/// Gaps longer than this are a pause (loading, a hidden window), not a hitch,
/// and would drag the typical gap up if they were averaged in.
const PAUSE_MICROS: u64 = 1_000_000;

fn trace_frame(now: Instant) {
    let mut pacing = PACING.lock().expect("pacing");
    let Some(last) = pacing.last.replace(now) else {
        return;
    };
    let gap = (now - last).as_micros() as u64;
    pacing.gaps.push(gap);
    let late = pacing.typical_micros > 0.0
        && gap > LATE_FLOOR_MICROS
        && gap as f64 > pacing.typical_micros * LATE_FACTOR;
    if gap < PAUSE_MICROS {
        pacing.typical_micros = match pacing.typical_micros {
            0.0 => gap as f64,
            typical => typical * 0.95 + gap as f64 * 0.05,
        };
    }
    let mut causes = Vec::new();
    for (index, name) in NAMES.iter().enumerate() {
        let total = TOTALS[index].load(Ordering::Relaxed);
        let delta = total - std::mem::replace(&mut pacing.seen[index], total);
        if late && delta != 0 && !name.contains("_peak") {
            causes.push(format!("{name}+{delta}"));
        }
    }
    if late {
        eprintln!(
            "rosemary: Metal: late frame gap={:.1}ms typical={:.1}ms since={}",
            gap as f64 / 1000.0,
            pacing.typical_micros / 1000.0,
            causes.join(" "),
        );
    }
}

/// Percentiles of this interval's frame gaps, then forget them.
fn report_pacing(seconds: f64) {
    let mut pacing = PACING.lock().expect("pacing");
    let mut gaps = std::mem::take(&mut pacing.gaps);
    if gaps.is_empty() {
        return;
    }
    gaps.sort_unstable();
    let at = |fraction: f64| gaps[((gaps.len() - 1) as f64 * fraction) as usize] as f64 / 1000.0;
    let over = |millis: u64| gaps.iter().filter(|&&gap| gap > millis * 1000).count();
    eprintln!(
        "rosemary: Metal: frame times fps={:.1} p50={:.1}ms p95={:.1}ms p99={:.1}ms max={:.1}ms over20ms={} over33ms={} over50ms={}",
        gaps.len() as f64 / seconds,
        at(0.5),
        at(0.95),
        at(0.99),
        at(1.0),
        over(20),
        over(33),
        over(50),
    );
}

/// Time `body`, adding its duration in microseconds to `counter`.
pub fn timed<T>(counter: Counter, body: impl FnOnce() -> T) -> T {
    if !enabled() {
        return body();
    }
    let start = Instant::now();
    let value = body();
    add(counter, start.elapsed().as_micros() as u64);
    value
}

/// Time the driver building one pipeline: the total, the count, and the
/// slowest single one of the interval, which is what a hitch is.
///
/// `at_encode` is a compile a draw or dispatch waited on, on the thread
/// encoding the frame, rather than one made with the pipeline state. Those
/// are counted apart because they are the hitch a warm cache is meant to
/// remove: the total alone cannot tell a launch that moved its compiles to
/// load time from one that still pays them in play.
pub fn pipeline<T>(at_encode: bool, body: impl FnOnce() -> T) -> T {
    if !enabled() {
        return body();
    }
    let start = Instant::now();
    let value = body();
    let micros = start.elapsed().as_micros() as u64;
    add(Counter::PipelinesCreated, 1);
    add(Counter::PipelineMicros, micros);
    peak(Counter::PipelinePeakMicros, micros);
    if at_encode {
        add(Counter::PipelinesAtEncode, 1);
        peak(Counter::PipelineAtEncodePeakMicros, micros);
    }
    value
}

/// Count a presented frame, and keep the longest wait between two of them:
/// a rate hides a single late frame, and that frame is the stutter.
///
/// The gap includes idle time (a hidden window, a loading pause), so one such
/// interval's peak is a stall of the guest, not necessarily of the renderer.
pub fn frame() {
    if !enabled() {
        return;
    }
    static LAST: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);
    let now = Instant::now();
    if frame_trace() {
        trace_frame(now);
    }
    let last = LAST.lock().expect("frame time").replace(now);
    if let Some(last) = last {
        peak(Counter::FrameGapPeakMicros, (now - last).as_micros() as u64);
    }
    add(Counter::Frames, 1);
}

pub fn timer() -> Option<Instant> {
    enabled().then(Instant::now)
}

pub fn finish_timer(counter: Counter, start: Option<Instant>) {
    if let Some(start) = start {
        add(counter, start.elapsed().as_micros() as u64);
    }
}

/// Report and reset the counters, once per interval.
pub fn tick() {
    if !enabled() {
        return;
    }
    static SINCE: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);
    let mut since = SINCE.lock().expect("statistics interval");
    let start = *since.get_or_insert_with(Instant::now);
    let elapsed = start.elapsed();
    if elapsed < Duration::from_secs(1) {
        return;
    }
    *since = Some(Instant::now());
    let seconds = elapsed.as_secs_f64();
    let line = NAMES
        .iter()
        .enumerate()
        .filter_map(|(index, name)| {
            let value = VALUES[index].swap(0, Ordering::Relaxed);
            if value == 0 {
                return None;
            }
            Some(match name.contains("_peak") {
                true => format!("{name}={value}"),
                false => format!("{name}={:.0}/s", value as f64 / seconds),
            })
        })
        .collect::<Vec<_>>()
        .join(" ");
    eprintln!("rosemary: Metal: stats {line}");
    if frame_trace() {
        report_pacing(seconds);
    }
    report_memory();
    report_shader_cache();
}

/// Live buffer memory, as totals: a leak shows as one of these climbing.
fn report_memory() {
    let Ok(adapters) = crate::vulkan::adapters() else {
        return;
    };
    // A guest that enumerates devices may open several; name the ones in use.
    let heaps = adapters
        .iter()
        .enumerate()
        .filter_map(|(index, adapter)| {
            Some(format!(
                "gpu{index} {}",
                adapter.opened_gpu()?.heap_report()?
            ))
        })
        .collect::<Vec<_>>()
        .join(" ");
    eprintln!(
        "rosemary: Metal: memory shared_buffers={}MiB {heaps}",
        crate::SHARED_BUFFER_BYTES.load(Ordering::Relaxed) >> 20,
    );
}

/// The on-disk shader cache, as totals rather than as a rate.
///
/// Libraries are loaded in a burst at startup and almost never afterwards, so
/// a per-second figure for them is zero for the whole of a run. What is worth
/// seeing is how much of the pack a launch translated and how much it read
/// back: a run whose misses do not fall to zero on the second launch has a
/// cache it cannot write.
fn report_shader_cache() {
    let cache = metal_translate::cache::stats();
    if cache == metal_translate::cache::Stats::default() {
        return;
    }
    eprintln!(
        "rosemary: Metal: shader cache total hits={} misses={} writes={} errors={}",
        cache.hits, cache.misses, cache.writes, cache.errors
    );
}
