pub fn enabled_profile() -> &'static str {
    if cfg!(feature = "brain-full") {
        "brain-full"
    } else if cfg!(feature = "spoke") {
        "spoke"
    } else if cfg!(feature = "edge") {
        "edge"
    } else {
        "minimal"
    }
}

#[cfg(any(feature = "secrets", feature = "mesh"))]
pub mod fs_util;

#[cfg(feature = "mesh")]
pub mod fleet_lock;

#[cfg(feature = "mesh")]
pub mod mesh;

#[cfg(feature = "secrets")]
pub mod secrets;

#[cfg(feature = "mcu")]
pub mod mcu;

#[cfg(feature = "orca")]
pub mod orca;

#[cfg(feature = "decisions")]
pub mod decisions;

#[cfg(feature = "screen-capture")]
pub mod screen;

#[cfg(feature = "desktop-control")]
pub mod desktop;

#[cfg(feature = "desktop-control")]
pub mod desktop_cross_os;

#[cfg(feature = "vision-agent")]
pub mod vision_agent;

#[cfg(feature = "vision-agent")]
pub mod computer_use;

#[cfg(feature = "voice")]
pub mod voice;
