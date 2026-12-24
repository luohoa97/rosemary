use super::*;

pub(crate) struct ComputePipeline {
    pub gpu: &'static Gpu,
    pub device: objc::object::Id,
    pub module: vk::ShaderModule,
    pub name: std::ffi::CString,
    pub layouts: Layouts,
    pub resources: Vec<ResourceBinding>,
    /// Parallel to `resources`.
    pub inline_samplers: Vec<vk::Sampler>,
    /// One Vulkan pipeline per threadgroup size the guest has dispatched.
    variants: Mutex<crate::hash::FastMap<[u32; 3], vk::Pipeline>>,
    /// What the prewarm record names this pipeline by.
    identity: super::warm::Identity,
    /// Compiles started when the state was made, which a dispatch waits on.
    ahead: super::ahead::Ahead,
    /// What the prebuild file names this state by, once it is kept.
    pub store_id: std::sync::OnceLock<super::prebuild::Id>,
    /// `ROSEMARY_METAL_PROFILE`: what its dispatches are totalled under.
    pub profile_label: Option<std::sync::Arc<str>>,
}

impl ComputePipeline {
    pub fn new(
        gpu: &'static Gpu,
        device: objc::object::Id,
        entry: &EntryArtifact,
    ) -> Result<Self, String> {
        super::expect_stage(entry, Stage::Kernel)?;
        let module = gpu.create_shader_module(&entry.words, &entry.name)?;
        let layouts = layouts_for(gpu, &[&entry.resources])?;
        let pipeline = Self {
            gpu,
            device,
            module,
            name: std::ffi::CString::new(entry.name.as_str())
                .map_err(|_| "entry point name contains a NUL".to_string())?,
            layouts,
            resources: entry.resources.clone(),
            inline_samplers: inline_samplers(gpu, &entry.resources),
            variants: Mutex::new(Default::default()),
            identity: super::warm::identity(&entry.words, &entry.name, gpu.driver_uuid()),
            ahead: Default::default(),
            store_id: Default::default(),
            profile_label: crate::profile::pipeline_label(&[entry]),
        };
        Ok(pipeline)
    }

    /// Start compiling the sizes a previous launch dispatched, beside the
    /// game's other work.
    pub fn compile_ahead(&self) {
        // SAFETY: the state waits for its compiles before it is freed, and
        // `prewarm` only reads fields behind locks or immutable after creation;
        // `device` is never touched from it.
        struct Shared(*const ComputePipeline);
        unsafe impl Send for Shared {}
        let this = Shared(self);
        self.ahead.start(move || {
            let this = this;
            unsafe { &*this.0 }.prewarm();
        });
    }

    /// Compile the sizes this pipeline was dispatched with last launch, so
    /// those dispatches find their variant made. Metal compiles a pipeline
    /// state when it is made, so a game makes them where a compile is
    /// affordable - at load, or on the queue `completionHandler:` creation
    /// runs on - and that is where these belong.
    fn prewarm(&self) {
        let Some(warm) = super::warm::Warm::<[u32; 3]>::get() else {
            return;
        };
        self.compile_recorded(&warm.variants(&self.identity));
    }

    pub(crate) fn compile_ahead_now(&self) {
        self.prewarm();
    }

    /// Compile `sizes`, which come from a record and so are only hints. The
    /// number made.
    pub(crate) fn compile_recorded(&self, sizes: &[[u32; 3]]) -> usize {
        let limits = &self.gpu.limits;
        let mut made = 0;
        for size in sizes {
            let fits = size
                .iter()
                .zip(limits.max_compute_work_group_size)
                .all(|(dimension, limit)| *dimension <= limit)
                && size
                    .iter()
                    .map(|dimension| u64::from(*dimension))
                    .product::<u64>()
                    <= u64::from(limits.max_compute_work_group_invocations);
            if !fits {
                continue;
            }
            match self.compile(*size, false) {
                Ok(_) => {
                    made += 1;
                    crate::stats::count(crate::stats::Counter::PipelinesPrewarmed);
                }
                Err(reason) => gpu::trace(format!("compute prewarm failed: {reason}")),
            }
        }
        made
    }

    /// How many Vulkan pipelines this one has compiled.
    #[cfg(test)]
    pub fn variant_count(&self) -> usize {
        self.ahead.wait();
        self.variants.lock().expect("compute pipeline cache").len()
    }

    /// Whether the variant for `size` is compiled.
    #[cfg(test)]
    pub fn has_variant(&self, size: [u32; 3]) -> bool {
        self.ahead.wait();
        self.variants
            .lock()
            .expect("compute pipeline cache")
            .contains_key(&size)
    }

    /// The Vulkan pipeline for one Metal threadgroup size, compiled now if
    /// no dispatch has asked for it before.
    pub fn variant(&self, size: [u32; 3]) -> Result<vk::Pipeline, String> {
        let made = self
            .variants
            .lock()
            .expect("compute pipeline cache")
            .get(&size)
            .copied();
        if let Some(pipeline) = made {
            return Ok(pipeline);
        }
        // The compiles begun at creation may be making this one.
        self.ahead.wait();
        self.compile(size, true)
    }

    fn compile(&self, size: [u32; 3], at_encode: bool) -> Result<vk::Pipeline, String> {
        // Compiled without the lock held: a driver can take tens of
        // milliseconds, and other encoders drawing with this state must not
        // wait on a variant they do not need.
        if let Some(pipeline) = self
            .variants
            .lock()
            .expect("compute pipeline cache")
            .get(&size)
        {
            return Ok(*pipeline);
        }
        let entries = metal_translate::WORKGROUP_SIZE_SPEC_IDS
            .iter()
            .enumerate()
            .map(|(index, id)| {
                vk::SpecializationMapEntry::default()
                    .constant_id(*id)
                    .offset((index * size_of::<u32>()) as u32)
                    .size(size_of::<u32>())
            })
            .collect::<Vec<_>>();
        let data: [u8; 12] = unsafe { std::mem::transmute(size) };
        let specialization = vk::SpecializationInfo::default()
            .map_entries(&entries)
            .data(&data);
        let stage = vk::PipelineShaderStageCreateInfo::default()
            .stage(vk::ShaderStageFlags::COMPUTE)
            .module(self.module)
            .name(&self.name)
            .specialization_info(&specialization);
        let info = vk::ComputePipelineCreateInfo::default()
            .stage(stage)
            .layout(self.layouts.pipeline);
        // Said before the call, not after: a driver's shader compiler is where a
        // bad module is met, and one that dies there leaves nothing to say it.
        gpu::trace(format!(
            "compiling compute pipeline {} for threadgroup {size:?}",
            self.name.to_string_lossy()
        ));
        // SAFETY: every borrowed structure lives across the call.
        let pipeline = crate::stats::pipeline(at_encode, || unsafe {
            self.gpu
                .device
                .create_compute_pipelines(self.gpu.pipeline_cache(), &[info], None)
        })
        .map_err(|(_, error)| format!("vkCreateComputePipelines failed with {error:?}"))?[0];
        self.gpu.pipeline_created();
        if at_encode && let Some(warm) = super::warm::Warm::<[u32; 3]>::get() {
            warm.record(&self.identity, size);
        }
        if at_encode
            && let (Some(store), Some(id)) = (super::prebuild::Store::get(), self.store_id.get())
        {
            store.compute_variant(id, size);
        }
        let mut cache = self.variants.lock().expect("compute pipeline cache");
        match cache.entry(size) {
            std::collections::hash_map::Entry::Occupied(made) => {
                // Another thread compiled it first; this one was never recorded.
                // SAFETY: a pipeline of this device's which nothing refers to.
                unsafe { self.gpu.device.destroy_pipeline(pipeline, None) };
                Ok(*made.get())
            }
            std::collections::hash_map::Entry::Vacant(slot) => Ok(*slot.insert(pipeline)),
        }
    }
}

pub(super) unsafe extern "C" fn compute_pipeline_device(receiver: Id, _sel: Sel) -> Id {
    // SAFETY: a compute pipeline state of this crate's.
    unsafe { object::body::<ComputePipeline>(receiver) }.device
}

pub(super) unsafe extern "C" fn compute_pipeline_thread_width(receiver: Id, _sel: Sel) -> u64 {
    let state = unsafe { object::body::<ComputePipeline>(receiver) };
    u64::from(state.gpu.limits.max_compute_work_group_invocations.min(32))
}

pub(super) unsafe extern "C" fn compute_pipeline_max_threads(receiver: Id, _sel: Sel) -> u64 {
    let state = unsafe { object::body::<ComputePipeline>(receiver) };
    u64::from(state.gpu.limits.max_compute_work_group_invocations)
}

/// `-[MTLComputePipelineState dealloc]`.
///
/// Every command buffer which bound this state retained it, and released it
/// when its submission retired, so the last reference to go is never one the
/// device is still running.
pub(super) unsafe extern "C" fn compute_pipeline_dealloc(receiver: Id, _sel: Sel) {
    // SAFETY: a compute pipeline state of this crate's.
    let state = unsafe { object::body::<ComputePipeline>(receiver) };
    // Compiles started at creation read this state and make its variants.
    state.ahead.wait();
    if !crate::resource::leaking() {
        let variants = std::mem::take(&mut *state.variants.lock().expect("compute pipeline cache"));
        destroy_variants(state.gpu, variants.into_values());
        state.layouts.destroy(state.gpu);
        unsafe {
            state.gpu.device.destroy_shader_module(
                std::mem::replace(&mut state.module, vk::ShaderModule::null()),
                None,
            )
        };
    }
    objc::arc::release(std::mem::replace(&mut state.device, std::ptr::null_mut()));
    // SAFETY: the body was established by `object::make` and is not read again.
    unsafe { std::ptr::drop_in_place(state as *mut ComputePipeline) };
    objc::arc::finalize(receiver);
}
