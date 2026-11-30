//! The computer's own password, checked by PAM for the account negi runs as, the way its
//! screen locker checks it. libpam is opened at run time; nothing here keeps the password.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::path::Path;
use std::ptr;
use std::sync::OnceLock;

use super::dl::library;

#[repr(C)]
struct Message {
    style: c_int,
    msg: *const c_char,
}

#[repr(C)]
struct Response {
    resp: *mut c_char,
    retcode: c_int,
}

#[repr(C)]
struct Conversation {
    conv: extern "C" fn(c_int, *mut *const Message, *mut *mut Response, *mut c_void) -> c_int,
    data: *mut c_void,
}

library! {
    struct Pam = "libpam.so.0" {
        fn pam_start(*const c_char, *const c_char, *const Conversation, *mut *mut c_void) -> c_int;
        fn pam_authenticate(*mut c_void, c_int) -> c_int;
        fn pam_set_item(*mut c_void, c_int, *const c_void) -> c_int;
        fn pam_acct_mgmt(*mut c_void, c_int) -> c_int;
        fn pam_end(*mut c_void, c_int) -> c_int;
    }
}

fn pam() -> Option<&'static Pam> {
    static PAM: OnceLock<Option<Pam>> = OnceLock::new();
    PAM.get_or_init(Pam::load).as_ref()
}

const SUCCESS: c_int = 0;
const AUTHTOK: c_int = 6;
const CONV_ERR: c_int = 19;
const PROMPT_ECHO_OFF: c_int = 1;

/// Answers PAM's password prompt with the password given; PAM frees what is handed over.
extern "C" fn answer(count: c_int, messages: *mut *const Message, out: *mut *mut Response, data: *mut c_void) -> c_int {
    if count <= 0 || data.is_null() {
        return CONV_ERR;
    }
    unsafe {
        let responses = libc::calloc(count as usize, size_of::<Response>()) as *mut Response;
        if responses.is_null() {
            return CONV_ERR;
        }
        for i in 0..count as usize {
            let message = *messages.add(i);
            if !message.is_null() && (*message).style == PROMPT_ECHO_OFF {
                (*responses.add(i)).resp = libc::strdup(data as *const c_char);
            }
        }
        *out = responses;
    }
    SUCCESS
}

/// The account negi runs as, whose screen live video shows.
pub fn account() -> Option<String> {
    unsafe {
        let entry = libc::getpwuid(libc::getuid());
        if entry.is_null() {
            return None;
        }
        CStr::from_ptr((*entry).pw_name).to_str().ok().map(str::to_owned)
    }
}

/// The PAM service to ask: Arch and Fedora's shared `system-auth` stack, which skips the
/// console-only checks of `login`, or `login`, which every distribution has.
fn service() -> &'static str {
    if Path::new("/etc/pam.d/system-auth").exists() { "system-auth" } else { "login" }
}

/// Whether `password` is this account's password, as PAM decides.
pub fn check(password: &str) -> bool {
    verify(password) == Ok(true)
}

/// `Err` when PAM could not be asked at all, as apart from a wrong password.
fn verify(password: &str) -> Result<bool, &'static str> {
    let pam = pam().ok_or("libpam is not installed")?;
    let user = account().ok_or("no account")?;
    let secret = CString::new(password).map_err(|_| "a NUL in the password")?;
    let user = CString::new(user).map_err(|_| "a NUL in the account")?;
    let service = CString::new(service()).expect("no NUL");
    let conversation = Conversation { conv: answer, data: secret.as_ptr() as *mut c_void };
    let mut handle = ptr::null_mut();
    unsafe {
        if (pam.pam_start)(service.as_ptr(), user.as_ptr(), &conversation, &mut handle) != SUCCESS {
            return Err("PAM did not start");
        }
        // Modules that take the password already given (`try_first_pass`) find it here;
        // the others ask the conversation.
        (pam.pam_set_item)(handle, AUTHTOK, secret.as_ptr().cast());
        let mut status = (pam.pam_authenticate)(handle, 0);
        if status == SUCCESS {
            status = (pam.pam_acct_mgmt)(handle, 0);
        }
        (pam.pam_end)(handle, status);
        Ok(status == SUCCESS)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Asks PAM for real, which counts toward the account's failed attempts: run by hand with
    // `--ignored`, not on every test run.
    #[test]
    #[ignore]
    fn a_wrong_password_is_refused() {
        assert!(account().is_some());
        assert_eq!(verify("certainly-not-the-password-7f3c"), Ok(false));
    }
}
