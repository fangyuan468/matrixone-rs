//! Versioned C ABI; owns no application policy or database semantics.

const ABI_VERSION: u32 = (15 << 16) | 2;

mod database;

#[cfg(feature = "experiments")]
mod experiments;

/// ABI version is `(major << 16) | minor`. Major mismatches are incompatible.
#[unsafe(no_mangle)]
pub extern "C" fn mors_abi_version() -> u32 {
    ABI_VERSION
}

/// Only capabilities with passing contract suites may be advertised here.
#[unsafe(no_mangle)]
pub extern "C" fn mors_feature_bits() -> u64 {
    mors_kernel::IMPLEMENTED_FEATURES
}

/// A process-lifetime static string. Callers must not modify or free it.
#[unsafe(no_mangle)]
pub extern "C" fn mors_kernel_version() -> *const std::ffi::c_char {
    c"0.0.1".as_ptr()
}

#[cfg(test)]
mod tests {
    #[test]
    fn exported_version_matches_workspace() {
        // SAFETY: mors_kernel_version returns a static NUL-terminated string.
        let version = unsafe { std::ffi::CStr::from_ptr(super::mors_kernel_version()) };
        assert_eq!(version.to_str().unwrap(), mors_kernel::VERSION);
    }
}
