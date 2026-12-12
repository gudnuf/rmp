//! Links `Security.framework`, so the core's `native-static-libs` note names it and rmp must record it in
//! `rmp.lock [link]` and pass it to the app link.

use std::ffi::c_void;

#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    fn SecRandomCopyBytes(rnd: *const c_void, count: usize, bytes: *mut u8) -> i32;
}

/// Eight random bytes from the system's secure generator.
pub fn random_u64() -> u64 {
    let mut b = [0u8; 8];
    // SAFETY: the buffer is valid for `b.len()` bytes; a null generator means the default one.
    let rc = unsafe { SecRandomCopyBytes(std::ptr::null(), b.len(), b.as_mut_ptr()) };
    assert_eq!(rc, 0, "SecRandomCopyBytes failed");
    u64::from_ne_bytes(b)
}
