use std::path::Path;

use clap::ValueEnum;

/// Supported version control system backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum VcsKind {
    /// Git repository
    Git,
    /// Jujutsu repository
    Jj,
}

impl VcsKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Git => "git",
            Self::Jj => "jj",
        }
    }
}

/// The VCS whose repository root is exactly `dir`, if any.
///
/// Prefers Jj when both `.jj/` and `.git/` are present (colocated repo).
pub fn vcs_kind_at(dir: &Path) -> Option<VcsKind> {
    if dir.join(".jj").is_dir() {
        Some(VcsKind::Jj)
    } else if dir.join(".git").exists() {
        Some(VcsKind::Git)
    } else {
        None
    }
}

/// Detect the VCS kind for a directory by walking up to the repository root.
pub fn detect_vcs_kind(start_dir: &Path) -> Option<VcsKind> {
    let mut current = start_dir;

    loop {
        if let Some(kind) = vcs_kind_at(current) {
            return Some(kind);
        }

        current = current.parent()?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn test_detect_git_repo() {
        let temp = TempDir::new().unwrap();
        fs::create_dir(temp.path().join(".git")).unwrap();

        assert_eq!(detect_vcs_kind(temp.path()), Some(VcsKind::Git));
    }

    #[test]
    fn test_detect_jj_repo() {
        let temp = TempDir::new().unwrap();
        fs::create_dir(temp.path().join(".jj")).unwrap();

        assert_eq!(detect_vcs_kind(temp.path()), Some(VcsKind::Jj));
    }

    #[test]
    fn test_detect_colocated_prefers_jj() {
        let temp = TempDir::new().unwrap();
        fs::create_dir(temp.path().join(".git")).unwrap();
        fs::create_dir(temp.path().join(".jj")).unwrap();

        assert_eq!(detect_vcs_kind(temp.path()), Some(VcsKind::Jj));
    }

    #[test]
    fn test_detect_no_vcs() {
        let temp = TempDir::new().unwrap();

        assert_eq!(detect_vcs_kind(temp.path()), None);
    }

    #[test]
    fn test_detect_from_subdirectory() {
        let temp = TempDir::new().unwrap();
        fs::create_dir(temp.path().join(".git")).unwrap();
        let subdir = temp.path().join("src").join("nested");
        fs::create_dir_all(&subdir).unwrap();

        assert_eq!(detect_vcs_kind(&subdir), Some(VcsKind::Git));
    }
}
