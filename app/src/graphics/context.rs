//! The entry must outlive every dispatch table loaded through it.
use std::{ffi::CStr, sync::Arc};

use ash::{Device, Entry, Instance, khr, vk};

use super::surface::Surface;

pub type Error = Box<dyn std::error::Error + Send + Sync>;
pub type Result<T> = std::result::Result<T, Error>;

fn has_extension(list: &[vk::ExtensionProperties], name: &CStr) -> bool {
    list.iter().any(|p| p.extension_name_as_c_str() == Ok(name))
}

pub struct InstanceOwner {
    pub entry: Entry,
    pub instance: Instance,
    present_extensions: Vec<&'static CStr>,
}

impl InstanceOwner {
    pub fn new(platform: &CStr) -> Result<Arc<Self>> {
        let entry = unsafe { Entry::load()? };
        let version =
            unsafe { entry.try_enumerate_instance_version()? }.unwrap_or(vk::API_VERSION_1_0);
        if version < vk::API_VERSION_1_3 {
            return Err("Vulkan loader requires version 1.3".into());
        }
        let required = [khr::surface::NAME, platform];
        let available = unsafe { entry.enumerate_instance_extension_properties(None)? };
        for name in required {
            if !has_extension(&available, name) {
                return Err(format!("missing {}", name.to_string_lossy()).into());
            }
        }
        let mut names = required.map(CStr::as_ptr).to_vec();
        let mut present_extensions = Vec::new();
        if has_extension(&available, khr::get_surface_capabilities2::NAME) {
            names.push(khr::get_surface_capabilities2::NAME.as_ptr());
            // The EXT structs have the same ABI and structure types as the promoted KHR aliases.
            for (surface, swapchain) in [
                (
                    c"VK_KHR_surface_maintenance1",
                    c"VK_KHR_swapchain_maintenance1",
                ),
                (
                    ash::ext::surface_maintenance1::NAME,
                    ash::ext::swapchain_maintenance1::NAME,
                ),
            ] {
                if has_extension(&available, surface) {
                    names.push(surface.as_ptr());
                    present_extensions.push(swapchain);
                }
            }
        }
        let app = vk::ApplicationInfo::default()
            .application_name(c"RUSerBox")
            .api_version(vk::API_VERSION_1_3);
        let info = vk::InstanceCreateInfo::default()
            .application_info(&app)
            .enabled_extension_names(&names);
        #[cfg(all(test, target_os = "linux"))]
        let instance = super::validation::create_instance(&entry, info, &names)?;
        #[cfg(not(all(test, target_os = "linux")))]
        let instance = unsafe { entry.create_instance(&info, None)? };
        Ok(Arc::new(Self {
            entry,
            instance,
            present_extensions,
        }))
    }
}

impl Drop for InstanceOwner {
    fn drop(&mut self) {
        unsafe { self.instance.destroy_instance(None) }
    }
}

pub struct Context {
    pub instance: Arc<InstanceOwner>,
    pub physical: vk::PhysicalDevice,
    pub device: Device,
    pub families: [u32; 2],
    pub graphics: vk::Queue,
    pub present: vk::Queue,
    pub name: String,
    #[cfg(any(
        target_os = "android",
        all(test, target_os = "linux", feature = "sdf-validation")
    ))]
    allocator: Option<Arc<std::sync::Mutex<gpu_allocator::vulkan::Allocator>>>,
}

impl Context {
    pub fn supports_surface(&self, surface: &Surface) -> Result<bool> {
        if !Arc::ptr_eq(&self.instance, &surface.owner) {
            return Ok(false);
        }
        let present = unsafe {
            surface.api.get_physical_device_surface_support(
                self.physical,
                self.families[1],
                surface.handle,
            )?
        };
        Ok(present && surface.settings(self.physical)?.is_some())
    }

    pub fn new(surface: &Surface) -> Result<Arc<Self>> {
        let instance = &surface.owner.instance;
        let mut probe_only = None;
        for physical in unsafe { instance.enumerate_physical_devices()? } {
            let props = unsafe { instance.get_physical_device_properties(physical) };
            if props.api_version < vk::API_VERSION_1_3 {
                continue;
            }
            let mut dynamic = vk::PhysicalDeviceDynamicRenderingFeatures::default();
            let mut features = vk::PhysicalDeviceFeatures2::default().push_next(&mut dynamic);
            unsafe { instance.get_physical_device_features2(physical, &mut features) };
            let exts = unsafe { instance.enumerate_device_extension_properties(physical)? };
            if dynamic.dynamic_rendering == vk::FALSE || !has_extension(&exts, khr::swapchain::NAME)
            {
                continue;
            }
            let mut graphics = None;
            let mut present = None;
            for (i, queue) in
                unsafe { instance.get_physical_device_queue_family_properties(physical) }
                    .iter()
                    .enumerate()
            {
                if queue.queue_count == 0 {
                    continue;
                }
                let i = i as u32;
                let draws = queue
                    .queue_flags
                    .contains(vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE);
                let presents = unsafe {
                    surface
                        .api
                        .get_physical_device_surface_support(physical, i, surface.handle)?
                };
                if draws && presents {
                    graphics = Some(i);
                    present = Some(i);
                    break;
                }
                if draws {
                    graphics.get_or_insert(i);
                }
                if presents {
                    present.get_or_insert(i);
                }
            }
            let (Some(g), Some(p)) = (graphics, present) else {
                continue;
            };
            if surface.settings(physical)?.is_none() {
                continue;
            }
            let name = props.device_name_as_c_str()?.to_string_lossy().into_owned();
            let Some(present_extension) = surface
                .owner
                .present_extensions
                .iter()
                .find(|ext| has_extension(&exts, ext))
            else {
                probe_only = Some(name);
                continue;
            };
            let mut maintenance = vk::PhysicalDeviceSwapchainMaintenance1FeaturesEXT::default();
            let mut supported = vk::PhysicalDeviceFeatures2::default().push_next(&mut maintenance);
            unsafe { instance.get_physical_device_features2(physical, &mut supported) };
            if maintenance.swapchain_maintenance1 == vk::FALSE {
                probe_only = Some(name);
                continue;
            }
            let families = [g, p];
            let priorities = [1.0];
            let queues: Vec<_> = families[..if g == p { 1 } else { 2 }]
                .iter()
                .map(|&family| {
                    vk::DeviceQueueCreateInfo::default()
                        .queue_family_index(family)
                        .queue_priorities(&priorities)
                })
                .collect();
            let names = [khr::swapchain::NAME.as_ptr(), present_extension.as_ptr()];
            let mut dynamic =
                vk::PhysicalDeviceDynamicRenderingFeatures::default().dynamic_rendering(true);
            let info = vk::DeviceCreateInfo::default()
                .queue_create_infos(&queues)
                .enabled_extension_names(&names)
                .push_next(&mut dynamic)
                .push_next(&mut maintenance);
            let device = unsafe { instance.create_device(physical, &info, None)? };
            let graphics = unsafe { device.get_device_queue(g, 0) };
            let present = unsafe { device.get_device_queue(p, 0) };
            let context = Self {
                instance: surface.owner.clone(),
                physical,
                device,
                families,
                graphics,
                present,
                name,
                #[cfg(any(
                    target_os = "android",
                    all(test, target_os = "linux", feature = "sdf-validation")
                ))]
                allocator: None,
            };
            #[cfg(any(
                target_os = "android",
                all(test, target_os = "linux", feature = "sdf-validation")
            ))]
            let context = {
                use gpu_allocator::{
                    AllocationSizes,
                    vulkan::{Allocator, AllocatorCreateDesc},
                };
                let allocator = Allocator::new(&AllocatorCreateDesc {
                    instance: instance.clone(),
                    device: context.device.clone(),
                    physical_device: physical,
                    debug_settings: Default::default(),
                    buffer_device_address: false,
                    allocation_sizes: AllocationSizes::new(4 * 1024 * 1024, 4 * 1024 * 1024),
                })?;
                let mut context = context;
                context.allocator = Some(Arc::new(std::sync::Mutex::new(allocator)));
                context
            };
            return Ok(Arc::new(context));
        }
        if let Some(name) = probe_only {
            return Err(format!("Vulkan 1.3 surface ready on {name}; this development renderer requires swapchain presentation fences").into());
        }
        Err("no compatible Vulkan 1.3 device, presentation queues or FIFO color format".into())
    }

    #[cfg(any(
        target_os = "android",
        all(test, target_os = "linux", feature = "sdf-validation")
    ))]
    pub(super) fn allocate(
        &self,
        description: &gpu_allocator::vulkan::AllocationCreateDesc<'_>,
    ) -> Result<gpu_allocator::vulkan::Allocation> {
        Ok(self
            .allocator
            .as_ref()
            .unwrap()
            .lock()
            .unwrap()
            .allocate(description)?)
    }

    #[cfg(any(
        target_os = "android",
        all(test, target_os = "linux", feature = "sdf-validation")
    ))]
    pub(super) fn free(&self, allocation: gpu_allocator::vulkan::Allocation) {
        let mut guard = self
            .allocator
            .as_ref()
            .unwrap()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Err(error) = guard.free(allocation) {
            eprintln!("could not free Vulkan allocation: {error}");
        }
    }

    #[cfg(any(
        target_os = "android",
        all(test, target_os = "linux", feature = "sdf-validation")
    ))]
    pub(super) fn shared_allocator(
        &self,
    ) -> Arc<std::sync::Mutex<gpu_allocator::vulkan::Allocator>> {
        self.allocator.as_ref().unwrap().clone()
    }
}

impl Drop for Context {
    fn drop(&mut self) {
        #[cfg(any(
            target_os = "android",
            all(test, target_os = "linux", feature = "sdf-validation")
        ))]
        self.allocator.take();
        unsafe { self.device.destroy_device(None) }
    }
}
