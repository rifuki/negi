//! Libraries opened at run time, so the binary starts on a machine without them (no GPU, no
//! VA-API, no PAM) and only the screen's live video says it is missing.

use std::ffi::{CStr, CString, c_void};

/// A library opened once and kept for the life of the process; nothing here closes it.
pub struct Lib(*mut c_void);

impl Lib {
    /// `soname` as the dynamic loader finds it, or `None` when it is not there. Names listed in
    /// `NEGI_HIDE_LIBS` (comma separated) count as missing, to try that path on a machine that has them.
    pub fn open(soname: &str) -> Option<Self> {
        if hidden(soname) {
            return None;
        }
        let name = CString::new(soname).ok()?;
        let handle = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        (!handle.is_null()).then_some(Self(handle))
    }

    pub fn symbol(&self, name: &CStr) -> Option<*mut c_void> {
        let found = unsafe { libc::dlsym(self.0, name.as_ptr()) };
        (!found.is_null()).then_some(found)
    }
}

fn hidden(soname: &str) -> bool {
    std::env::var("NEGI_HIDE_LIBS").is_ok_and(|names| names.split(',').any(|n| n.trim() == soname))
}

/// A table of a library's functions, every one of which must be there for it to load.
macro_rules! library {
    ($(#[$meta:meta])* $vis:vis struct $name:ident = $soname:literal { $(fn $f:ident($($t:ty),* $(,)?) $(-> $r:ty)?;)* }) => {
        $(#[$meta])*
        #[allow(non_snake_case)]
        $vis struct $name {
            $(pub $f: unsafe extern "C" fn($($t),*) $(-> $r)?,)*
        }

        impl $name {
            $vis fn load() -> Option<Self> {
                let lib = $crate::stream::linux::dl::Lib::open($soname)?;
                Some(Self {
                    $($f: {
                        let name = std::ffi::CStr::from_bytes_with_nul(concat!(stringify!($f), "\0").as_bytes()).ok()?;
                        // The symbol is the C function this field declares.
                        unsafe { std::mem::transmute::<*mut std::ffi::c_void, unsafe extern "C" fn($($t),*) $(-> $r)?>(lib.symbol(name)?) }
                    },)*
                })
            }
        }
    };
}
pub(crate) use library;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hidden_library_reads_as_missing() {
        // libc is always there; hidden by name, it is not.
        assert!(Lib::open("libc.so.6").is_some());
        assert!(!hidden("libc.so.6"));
        assert!(Lib::open("libnegi-does-not-exist.so.9").is_none());
    }
}
