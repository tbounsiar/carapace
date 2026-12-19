//! Finds the files of a folder that may be OpenSSH private keys, without reading them. The
//! caller inspects each candidate (`inspect`), which only returns public facts.

use std::fs;
use std::path::{Path, PathBuf};

use super::file::{MAX_KEY_FILE_BYTES, RESERVED_NAMES};

/// Bounds the work of one scan in a folder that holds far more than keys.
pub const MAX_CANDIDATES: usize = 256;

/// Regular files of `dir` (links are not followed) that are not public keys, reserved SSH
/// files, hidden or partial files, or larger than a private key can be. Sorted by name. A
/// missing or unreadable folder has no candidates.
pub fn candidates(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter(|e| e.file_name().to_str().is_some_and(may_be_private_key))
        .filter(|e| e.metadata().is_ok_and(|m| m.len() <= MAX_KEY_FILE_BYTES))
        .map(|e| e.path())
        .collect();
    found.sort();
    found.truncate(MAX_CANDIDATES);
    found
}

fn may_be_private_key(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    !name.starts_with('.')
        && !lower.ends_with(".pub")
        && !lower.ends_with(".carapace-part")
        && !RESERVED_NAMES.contains(&lower.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_files_that_may_hold_a_private_key_are_candidates() {
        let dir = tempfile::tempdir().unwrap();
        for name in [
            "b_key",
            "a_key",
            "a_key.pub",
            "known_hosts",
            "config",
            ".hidden",
            ".x.carapace-part",
        ] {
            fs::write(dir.path().join(name), b"x").unwrap();
        }
        fs::create_dir(dir.path().join("sub")).unwrap();
        fs::write(
            dir.path().join("huge"),
            vec![b'x'; MAX_KEY_FILE_BYTES as usize + 1],
        )
        .unwrap();
        let names: Vec<String> = candidates(dir.path())
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["a_key", "b_key"]);
    }

    #[test]
    fn a_missing_folder_has_no_candidates() {
        let dir = tempfile::tempdir().unwrap();
        assert!(candidates(&dir.path().join("nope")).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn links_are_not_candidates() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("real"), b"x").unwrap();
        std::os::unix::fs::symlink(dir.path().join("real"), dir.path().join("link")).unwrap();
        assert_eq!(candidates(dir.path()), vec![dir.path().join("real")]);
    }
}
