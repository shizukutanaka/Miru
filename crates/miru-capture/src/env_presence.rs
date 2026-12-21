//! Environment-presence semantics for OS display/session detection.
//!
//! The pre-existing display detection used `env::var`, so non-Unicode values
//! continue to count as absent here. This helper intentionally changes only
//! the empty-string case: an explicitly empty value cannot name a display or
//! session, so it must not count as present.

/// Return true when `name` is set to a non-empty Unicode value.
///
/// This helper is for presence detection only. It deliberately does not
/// validate whether a non-empty value is well-formed; consumers remain
/// responsible for rejecting malformed values when they use them.
pub fn non_empty_unicode_env_present(name: &str) -> bool {
    std::env::var(name).is_ok_and(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_environment_matrix_is_explicit() {
        let name = "MIRU_CAPTURE_TEST_NON_EMPTY_ENV_PRESENCE";
        std::env::remove_var(name);
        assert!(!non_empty_unicode_env_present(name), "unset");

        std::env::set_var(name, "");
        assert!(!non_empty_unicode_env_present(name), "empty");

        std::env::set_var(name, "   ");
        assert!(non_empty_unicode_env_present(name), "whitespace is non-empty");

        std::env::set_var(name, ":99");
        assert!(non_empty_unicode_env_present(name), "normal value");

        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            std::env::set_var(name, std::ffi::OsStr::from_bytes(b"\xff"));
            assert!(
                !non_empty_unicode_env_present(name),
                "non-Unicode keeps the pre-existing env::var semantics"
            );
        }

        std::env::remove_var(name);
    }
}
