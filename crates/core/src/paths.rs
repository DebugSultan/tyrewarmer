//! Relative paths inside a cached folder.
//!
//! Paths are stored with `\` separators and their original case. Windows compares names without
//! case, so lookups go through [`key`].

/// Case-insensitive lookup key of a relative path, with normalised separators.
pub fn key(rel: &str) -> String {
    rel.replace('/', "\\").trim_matches('\\').to_lowercase()
}

/// Whether `rel` is a plain relative path that cannot escape the folder it is joined to.
///
/// File identities are read back from disk, so they are untrusted input: a crafted one must not
/// be able to make the service read files outside of the source folder.
pub fn is_safe_relative(rel: &str) -> bool {
    !rel.is_empty()
        && !rel.contains(['/', ':', '\0'])
        && rel.split('\\').all(|part| !part.is_empty() && part != "." && part != "..")
}

/// Parent folder of a relative path (`""` for entries of the root).
pub fn parent(rel: &str) -> &str {
    rel.rfind('\\').map_or("", |i| &rel[..i])
}

/// Whether `path` is `dir` itself or lives below it. Both must be [`key`]s.
pub fn is_under(path: &str, dir: &str) -> bool {
    dir.is_empty() || path == dir || (path.starts_with(dir) && path.as_bytes().get(dir.len()) == Some(&b'\\'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_ignore_case_and_separator_style() {
        assert_eq!(key("Content/Cars\\KS_Ferrari"), "content\\cars\\ks_ferrari");
        assert_eq!(key("\\a\\"), "a");
        assert_eq!(key("PISTA\\È.kn5"), "pista\\è.kn5");
    }

    #[test]
    fn escaping_paths_are_rejected() {
        for bad in ["", "..", "a\\..\\b", "\\a", "a\\", "C:\\x", "C:x", "a/../b", "a\\.\\b", "f:stream", "a\0b"] {
            assert!(!is_safe_relative(bad), "{bad:?} should be rejected");
        }
        for good in ["a", "a\\b.txt", "..a\\b..", "con spazi\\è.bin"] {
            assert!(is_safe_relative(good), "{good:?} should be accepted");
        }
    }

    #[test]
    fn is_under_respects_component_boundaries() {
        assert!(is_under("cars\\a\\x", "cars\\a"));
        assert!(is_under("cars\\a", "cars\\a"));
        assert!(is_under("anything", ""));
        assert!(!is_under("cars\\ab\\x", "cars\\a"));
    }
}
