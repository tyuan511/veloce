//! macOS native Quick Look launcher (`⇧Space`): opens interactive system Quick
//! Look (`qlmanage -p`) so users can scrub video/audio playback, flip through
//! PDF pages, copy text from documents, and inspect 3D models.
//!
//! For remote files (SFTP/S3/WebDAV), downloads into a bounded scratch cache
//! first before handing the local file to Quick Look.

use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

/// Build the command arguments for launching native macOS Quick Look on `paths`.
pub fn qlmanage_args(paths: &[PathBuf]) -> Vec<String> {
    let mut args = vec!["-p".to_string()];
    for path in paths {
        args.push(path.to_string_lossy().into_owned());
    }
    args
}

/// Launch macOS native Quick Look for one or more local paths without blocking
/// the UI thread.
pub fn open_native_quick_look(paths: &[PathBuf]) -> Result<(), String> {
    if paths.is_empty() {
        return Err("No file selected for Quick Look".into());
    }
    if !cfg!(target_os = "macos") {
        return Err("Native Quick Look is only available on macOS".into());
    }
    let existing: Vec<PathBuf> = paths.iter().filter(|p| p.exists()).cloned().collect();
    if existing.is_empty() {
        return Err("Selected file does not exist locally".into());
    }
    Command::new("/usr/bin/qlmanage")
        .args(qlmanage_args(&existing))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|err| format!("Failed to launch Quick Look: {err}"))?;
    Ok(())
}

/// Scratch path used when staging a remote file for native Quick Look.
pub fn remote_ql_cache_path(uri_hash: &str, file_name: &str) -> PathBuf {
    let safe_name: String = file_name
        .chars()
        .map(|c| if c == '/' || c == '\0' { '_' } else { c })
        .collect();
    let name = if safe_name.is_empty() {
        "preview".to_string()
    } else {
        safe_name
    };
    let dir = std::env::temp_dir().join("veloce-ql").join(uri_hash);
    dir.join(name)
}

/// Ensure the parent directory exists before streaming a remote file into it.
pub fn prepare_parent(path: &Path) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|err| format!("Cannot prepare Quick Look cache: {err}"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qlmanage_args_prefix_p_and_preserve_all_paths() {
        let args = qlmanage_args(&[PathBuf::from("/tmp/a.mp4"), PathBuf::from("/tmp/b.pdf")]);
        assert_eq!(args, ["-p", "/tmp/a.mp4", "/tmp/b.pdf"]);
    }

    #[test]
    fn remote_ql_cache_path_sanitizes_slashes() {
        let p = remote_ql_cache_path("abc123", "dir/movie.mov");
        assert!(p.to_string_lossy().contains("veloce-ql/abc123/dir_movie.mov"));
    }
}
