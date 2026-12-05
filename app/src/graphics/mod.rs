pub mod context;
pub mod frame;
pub mod surface;

#[cfg(any(
    target_os = "android",
    all(test, target_os = "linux", feature = "sdf-validation")
))]
pub(crate) mod gui;

#[cfg(any(
    target_os = "android",
    all(test, target_os = "linux", feature = "sdf-validation")
))]
mod pipeline;
#[cfg(any(
    target_os = "android",
    all(test, target_os = "linux", feature = "sdf-validation")
))]
pub(crate) mod terminal;

#[cfg(all(test, target_os = "linux"))]
pub(crate) mod validation;
