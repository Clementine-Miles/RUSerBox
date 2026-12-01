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
mod preview;
#[cfg(any(
    target_os = "android",
    all(test, target_os = "linux", feature = "sdf-validation")
))]
mod sdf;
#[cfg(all(test, target_os = "linux", feature = "sdf-validation"))]
mod sdf_validation;
#[cfg(all(test, target_os = "linux"))]
mod validation;
