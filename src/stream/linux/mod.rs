//! The screen of a Linux desktop on Wayland as live video, and its pointer and keys: the
//! compositor copies the screen into GPU buffers, VA-API scales and encodes them, and the
//! compositor's virtual pointer and keyboard take input. The libraries are opened at run time,
//! so negi runs where they are missing and the page falls back to screen sharing.

pub mod capture;
mod dl;
pub mod encode;
mod gbm;
mod h264;
pub mod input;
pub mod login;
mod va;
mod wl;
