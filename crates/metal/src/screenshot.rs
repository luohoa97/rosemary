//! The frame a window last presented, read back out of its own swapchain for
//! the development control surface (`rosemary/src/devctl.rs`).
//!
//! Read out of the swapchain image rather than asked of the compositor, as
//! Cordial's Android runtime does (its ADR-019): it is what the game drew,
//! corners and letterbox included, whatever covers the window or wherever it
//! is, and it needs no portal and no permission. Nothing on this host can
//! photograph a Wayland window otherwise; every route was tried for Cordial
//! and every one was refused.
//!
//! One request at a time. The present that takes it copies the image after
//! the frame's last blit, waits for that submission, and hands the bytes over
//! in the swapchain's own format; converting and encoding is the caller's,
//! off the presentation worker. The wait costs that one present a frame's
//! worth of GPU time, which is the price of a screenshot taken a handful of
//! times a run, rather than a buffer and a copy paid on every frame.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};

use ash::vk;

use crate::gpu::{Gpu, GpuBuffer};

/// One captured frame, in the swapchain's format.
pub struct Shot {
    pub width: u32,
    pub height: u32,
    /// `VkFormat`, raw.
    pub format: i32,
    /// The SDL window it was presented to, by address.
    pub window: usize,
    /// `width * height` texels of four bytes, rows packed.
    pub bytes: Vec<u8>,
}

pub(crate) struct Request {
    window: Option<usize>,
    reply: Sender<Result<Shot, String>>,
}

impl Request {
    pub(crate) fn fail(self, why: impl Into<String>) {
        let _ = self.reply.send(Err(why.into()));
    }
}

static PENDING: Mutex<Option<Request>> = Mutex::new(None);
/// Set while [`PENDING`] holds something, so a present that has nothing to do
/// does not take a lock to find that out.
static WANTED: AtomicBool = AtomicBool::new(false);

/// Successful `vkQueuePresentKHR` calls, every window.
static PRESENTS: AtomicU64 = AtomicU64::new(0);
/// Frames shown by copying into SDL's window surface instead.
static READBACK_PRESENTS: AtomicU64 = AtomicU64::new(0);
static LAST_WIDTH: AtomicU32 = AtomicU32::new(0);
static LAST_HEIGHT: AtomicU32 = AtomicU32::new(0);

/// Set once the control surface is listening. Only then are swapchains made
/// readable: `TRANSFER_SRC` on a presentable image may cost a driver its
/// framebuffer compression, and a player who never asked for a screenshot
/// should not pay for one.
static ENABLED: AtomicBool = AtomicBool::new(false);

/// Make swapchains built from now on readable. Called before the program runs,
/// so its first window's swapchain already is.
pub fn enable() {
    ENABLED.store(true, Ordering::Relaxed);
}

pub(crate) fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// Ask for the next frame presented to `window`, or to any window. A request
/// still waiting is replaced, and its receiver sees the sender go.
pub fn request(window: Option<usize>) -> Receiver<Result<Shot, String>> {
    let (reply, receiver) = channel();
    *PENDING.lock().unwrap_or_else(|e| e.into_inner()) = Some(Request { window, reply });
    WANTED.store(true, Ordering::Release);
    receiver
}

/// Presents through Vulkan WSI since start, every window. A wedged game leaves
/// this fixed while everything else keeps going, which is the reading the
/// Android runtime's freeze was characterised by.
pub fn presents() -> u64 {
    PRESENTS.load(Ordering::Relaxed)
}

/// Frames shown by CPU readback into SDL's surface since start. Not captured.
pub fn readback_presents() -> u64 {
    READBACK_PRESENTS.load(Ordering::Relaxed)
}

/// The extent of the swapchain last presented to.
pub fn last_extent() -> (u32, u32) {
    (
        LAST_WIDTH.load(Ordering::Relaxed),
        LAST_HEIGHT.load(Ordering::Relaxed),
    )
}

pub(crate) fn note_present(extent: vk::Extent2D) {
    PRESENTS.fetch_add(1, Ordering::Relaxed);
    LAST_WIDTH.store(extent.width, Ordering::Relaxed);
    LAST_HEIGHT.store(extent.height, Ordering::Relaxed);
}

pub(crate) fn note_readback_present() {
    READBACK_PRESENTS.fetch_add(1, Ordering::Relaxed);
}

/// The request, if one is waiting for a present to `window`.
pub(crate) fn claim(window: usize) -> Option<Request> {
    if !WANTED.load(Ordering::Acquire) {
        return None;
    }
    let mut pending = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    if pending
        .as_ref()?
        .window
        .is_some_and(|wanted| wanted != window)
    {
        return None;
    }
    WANTED.store(false, Ordering::Release);
    pending.take()
}

/// Bytes per texel for the swapchain formats a copy is taken of.
fn texel_bytes(format: vk::Format) -> Option<u64> {
    match format {
        vk::Format::B8G8R8A8_UNORM
        | vk::Format::B8G8R8A8_SRGB
        | vk::Format::R8G8B8A8_UNORM
        | vk::Format::R8G8B8A8_SRGB
        | vk::Format::A2R10G10B10_UNORM_PACK32
        | vk::Format::A2B10G10R10_UNORM_PACK32 => Some(4),
        _ => None,
    }
}

/// Record the copy of `image`, which the frame's blits have just left in
/// `TRANSFER_DST_OPTIMAL`, and leave it there again for the transition to
/// present. The image must have been made with `TRANSFER_SRC`.
///
/// # Safety
///
/// Recording into `command_buffer`, outside a render pass, with `image`
/// belonging to `gpu`'s device.
pub(crate) unsafe fn record(
    gpu: &'static Gpu,
    command_buffer: vk::CommandBuffer,
    image: vk::Image,
    format: vk::Format,
    extent: vk::Extent2D,
) -> Result<GpuBuffer, String> {
    let bytes = texel_bytes(format)
        .ok_or_else(|| format!("the swapchain format {format:?} is not one a screenshot reads"))?;
    let buffer = gpu.create_buffer(bytes * u64::from(extent.width) * u64::from(extent.height))?;
    let device = &gpu.device;
    let range = vk::ImageSubresourceRange {
        aspect_mask: vk::ImageAspectFlags::COLOR,
        base_mip_level: 0,
        level_count: 1,
        base_array_layer: 0,
        layer_count: 1,
    };
    let to_source = vk::ImageMemoryBarrier::default()
        .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
        .new_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
        .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
        .dst_access_mask(vk::AccessFlags::TRANSFER_READ)
        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .image(image)
        .subresource_range(range);
    let back = vk::ImageMemoryBarrier::default()
        .old_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
        .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
        .src_access_mask(vk::AccessFlags::TRANSFER_READ)
        .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)
        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .image(image)
        .subresource_range(range);
    let to_host = vk::BufferMemoryBarrier::default()
        .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
        .dst_access_mask(vk::AccessFlags::HOST_READ)
        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .buffer(buffer.buffer)
        .offset(0)
        .size(vk::WHOLE_SIZE);
    let copy = vk::BufferImageCopy::default()
        .buffer_offset(0)
        .buffer_row_length(extent.width)
        .buffer_image_height(extent.height)
        .image_subresource(vk::ImageSubresourceLayers {
            aspect_mask: vk::ImageAspectFlags::COLOR,
            mip_level: 0,
            base_array_layer: 0,
            layer_count: 1,
        })
        .image_extent(vk::Extent3D {
            width: extent.width,
            height: extent.height,
            depth: 1,
        });
    // SAFETY: the caller's contract.
    unsafe {
        device.cmd_pipeline_barrier(
            command_buffer,
            vk::PipelineStageFlags::TRANSFER,
            vk::PipelineStageFlags::TRANSFER,
            vk::DependencyFlags::empty(),
            &[],
            &[],
            &[to_source],
        );
        device.cmd_copy_image_to_buffer(
            command_buffer,
            image,
            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
            buffer.buffer,
            &[copy],
        );
        device.cmd_pipeline_barrier(
            command_buffer,
            vk::PipelineStageFlags::TRANSFER,
            vk::PipelineStageFlags::TRANSFER | vk::PipelineStageFlags::HOST,
            vk::DependencyFlags::empty(),
            &[],
            &[to_host],
            &[back],
        );
    }
    Ok(buffer)
}

/// Wait for the submission that made the copy, then answer the request.
pub(crate) fn finish(
    gpu: &'static Gpu,
    done: vk::Fence,
    request: Request,
    buffer: GpuBuffer,
    window: usize,
    format: vk::Format,
    extent: vk::Extent2D,
) {
    let waited = gpu.wait(done);
    let result = waited.map(|()| {
        // SAFETY: the submission completed and the mapping covers the buffer.
        let bytes = unsafe { std::slice::from_raw_parts(buffer.contents, buffer.length as usize) };
        Shot {
            width: extent.width,
            height: extent.height,
            format: format.as_raw(),
            window,
            bytes: bytes.to_vec(),
        }
    });
    gpu.destroy_buffer(buffer);
    let _ = request.reply.send(result);
}
