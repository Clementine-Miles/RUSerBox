# Native Android presentation

The development APK records the GPU distance-field title and egui appearance controls into the same Vulkan 1.3 dynamic-rendering scope on the acquired swapchain image. Touch interaction selects the theme family, mode, accent and supported contrast. System mode follows `uiMode`, with dark for unspecified brightness. Rendering pauses with the Activity. Android terminal rendering and persistent appearance preferences remain open.

The instance enables the platform surface extensions. Adapter selection checks the physical device version, dynamic rendering, swapchain support, surface usage, formats, FIFO and queue support after surface creation. It prefers a combined graphics/compute/present family. A split graphics and presentation pair uses concurrent image sharing. The format chooser supports RGBA8 and BGRA8 with the nonlinear sRGB color space. It converts display colors to linear values when clearing an sRGB attachment.

Each of two frame slots owns a command pool, primary command buffer, acquire semaphore, submission fence and presentation fence. Each swapchain image owns its view and binary present-wait semaphore. Frame recording uses legacy pipeline barriers and queue submission. The acquire wait and first layout transition meet at color attachment output. The final barrier orders color writes before the transition to the present layout. Frame-fence polling and image acquisition use zero-length waits on the looper. A busy frame schedules a retry. A completed static frame returns to an indefinite event wait.

Creation, swapchain rebuilds and destruction run on a maintenance thread with exclusive ownership of the renderer. A one-slot work channel and a window generation prevent late initialization from submitting to a replaced window. Teardown waits for submitted graphics work and every enqueued presentation fence before releasing swapchain resources. After a window replacement, the new surface reuses the retired graphics context when the device's present queue and surface capabilities qualify. Draw failures discard the context. Out-of-date and surface-lost presentation results can still enqueue waits. An out-of-date acquire leaves the frame fence available.

egui-ash-renderer 0.13.0 uses the same `gpu-allocator` instance and records once per nonempty overlay. Mesh buffer reuse follows the submission fences for the renderer's draw order. The CPU mirror applies patches to complete images under a 16 MiB texture budget. The maintenance worker waits for the texture users and uploads complete changed images. Upstream's upload waits for its graphics queue and its partial path discards old image contents. The worker is used only when textures change. egui's text engine currently adds older versions of HarfRust and Fontations alongside the terminal font crate's versions.

## Presentation completion

The development rendering path negotiates `VK_EXT_swapchain_maintenance1` or its KHR alias, the corresponding surface extensions and the actual `swapchainMaintenance1` feature. These extensions attach an ordinary fence to presentation. They use the legacy synchronization path. On a device satisfying the original probe but lacking these fences, the app reports the adapter and the missing capability before creating a swapchain.

Release support for devices without the extension remains open. Core Vulkan 1.3 and `VK_KHR_swapchain` provide per-image semaphore reuse after reacquisition. Final teardown still requires proof that presentation has consumed those semaphores, because no subsequent acquire may occur. Queue and device idle waits offer insufficient guarantees. [Khronos swapchain semaphore reuse](https://docs.vulkan.org/guide/latest/swapchain_semaphore_reuse.html) · [Recorded tests](TESTING.md#recorded-results)

## Font and compute tests

The font crate uses HarfRust and Fontations over the same `read-fonts` face. Tests cover collection indexes, variation coordinates, cluster fallback, metrics and bounded line, quadratic and cubic contours. The Android NDK adapter resolves system faces and hands their collection index and axes to the font crate. A renderer still needs to cache font files and resolved faces before using this adapter for repeated lookups.

The Android build compiles and validates the compute, vertex and fragment shaders for Vulkan 1.3. The graphics context owns `gpu-allocator`. The development display shapes the bundled JetBrains Mono title and uploads its bounded contour to an RGBA8 distance field. The first frame records compute outside Dynamic Rendering, then a legacy barrier makes the field available to fragment sampling. The draw blends directly into the swapchain attachment. Theme changes update the foreground color with a push constant. The draw reuses the field until the surface's renderer retires.

The Linux `sdf-validation` feature uses the same path with Khronos synchronization validation. It checks ten analytical distances, direct rendering of a synthetic outline and hole, theme changes and the shaped title. Android driver and device behavior, general glyph coverage, MSDF, and atlas caching remain open. [Test commands](TESTING.md#test-commands)

The font crate can assign deterministic RGB channel masks to directed outlines
for future MSDF compute. It retains contour order, preserves Bézier geometry
during subdivision and rejects output beyond the caller's edge budget. Tests
cover corners, holes, single-corner curves, precision limits and a bundled Hack
glyph. GPU MSDF dispatch, reference-field comparison and cache integration
remain open.
