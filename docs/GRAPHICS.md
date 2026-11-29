# Native Android presentation

The development APK uses Vulkan 1.3 dynamic rendering and clears the entire acquired color attachment on demand. A resumed Activity with an available window submits on initial display, resize, redraw and resume. A paused Activity stops submitting. The terminal pipeline, glyph atlas, gpu-allocator allocations and egui composition are pending. Swapchain images are supplied by the driver.

The background follows Android's system light/dark setting. A `uiMode` configuration change schedules a redraw on the existing surface. The native and Flutter surface colors come from the same pinned Gruvbox Material medium palette. An unspecified Android night mode retains the original dark development background. Theme controls and the terminal, keyboard and chart mappings remain pending.

The instance enables the platform surface extensions. Adapter selection checks the physical device version, dynamic rendering, swapchain support, surface usage, formats, FIFO and queue support after surface creation. It prefers a combined graphics/compute/present family. A split graphics and presentation pair uses concurrent image sharing. The format chooser supports RGBA8 and BGRA8 with the nonlinear sRGB color space. It converts display colors to linear values when clearing an sRGB attachment.

Each of two frame slots owns a command pool, primary command buffer, acquire semaphore, submission fence and presentation fence. Each swapchain image owns its view and binary present-wait semaphore. Frame recording uses legacy pipeline barriers and queue submission. The acquire wait and first layout transition meet at color attachment output. The final barrier orders color writes before the transition to the present layout. Frame-fence polling and image acquisition use zero-length waits on the looper. A busy frame schedules a retry. A completed static frame returns to an indefinite event wait.

Creation, swapchain rebuilds and destruction run on a maintenance thread with exclusive ownership of the renderer. A one-slot work channel and a window generation prevent late initialization from submitting to a replaced window. Resize retains the logical device. Teardown waits for submitted graphics work and every enqueued presentation fence before releasing swapchain resources. Out-of-date and surface-lost presentation results can still enqueue waits. An out-of-date acquire leaves the frame fence available.

## Presentation completion

The development rendering path negotiates `VK_EXT_swapchain_maintenance1` or its KHR alias, the corresponding surface extensions and the actual `swapchainMaintenance1` feature. These extensions attach an ordinary fence to presentation. They use the legacy synchronization path. On a device satisfying the original probe but lacking these fences, the app reports the adapter and the missing capability before creating a swapchain.

This development restriction needs a release compatibility decision. Core Vulkan 1.3 and `VK_KHR_swapchain` alone give no equivalent final presentation fence. Per-image semaphores solve the reuse problem during rendering. At shutdown there may be no further acquisition. The Khronos guide describes the limitation of relying on a device or queue idle wait for this case. A clean validation run with the extension disabled cannot settle the question. [Khronos swapchain semaphore reuse](https://docs.vulkan.org/guide/latest/swapchain_semaphore_reuse.html)

The Linux pixel and synchronization tests and the outstanding Android gates are recorded in [TESTING.md](TESTING.md).
