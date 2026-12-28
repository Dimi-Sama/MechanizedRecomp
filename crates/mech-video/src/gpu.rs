//! The Vulkan device, memory, images, and the window's images.

use anyhow::{Context, Result, bail};
use ash::{Device, Entry, Instance, khr, vk};
#[cfg(feature = "window")]
use raw_window_handle::{RawDisplayHandle, RawWindowHandle};
use std::collections::BTreeMap;
use std::ffi::CStr;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

/// The size of the window as its system told the program, for systems where Vulkan cannot say it, like Wayland.
static TOLD: Mutex<[u32; 2]> = Mutex::new([1280, 720]);
/// Call it with the window's first size and whenever that changes.
pub fn window_size(size: [u32; 2]) {
    *TOLD.lock().unwrap() = size;
}

#[cfg(feature = "window")]
pub struct Window {
    pub display: RawDisplayHandle,
    pub window: RawWindowHandle,
}
#[cfg(feature = "window")]
impl Window {
    fn extensions(&self) -> Result<&'static [*const std::ffi::c_char]> {
        Ok(ash_window::enumerate_required_extensions(self.display)?)
    }
    /// # Safety
    /// The window must live as long as the surface.
    unsafe fn surface(&self, entry: &Entry, instance: &Instance) -> Result<vk::SurfaceKHR> {
        // SAFETY: the caller keeps the window, and the instance has the extensions that it needs.
        Ok(unsafe { ash_window::create_surface(entry, instance, self.display, self.window, None)? })
    }
}
/// The screen of a PS5, which there is one of.
#[cfg(mech_ps5)]
pub struct Window;
#[cfg(mech_ps5)]
impl Window {
    fn extensions(&self) -> Result<&'static [*const std::ffi::c_char]> {
        static NAMES: [&CStr; 2] = [khr::surface::NAME, khr::display::NAME];
        Ok(Box::leak(NAMES.map(CStr::as_ptr).into()))
    }
    /// # Safety
    /// The instance must have been made with [`Window::extensions`].
    unsafe fn surface(&self, entry: &Entry, instance: &Instance) -> Result<vk::SurfaceKHR> {
        let display = khr::display::Instance::new(entry, instance);
        // SAFETY: as the caller promises; every value comes from the calls before.
        unsafe {
            for p in instance.enumerate_physical_devices()? {
                let Some(d) = display.get_physical_device_display_properties(p)?.first().map(|d| d.display) else {
                    continue;
                };
                // The largest and fastest one comes first.
                let modes = display.get_display_mode_properties(p, d)?;
                let mode = modes.first().context("the screen has no modes")?;
                let size = mode.parameters.visible_region;
                eprintln!("screen: {}x{} at {} mHz", size.width, size.height, mode.parameters.refresh_rate);
                window_size([size.width, size.height]);
                let info = vk::DisplaySurfaceCreateInfoKHR::default()
                    .display_mode(mode.display_mode)
                    .transform(vk::SurfaceTransformFlagsKHR::IDENTITY)
                    .alpha_mode(vk::DisplayPlaneAlphaFlagsKHR::OPAQUE)
                    .image_extent(size);
                return Ok(display.create_display_plane_surface(&info, None)?);
            }
        }
        bail!("no screen")
    }
}
/// The driver is a part of the program there, and there is nothing to load.
#[cfg(mech_ps5)]
fn vulkan() -> Result<Entry> {
    unsafe extern "system" {
        fn vk_icdGetInstanceProcAddr(instance: vk::Instance, name: *const std::ffi::c_char) -> vk::PFN_vkVoidFunction;
    }
    let first = ash::StaticFn { get_instance_proc_addr: vk_icdGetInstanceProcAddr };
    // SAFETY: the driver's own function, which stays.
    Ok(unsafe { Entry::from_static_fn(first) })
}
#[cfg(not(mech_ps5))]
fn vulkan() -> Result<Entry> {
    // SAFETY: the system's Vulkan library, which every program may load.
    unsafe { Entry::load() }.context("no Vulkan driver")
}
/// There is none in a build without the feature `window`.
#[cfg(not(any(mech_ps5, feature = "window")))]
pub enum Window {}
#[cfg(not(any(mech_ps5, feature = "window")))]
impl Window {
    fn extensions(&self) -> Result<&'static [*const std::ffi::c_char]> {
        match *self {}
    }
    /// # Safety
    /// Cannot be called.
    unsafe fn surface(&self, _: &Entry, _: &Instance) -> Result<vk::SurfaceKHR> {
        match *self {}
    }
}

pub struct Gpu {
    _entry: Entry,
    pub instance: Instance,
    pub device: Device,
    pub physical: vk::PhysicalDevice,
    /// Has memory of its own, behind a bus.
    discrete: bool,
    pub family: u32,
    pub queue: vk::Queue,
    pub push: khr::push_descriptor::Device,
    pub anisotropy: f32,
    /// The most bytes of a storage buffer that shaders reach.
    pub longest: u32,
    memory: vk::PhysicalDeviceMemoryProperties,
    blocks: Vec<Block>,
    surface: Option<(khr::surface::Instance, vk::SurfaceKHR)>,
    pub name: String,
}

/// Device memory is taken in big pieces; images share them.
struct Block {
    memory: vk::DeviceMemory,
    kind: u32,
    size: u64,
    /// Free ranges: start and length.
    free: BTreeMap<u64, u64>,
}
const BLOCK: u64 = 64 << 20;

#[derive(Clone, Copy)]
pub struct Piece {
    block: usize,
    start: u64,
    size: u64,
}

pub struct Image {
    pub image: vk::Image,
    pub piece: Piece,
    pub format: vk::Format,
    pub size: [u32; 3],
    pub aspect: vk::ImageAspectFlags,
    pub layout: vk::ImageLayout,
    pub layers: u32,
    pub levels: u32,
}

static WANTED: Mutex<String> = Mutex::new(String::new());
/// Chooses the GPU whose name contains this, if there is one. `MECH_GPU` wins over it.
pub fn prefer(name: &str) {
    *WANTED.lock().unwrap() = name.into();
}

/// A GPU that can be used.
pub struct Card {
    pub name: String,
    /// The driver's name and version, and that of Vulkan.
    pub driver: String,
}

pub fn cards() -> Result<Vec<Card>> {
    // SAFETY: the calls follow the Vulkan specification, and the instance is not used after its end.
    unsafe {
        let entry = vulkan()?;
        let app = vk::ApplicationInfo::default().api_version(vk::API_VERSION_1_3);
        let instance = entry.create_instance(&vk::InstanceCreateInfo::default().application_info(&app), None)?;
        let all = instance.enumerate_physical_devices().map(|all| {
            let new =
                |p: &vk::PhysicalDevice| instance.get_physical_device_properties(*p).api_version >= vk::API_VERSION_1_3;
            let card = |p| {
                let mut more = vk::PhysicalDeviceVulkan12Properties::default();
                let mut props = vk::PhysicalDeviceProperties2::default().push_next(&mut more);
                instance.get_physical_device_properties2(p, &mut props);
                let props = props.properties;
                let text =
                    |t: std::result::Result<&std::ffi::CStr, _>| t.unwrap_or(c"?").to_string_lossy().into_owned();
                let v = props.api_version;
                let vulkan = [vk::api_version_major(v), vk::api_version_minor(v), vk::api_version_patch(v)];
                let [name, info] = [text(more.driver_name_as_c_str()), text(more.driver_info_as_c_str())];
                let driver = format!("{name} {info}, Vulkan {}.{}.{}", vulkan[0], vulkan[1], vulkan[2]);
                Card { name: text(props.device_name_as_c_str()), driver }
            };
            all.into_iter().filter(new).map(card).collect()
        });
        instance.destroy_instance(None);
        Ok(all?)
    }
}

/// Host-visible memory that stays mapped.
pub struct Buffer {
    pub buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    pub mapped: *mut u8,
    pub size: u64,
}
// SAFETY: the mapping stays valid until the buffer is destroyed, and the renderer has one owner.
unsafe impl Send for Buffer {}

impl Gpu {
    /// Picks the GPU that the user wants, else a discrete one before an integrated one.
    pub fn new(window: Option<&Window>) -> Result<Gpu> {
        // SAFETY: the calls below follow the Vulkan specification; every pointer lives through its call.
        unsafe {
            let entry = vulkan()?;
            let app = vk::ApplicationInfo::default().api_version(vk::API_VERSION_1_3);
            let mut extensions = Vec::new();
            if let Some(w) = window {
                extensions.extend(w.extensions()?);
            }
            let layers: Vec<*const i8> = if std::env::var_os("MECH_VALIDATE").is_some() {
                vec![c"VK_LAYER_KHRONOS_validation".as_ptr()]
            } else {
                Vec::new()
            };
            let info = vk::InstanceCreateInfo::default()
                .application_info(&app)
                .enabled_extension_names(&extensions)
                .enabled_layer_names(&layers);
            let instance = entry.create_instance(&info, None).context("creating a Vulkan instance")?;
            let surface = match window {
                Some(w) => {
                    let s = w.surface(&entry, &instance)?;
                    Some((khr::surface::Instance::new(&entry, &instance), s))
                }
                None => None,
            };

            let wanted = std::env::var("MECH_GPU").unwrap_or_else(|_| WANTED.lock().unwrap().clone()).to_lowercase();
            let mut names: Vec<&CStr> = vec![khr::push_descriptor::NAME];
            if surface.is_some() {
                names.push(khr::swapchain::NAME);
            }
            let mut rejected = Vec::new();
            let mut best: Option<(i32, vk::PhysicalDevice, u32, String)> = None;
            for p in instance.enumerate_physical_devices()? {
                let props = instance.get_physical_device_properties(p);
                let name = props.device_name_as_c_str().unwrap_or(c"?").to_string_lossy().into_owned();
                if props.api_version < vk::API_VERSION_1_3 {
                    rejected.push(format!("{name}: needs Vulkan 1.3"));
                    continue;
                }
                let families = instance.get_physical_device_queue_family_properties(p);
                let family = (0..families.len() as u32).find(|f| {
                    let draws = families[*f as usize].queue_flags.contains(vk::QueueFlags::GRAPHICS);
                    let shows = surface
                        .as_ref()
                        .is_none_or(|(s, w)| s.get_physical_device_surface_support(p, *f, *w).unwrap_or(false));
                    draws && shows
                });
                let Some(family) = family else {
                    rejected.push(format!("{name}: no suitable graphics queue"));
                    continue;
                };
                let mut v13 = vk::PhysicalDeviceVulkan13Features::default();
                let mut query = vk::PhysicalDeviceFeatures2::default().push_next(&mut v13);
                instance.get_physical_device_features2(p, &mut query);
                let mut missing = missing_features(query.features, &v13);
                let have = instance.enumerate_device_extension_properties(p)?;
                for n in &names {
                    if !have.iter().any(|h| h.extension_name_as_c_str() == Ok(n)) {
                        missing.push(n.to_str().unwrap());
                    }
                }
                if !missing.is_empty() {
                    rejected.push(format!("{name}: missing {}", missing.join(", ")));
                    continue;
                }
                let chosen = !wanted.is_empty() && name.to_lowercase().contains(&wanted);
                let kind = match props.device_type {
                    vk::PhysicalDeviceType::DISCRETE_GPU => 3,
                    vk::PhysicalDeviceType::INTEGRATED_GPU => 2,
                    _ => 1,
                };
                let score = kind + chosen as i32 * 10;
                if best.as_ref().is_none_or(|b| score > b.0) {
                    best = Some((score, p, family, name));
                }
            }
            let Some((score, physical, family, name)) = best else {
                bail!("No usable Vulkan 1.3 GPU. {}", rejected.join("; "))
            };
            if !wanted.is_empty() && score < 10 {
                eprintln!("note: no usable GPU is called {wanted}; taking {name}");
            }

            let names: Vec<*const i8> = names.iter().map(|n| n.as_ptr()).collect();
            let features = vk::PhysicalDeviceFeatures::default()
                .independent_blend(true)
                .depth_clamp(true)
                .depth_bias_clamp(true)
                .sampler_anisotropy(true)
                .texture_compression_bc(true)
                .occlusion_query_precise(true);
            let mut v13 = vk::PhysicalDeviceVulkan13Features::default().dynamic_rendering(true).synchronization2(true);
            let queues = [vk::DeviceQueueCreateInfo::default().queue_family_index(family).queue_priorities(&[1.0])];
            let info = vk::DeviceCreateInfo::default()
                .queue_create_infos(&queues)
                .enabled_extension_names(&names)
                .enabled_features(&features)
                .push_next(&mut v13);
            let device = instance.create_device(physical, &info, None).with_context(|| format!("opening {name}"))?;
            let props = instance.get_physical_device_properties(physical);
            eprintln!(
                "Vulkan GPU {name}, vendor {:04x}, device {:04x}, driver {:#x}, API {}.{}.{}, queue {family}",
                props.vendor_id,
                props.device_id,
                props.driver_version,
                vk::api_version_major(props.api_version),
                vk::api_version_minor(props.api_version),
                vk::api_version_patch(props.api_version)
            );
            let limits = props.limits;
            let kind = instance.get_physical_device_properties(physical).device_type;
            Ok(Gpu {
                push: khr::push_descriptor::Device::new(&instance, &device),
                queue: device.get_device_queue(family, 0),
                memory: instance.get_physical_device_memory_properties(physical),
                anisotropy: limits.max_sampler_anisotropy,
                longest: limits.max_storage_buffer_range,
                blocks: Vec::new(),
                _entry: entry,
                instance,
                device,
                discrete: kind == vk::PhysicalDeviceType::DISCRETE_GPU,
                physical,
                family,
                surface,
                name,
            })
        }
    }

    fn memory_kind(&self, allowed: u32, flags: vk::MemoryPropertyFlags) -> Option<u32> {
        (0..self.memory.memory_type_count)
            .find(|n| allowed >> n & 1 != 0 && self.memory.memory_types[*n as usize].property_flags.contains(flags))
    }

    /// A buffer that only the chip reaches, to be read by shaders and written by copies.
    pub fn plain_buffer(&self, size: u64) -> Result<vk::Buffer> {
        if size > self.longest as u64 {
            bail!("shaders reach only {:#x} bytes of a buffer", self.longest);
        }
        let usage = vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_DST;
        // SAFETY: plain creation calls; the memory kind is one the buffer allows. Neither is ever freed.
        unsafe {
            let buffer = self.device.create_buffer(&vk::BufferCreateInfo::default().size(size).usage(usage), None)?;
            let need = self.device.get_buffer_memory_requirements(buffer);
            let kind = self.memory_kind(need.memory_type_bits, vk::MemoryPropertyFlags::DEVICE_LOCAL);
            let kind = kind.context("no memory of its own")?;
            let info = vk::MemoryAllocateInfo::default().allocation_size(need.size).memory_type_index(kind);
            self.device.bind_buffer_memory(buffer, self.device.allocate_memory(&info, None)?, 0)?;
            Ok(buffer)
        }
    }
    pub fn buffer(&self, size: u64, usage: vk::BufferUsageFlags, read_back: bool) -> Result<Buffer> {
        use vk::MemoryPropertyFlags as P;
        // SAFETY: plain creation calls; the memory kind is one the buffer allows.
        unsafe {
            let buffer = self.device.create_buffer(&vk::BufferCreateInfo::default().size(size).usage(usage), None)?;
            let need = self.device.get_buffer_memory_requirements(buffer);
            let host = P::HOST_VISIBLE | P::HOST_COHERENT;
            // Behind a bus, writing to device memory took four times as long as writing to the host's, and the chip had
            // time to spare for reading from there. With shared memory there is no difference to avoid.
            let first = if read_back || self.discrete { host | P::HOST_CACHED } else { host | P::DEVICE_LOCAL };
            let mut memory = None;
            for flags in [first, host] {
                if let Some(kind) = self.memory_kind(need.memory_type_bits, flags) {
                    let info = vk::MemoryAllocateInfo::default().allocation_size(need.size).memory_type_index(kind);
                    // Mappable device memory can be small; plain host memory comes second.
                    if let Ok(m) = self.device.allocate_memory(&info, None) {
                        memory = Some(m);
                        break;
                    }
                }
            }
            let memory = memory.context("no host-visible memory")?;
            self.device.bind_buffer_memory(buffer, memory, 0)?;
            let mapped = self.device.map_memory(memory, 0, vk::WHOLE_SIZE, vk::MemoryMapFlags::empty())?.cast();
            Ok(Buffer { buffer, memory, mapped, size })
        }
    }
    /// The GPU must be done with it.
    pub fn free_buffer(&self, b: &Buffer) {
        // SAFETY: promised by the caller.
        unsafe {
            self.device.destroy_buffer(b.buffer, None);
            self.device.free_memory(b.memory, None);
        }
    }

    fn take(&mut self, need: vk::MemoryRequirements) -> Result<Piece> {
        let kind = self
            .memory_kind(need.memory_type_bits, vk::MemoryPropertyFlags::DEVICE_LOCAL)
            .or_else(|| self.memory_kind(need.memory_type_bits, vk::MemoryPropertyFlags::empty()))
            .context("no memory for images")?;
        // Images with optimal tiling never share a block with buffers, so only the alignment matters.
        for (n, b) in self.blocks.iter_mut().enumerate().filter(|(_, b)| b.kind == kind) {
            let fit = b.free.iter().find_map(|(&at, &len)| {
                let start = at.next_multiple_of(need.alignment);
                (start + need.size <= at + len).then_some((at, len, start))
            });
            if let Some((at, len, start)) = fit {
                b.free.remove(&at);
                if start > at {
                    b.free.insert(at, start - at);
                }
                if at + len > start + need.size {
                    b.free.insert(start + need.size, at + len - start - need.size);
                }
                return Ok(Piece { block: n, start, size: need.size });
            }
        }
        let size = need.size.max(BLOCK);
        let info = vk::MemoryAllocateInfo::default().allocation_size(size).memory_type_index(kind);
        // SAFETY: a plain allocation.
        let memory = unsafe { self.device.allocate_memory(&info, None) }.context("graphics memory is full")?;
        let free = if size > need.size { BTreeMap::from([(need.size, size - need.size)]) } else { BTreeMap::new() };
        self.blocks.push(Block { memory, kind, size, free });
        Ok(Piece { block: self.blocks.len() - 1, start: 0, size: need.size })
    }
    fn give(&mut self, p: Piece) {
        let b = &mut self.blocks[p.block];
        let (mut start, mut end) = (p.start, p.start + p.size);
        if let Some((&at, &len)) = b.free.range(..start).next_back()
            && at + len == start
        {
            b.free.remove(&at);
            start = at;
        }
        if let Some(len) = b.free.remove(&end) {
            end += len;
        }
        debug_assert!(end <= b.size);
        b.free.insert(start, end - start);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn image(
        &mut self,
        kind: vk::ImageType,
        format: vk::Format,
        size: [u32; 3],
        levels: u32,
        cube: bool,
        usage: vk::ImageUsageFlags,
    ) -> Result<Image> {
        let layers = if cube { 6 } else { 1 };
        let flags = if cube { vk::ImageCreateFlags::CUBE_COMPATIBLE } else { vk::ImageCreateFlags::empty() };
        let info = vk::ImageCreateInfo::default()
            .flags(flags)
            .image_type(kind)
            .format(format)
            .extent(vk::Extent3D { width: size[0], height: size[1], depth: size[2] })
            .mip_levels(levels)
            .array_layers(layers)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(usage);
        let aspect = match format {
            vk::Format::D32_SFLOAT_S8_UINT => vk::ImageAspectFlags::DEPTH | vk::ImageAspectFlags::STENCIL,
            vk::Format::D32_SFLOAT => vk::ImageAspectFlags::DEPTH,
            _ => vk::ImageAspectFlags::COLOR,
        };
        // SAFETY: the memory piece fits the image's needs.
        unsafe {
            let image = self.device.create_image(&info, None)?;
            let piece = self.take(self.device.get_image_memory_requirements(image))?;
            self.device.bind_image_memory(image, self.blocks[piece.block].memory, piece.start)?;
            Ok(Image { image, piece, format, size, aspect, layout: vk::ImageLayout::UNDEFINED, layers, levels })
        }
    }
    /// The GPU must be done with it.
    pub fn free_image(&mut self, i: &Image) {
        // SAFETY: promised by the caller.
        unsafe { self.device.destroy_image(i.image, None) };
        self.give(i.piece);
    }
}

/// The images of the window.
/// Pictures may come faster than the screen shows them. See [`Next::Busy`].
static FASTER: AtomicBool = AtomicBool::new(false);
pub fn faster_than_screen(yes: bool) {
    FASTER.store(yes, Relaxed);
}

/// What the window says when a picture is there for it.
pub enum Next {
    Image(u32),
    /// Every image still waits for the screen. Only where the window has no other way than one after the other, like on a
    /// PS5, and only if pictures may come faster: this one is not shown then, so that drawing goes on.
    Busy,
    /// The window changed.
    Changed,
}

pub struct Swapchain {
    loader: khr::swapchain::Device,
    chain: vk::SwapchainKHR,
    pub images: Vec<vk::Image>,
    /// Signalled when drawing into the image is done; one for each, because presenting holds on to it.
    pub done: Vec<vk::Semaphore>,
    pub extent: vk::Extent2D,
    /// The size that was told when this was made, where that is the only way to know it.
    told: Option<[u32; 2]>,
    /// Shows every picture for at least one refresh of the screen.
    in_turn: bool,
}
impl Swapchain {
    /// `None` while the window has no size.
    pub fn new(gpu: &Gpu, old: Option<Swapchain>) -> Result<Option<Swapchain>> {
        let Some((loader, surface)) = &gpu.surface else { return Ok(None) };
        // SAFETY: the surface belongs to this instance, and the caller has waited for the device to be idle.
        unsafe {
            let caps = loader.get_physical_device_surface_capabilities(gpu.physical, *surface)?;
            if !caps.supported_usage_flags.contains(vk::ImageUsageFlags::TRANSFER_DST) {
                bail!("The Vulkan window does not support transfer destination images");
            }
            if !caps.supported_composite_alpha.contains(vk::CompositeAlphaFlagsKHR::OPAQUE) {
                bail!("The Vulkan window does not support opaque presentation");
            }
            let formats = loader.get_physical_device_surface_formats(gpu.physical, *surface)?;
            let modes = loader.get_physical_device_surface_present_modes(gpu.physical, *surface)?;
            let device = khr::swapchain::Device::new(&gpu.instance, &gpu.device);
            let previous = old.as_ref().map_or(vk::SwapchainKHR::null(), |o| o.chain);
            let mut extent = caps.current_extent;
            let told = (extent.width == u32::MAX).then(|| *TOLD.lock().unwrap());
            if let Some([w, h]) = told {
                let (least, most) = (caps.min_image_extent, caps.max_image_extent);
                let fit = |n: u32, least: u32, most: u32| if n == 0 { 0 } else { n.max(least).min(most) };
                extent.width = fit(w, least.width, most.width);
                extent.height = fit(h, least.height, most.height);
            }
            let format = formats
                .iter()
                .find(|f| f.format == vk::Format::B8G8R8A8_UNORM)
                .or(formats.first())
                .context("the window has no formats")?;
            // The emulated display already sets the pace, so presenting must not wait a second time.
            let mode = [vk::PresentModeKHR::MAILBOX, vk::PresentModeKHR::IMMEDIATE]
                .into_iter()
                .find(|m| modes.contains(m))
                .unwrap_or(vk::PresentModeKHR::FIFO);
            let most = if caps.max_image_count == 0 { u32::MAX } else { caps.max_image_count };
            let info = vk::SwapchainCreateInfoKHR::default()
                .surface(*surface)
                .min_image_count((caps.min_image_count + 1).min(most))
                .image_format(format.format)
                .image_color_space(format.color_space)
                .image_extent(extent)
                .image_array_layers(1)
                .image_usage(vk::ImageUsageFlags::TRANSFER_DST)
                .pre_transform(caps.current_transform)
                .composite_alpha(vk::CompositeAlphaFlagsKHR::OPAQUE)
                .present_mode(mode)
                .clipped(true)
                .old_swapchain(previous);
            let chain = if extent.width == 0 || extent.height == 0 {
                None
            } else {
                Some(device.create_swapchain(&info, None)?)
            };
            if let Some(o) = old {
                for s in &o.done {
                    gpu.device.destroy_semaphore(*s, None);
                }
                device.destroy_swapchain(o.chain, None);
            }
            let Some(chain) = chain else { return Ok(None) };
            let images = device.get_swapchain_images(chain)?;
            let make = |_| gpu.device.create_semaphore(&vk::SemaphoreCreateInfo::default(), None);
            let done = (0..images.len()).map(make).collect::<Result<_, _>>()?;
            let in_turn = mode == vk::PresentModeKHR::FIFO;
            Ok(Some(Swapchain { loader: device, chain, images, done, extent, told, in_turn }))
        }
    }

    /// False if the window has another size now, and only its system knows.
    pub fn fits(&self) -> bool {
        self.told.is_none_or(|t| t == *TOLD.lock().unwrap())
    }

    /// The next image. `ready` is only signalled if there is one.
    pub fn acquire(&self, ready: vk::Semaphore) -> Result<Next> {
        let wait = if self.in_turn && FASTER.load(Relaxed) { 0 } else { u64::MAX };
        // SAFETY: `ready` is unsignalled: its last wait has finished.
        match unsafe { self.loader.acquire_next_image(self.chain, wait, ready, vk::Fence::null()) } {
            Ok((n, _)) => Ok(Next::Image(n)),
            Err(vk::Result::NOT_READY | vk::Result::TIMEOUT) => Ok(Next::Busy),
            Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => Ok(Next::Changed),
            Err(e) => Err(e.into()),
        }
    }
    /// Shows an image. False if the window changed.
    pub fn present(&self, gpu: &Gpu, n: u32) -> Result<bool> {
        let (wait, chains, indices) = ([self.done[n as usize]], [self.chain], [n]);
        let info = vk::PresentInfoKHR::default().wait_semaphores(&wait).swapchains(&chains).image_indices(&indices);
        // SAFETY: the image was acquired and its drawing was submitted.
        match unsafe { self.loader.queue_present(gpu.queue, &info) } {
            Ok(old) => Ok(!old),
            Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => Ok(false),
            Err(e) => Err(e.into()),
        }
    }
}

fn missing_features(f: vk::PhysicalDeviceFeatures, v: &vk::PhysicalDeviceVulkan13Features<'_>) -> Vec<&'static str> {
    [
        (f.independent_blend, "independentBlend"),
        (f.depth_clamp, "depthClamp"),
        (f.depth_bias_clamp, "depthBiasClamp"),
        (f.sampler_anisotropy, "samplerAnisotropy"),
        (f.texture_compression_bc, "textureCompressionBC"),
        (f.occlusion_query_precise, "occlusionQueryPrecise"),
        (v.dynamic_rendering, "dynamicRendering"),
        (v.synchronization2, "synchronization2"),
    ]
    .into_iter()
    .filter_map(|(flag, name)| (flag == vk::FALSE).then_some(name))
    .collect()
}
#[test]
fn vulkan_version_alone_is_insufficient() {
    let v = vk::PhysicalDeviceVulkan13Features::default().dynamic_rendering(true);
    let missing = missing_features(vk::PhysicalDeviceFeatures::default(), &v);
    assert_eq!(missing.len(), 7);
    assert!(missing.contains(&"synchronization2"));
    assert!(!missing.contains(&"dynamicRendering"));
}
