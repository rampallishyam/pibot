use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::error::Error;

/// Resolve `requested` so the final path stays inside `root`.
///
/// Absolute paths are allowed only when they already live under `root`
/// (ACP agents send absolute workspace paths). Relative paths may not contain
/// `..`. Symlinks that point outside `root` are rejected.
pub fn sandbox_path(root: &Path, requested: &str) -> Result<PathBuf, Error> {
    if requested.is_empty() || requested.contains('\0') {
        return Err(Error::BadPath("empty path".into()));
    }
    let requested_path = Path::new(requested);
    if !requested_path.is_absolute()
        && requested_path
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::Prefix(_)))
    {
        return Err(Error::BadPath(format!(
            "path escapes the workspace: {requested}"
        )));
    }

    let root = root
        .canonicalize()
        .map_err(|e| Error::BadPath(format!("workspace {}: {e}", root.display())))?;
    let candidate = if requested_path.is_absolute() {
        requested_path.to_path_buf()
    } else {
        root.join(requested_path)
    };

    let mut parts = Vec::new();
    let mut cursor = candidate.as_path();
    while !cursor.exists() {
        let Some(name) = cursor.file_name() else {
            return Err(Error::BadPath(format!("bad path: {requested}")));
        };
        parts.push(name.to_os_string());
        cursor = cursor
            .parent()
            .ok_or_else(|| Error::BadPath(format!("path escapes the workspace: {requested}")))?;
    }
    parts.reverse();
    let base = cursor
        .canonicalize()
        .map_err(|e| Error::BadPath(e.to_string()))?;
    if !base.starts_with(&root) {
        return Err(Error::BadPath(format!(
            "path escapes the workspace: {requested}"
        )));
    }
    let full = parts.iter().fold(base, |acc, part| acc.join(part));
    if !full.starts_with(&root) {
        return Err(Error::BadPath(format!(
            "path escapes the workspace: {requested}"
        )));
    }
    Ok(full)
}

/// Copy a relative file from one agent workspace into another.
pub fn copy_shared_file(from_root: &Path, to_root: &Path, rel: &str) -> Result<PathBuf, Error> {
    let rel_path = Path::new(rel);
    if rel_path.is_absolute() {
        return Err(Error::BadPath(
            "shared paths must be relative to the agent workspace".into(),
        ));
    }
    let src = sandbox_path(from_root, rel)?;
    if !src.is_file() {
        return Err(Error::BadPath(format!("not a file: {rel}")));
    }
    let dest = sandbox_path(to_root, rel)?;
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| Error::BadPath(e.to_string()))?;
    }
    fs::copy(&src, &dest).map_err(|e| Error::Message(format!("copy {rel}: {e}")))?;
    Ok(dest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::path::{Path, PathBuf};

    struct TempDir(PathBuf);

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    impl std::ops::Deref for TempDir {
        type Target = Path;
        fn deref(&self) -> &Path {
            &self.0
        }
    }

    impl AsRef<Path> for TempDir {
        fn as_ref(&self) -> &Path {
            &self.0
        }
    }

    fn temp_dir() -> TempDir {
        let path = std::env::temp_dir().join(format!("pibot-sandbox-{}", uuid_like()));
        fs::create_dir_all(&path).unwrap();
        TempDir(path)
    }

    fn uuid_like() -> String {
        format!(
            "{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
        )
    }

    #[test]
    fn relative_file_stays_inside_root() {
        let root = temp_dir();
        fs::write(root.join("notes.txt"), b"hello").unwrap();
        let got = sandbox_path(&root, "notes.txt").unwrap();
        assert_eq!(got, root.canonicalize().unwrap().join("notes.txt"));
    }

    #[test]
    fn parent_dir_and_symlink_escape_are_rejected() {
        let root = temp_dir();
        let outside = temp_dir();
        fs::write(outside.join("secret.txt"), b"nope").unwrap();
        fs::create_dir_all(&root).unwrap();
        symlink(outside.join("secret.txt"), root.join("link")).unwrap();

        assert!(sandbox_path(&root, "../secret.txt").is_err());
        assert!(sandbox_path(&root, "link").is_err());
        assert!(sandbox_path(&root, "/etc/passwd").is_err());
    }

    #[test]
    fn copy_creates_parent_directories() {
        let from = temp_dir();
        let to = temp_dir();
        fs::create_dir_all(from.join("src")).unwrap();
        fs::write(from.join("src/main.rs"), b"fn main() {}").unwrap();
        let dest = copy_shared_file(&from, &to, "src/main.rs").unwrap();
        assert_eq!(fs::read_to_string(dest).unwrap(), "fn main() {}");
        assert!(copy_shared_file(&from, &to, "/etc/passwd").is_err());
    }
}
