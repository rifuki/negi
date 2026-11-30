//! Buffers on the GPU for the compositor to copy the screen into: GBM, opened at run time.

use std::ffi::{c_int, c_uint, c_void};
use std::fs::File;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::OnceLock;

use super::dl::{Lib, library};

library! {
    pub struct Gbm = "libgbm.so.1" {
        fn gbm_create_device(c_int) -> *mut c_void;
        fn gbm_device_destroy(*mut c_void);
        fn gbm_bo_create_with_modifiers(*mut c_void, u32, u32, u32, *const u64, c_uint) -> *mut c_void;
        fn gbm_bo_get_plane_count(*mut c_void) -> c_int;
        fn gbm_bo_get_fd_for_plane(*mut c_void, c_int) -> c_int;
        fn gbm_bo_get_stride_for_plane(*mut c_void, c_int) -> u32;
        fn gbm_bo_get_offset(*mut c_void, c_int) -> u32;
        fn gbm_bo_get_modifier(*mut c_void) -> u64;
        fn gbm_bo_destroy(*mut c_void);
    }
}

/// `gbm_bo_create_with_modifiers2`, which takes usage flags, where the library has it.
type CreateWithFlags = unsafe extern "C" fn(*mut c_void, u32, u32, u32, *const u64, c_uint, u32) -> *mut c_void;

struct Loaded {
    gbm: Gbm,
    with_flags: Option<CreateWithFlags>,
}

fn loaded() -> Option<&'static Loaded> {
    static GBM: OnceLock<Option<Loaded>> = OnceLock::new();
    GBM.get_or_init(|| {
        let gbm = Gbm::load()?;
        let with_flags = Lib::open("libgbm.so.1")
            .and_then(|lib| lib.symbol(c"gbm_bo_create_with_modifiers2"))
            // The symbol is that function, with this signature.
            .map(|f| unsafe { std::mem::transmute::<*mut c_void, CreateWithFlags>(f) });
        Some(Loaded { gbm, with_flags })
    })
    .as_ref()
}

pub fn available() -> bool {
    loaded().is_some()
}

pub const XRGB8888: u32 = u32::from_le_bytes(*b"XR24");
const USE_RENDERING: u32 = 1 << 2;

pub struct Device {
    raw: *mut c_void,
    // Kept open for as long as the device uses it.
    _node: File,
}

unsafe impl Send for Device {}

impl Device {
    pub fn open(node: File) -> Result<Self, String> {
        let l = loaded().ok_or("libgbm is not installed")?;
        let raw = unsafe { (l.gbm.gbm_create_device)(node.as_raw_fd()) };
        if raw.is_null() {
            return Err("GBM did not open the GPU".into());
        }
        Ok(Self { raw, _node: node })
    }

    /// An XRGB8888 buffer with `modifier`, which must come out as one plane.
    pub fn buffer(&self, width: u32, height: u32, modifier: u64) -> Result<Buffer, String> {
        let l = loaded().ok_or("libgbm is not installed")?;
        let mods = [modifier];
        let bo = unsafe {
            match l.with_flags {
                Some(create) => create(self.raw, width, height, XRGB8888, mods.as_ptr(), 1, USE_RENDERING),
                None => (l.gbm.gbm_bo_create_with_modifiers)(self.raw, width, height, XRGB8888, mods.as_ptr(), 1),
            }
        };
        if bo.is_null() {
            return Err(format!("GBM made no buffer with modifier {modifier:#x}: {}", std::io::Error::last_os_error()));
        }
        let planes = unsafe { (l.gbm.gbm_bo_get_plane_count)(bo) };
        let got = unsafe { (l.gbm.gbm_bo_get_modifier)(bo) };
        // XRGB8888 is one plane; a second is a compression plane, which VA-API takes without
        // complaint and then reads as noise.
        if planes != 1 {
            unsafe { (l.gbm.gbm_bo_destroy)(bo) };
            return Err(format!("modifier {got:#x} has {planes} planes"));
        }
        let fd = unsafe { (l.gbm.gbm_bo_get_fd_for_plane)(bo, 0) };
        if fd < 0 {
            unsafe { (l.gbm.gbm_bo_destroy)(bo) };
            return Err("GBM gave no file for the buffer".into());
        }
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        let size = unsafe { libc::lseek(fd.as_raw_fd(), 0, libc::SEEK_END) }.max(0) as u32;
        Ok(Buffer {
            raw: bo,
            fd,
            size,
            modifier: got,
            offset: unsafe { (l.gbm.gbm_bo_get_offset)(bo, 0) },
            pitch: unsafe { (l.gbm.gbm_bo_get_stride_for_plane)(bo, 0) },
            width,
            height,
        })
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        if let Some(l) = loaded() {
            unsafe { (l.gbm.gbm_device_destroy)(self.raw) };
        }
    }
}

/// One buffer object and the dmabuf that shares it.
pub struct Buffer {
    raw: *mut c_void,
    pub fd: OwnedFd,
    pub size: u32,
    pub modifier: u64,
    pub offset: u32,
    pub pitch: u32,
    pub width: u32,
    pub height: u32,
}

unsafe impl Send for Buffer {}

impl Drop for Buffer {
    fn drop(&mut self) {
        if let Some(l) = loaded() {
            unsafe { (l.gbm.gbm_bo_destroy)(self.raw) };
        }
    }
}

/// The GPU's render node for the device number a compositor names, which may be its primary
/// node (`card0`) rather than the render node itself.
pub fn render_node(device: Option<u64>) -> Option<std::path::PathBuf> {
    let nodes = || -> Vec<std::path::PathBuf> {
        let mut found: Vec<_> = std::fs::read_dir("/dev/dri")
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("renderD")))
            .collect();
        found.sort();
        found
    };
    let Some(device) = device else { return nodes().into_iter().next() };
    use std::os::unix::fs::MetadataExt;
    if let Some(same) = nodes().into_iter().find(|p| std::fs::metadata(p).is_ok_and(|m| m.rdev() == device)) {
        return Some(same);
    }
    let (major, minor) = (libc::major(device), libc::minor(device));
    let sysfs = format!("/sys/dev/char/{major}:{minor}/device/drm");
    let render = std::fs::read_dir(sysfs)
        .ok()?
        .flatten()
        .find_map(|e| e.file_name().to_str().filter(|n| n.starts_with("renderD")).map(|n| format!("/dev/dri/{n}")))?;
    Some(render.into())
}

pub const LINEAR: u64 = 0;
/// I915_FORMAT_MOD_Y_TILED.
pub const Y_TILED: u64 = 0x0100_0000_0000_0002;
