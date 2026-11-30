//! The computer's screen as live video, and its pointer and keys, without screen sharing.
//! On macOS: ScreenCaptureKit for the picture, the hardware H.264 encoder, CGEvent for input.
//! On Linux: see [`linux`].

#[cfg(target_os = "macos")]
pub mod capture;
#[cfg(target_os = "macos")]
pub mod encode;
#[cfg(target_os = "macos")]
pub mod input;
#[cfg(target_os = "macos")]
pub mod login;

#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "linux")]
pub use linux::{capture, encode, input, login};
