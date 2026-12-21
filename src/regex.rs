//! The regex engine of the runtime (`runtime/regex.c`), linked into `dst`
//! so that a pattern written as a literal in `Regex(...)` is checked when
//! the program is compiled, by the same parser that runs it (spec item 147).

use std::ffi::{CStr, c_char, c_void};

unsafe extern "C" {
    fn destrier_regex_compile(
        pattern: *const c_char,
        length: usize,
        error: *mut *mut c_char,
    ) -> *mut c_void;
    fn destrier_regex_free(program: *mut c_void);
    fn free(pointer: *mut c_void);
}

/// Why `pattern` is not a valid pattern, or `None` when it is one.
pub fn pattern_error(pattern: &str) -> Option<String> {
    let mut error: *mut c_char = std::ptr::null_mut();
    // SAFETY: the engine reads `length` bytes of `pattern` and gives back a
    // program to free, or NULL with an error string from `malloc`.
    unsafe {
        let program = destrier_regex_compile(pattern.as_ptr().cast(), pattern.len(), &mut error);
        if !program.is_null() {
            destrier_regex_free(program);
            return None;
        }
        let message = CStr::from_ptr(error).to_string_lossy().into_owned();
        free(error.cast());
        Some(message)
    }
}

#[cfg(test)]
mod tests {
    use super::pattern_error;

    #[test]
    fn reports_bad_patterns() {
        assert_eq!(pattern_error(r"(?<year>\d{4})-\w+"), None);
        assert_eq!(
            pattern_error("a(").as_deref(),
            Some("a `(` is not closed by `)` (at character 1)")
        );
        assert!(pattern_error(r"(a)\1").unwrap().contains("backreferences"));
        assert_eq!(pattern_error(r"(?<=\$)\d+(?!\.)"), None);
        assert!(pattern_error(r"(?i=a)").unwrap().contains("lookaround"));
    }
}
