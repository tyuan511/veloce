//! External code editor discovery and local / remote-SSH launch command
//! builders (Zed, Cursor, VS Code, Windsurf, Xcode, Sublime Text, JetBrains).
//!
//! Discovery and URI/argument construction are pure functions covered by unit
//! tests; spawning the chosen editor runs off the UI thread.

use std::{
    path::{Path, PathBuf},
    process::Command,
};

/// Well-known developer editors in preference order.
pub const KNOWN_EDITORS: &[(&str, &str)] = &[
    ("Zed", "zed"),
    ("Cursor", "cursor"),
    ("Visual Studio Code", "code"),
    ("Windsurf", "windsurf"),
    ("Sublime Text", "subl"),
    ("Xcode", "xed"),
];

/// An installed editor bundle on this machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditorApp {
    pub name: String,
    pub cli: String,
    pub bundle: PathBuf,
}

/// Remote SSH coordinates needed to construct `zed ssh://...` or
/// `vscode-remote://ssh-remote+...` URIs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteSshTarget {
    pub user: String,
    pub host: String,
    pub port: Option<u16>,
    pub remote_path: String,
}

/// Discover installed editors under `roots` in [`KNOWN_EDITORS`] priority order.
pub fn find_installed_editors(roots: &[PathBuf]) -> Vec<EditorApp> {
    KNOWN_EDITORS
        .iter()
        .filter_map(|(name, cli)| {
            roots.iter().find_map(|root| {
                let bundle = root.join(format!("{name}.app"));
                bundle.is_dir().then(|| EditorApp {
                    name: (*name).to_string(),
                    cli: (*cli).to_string(),
                    bundle,
                })
            })
        })
        .collect()
}

pub fn discover_editors() -> Vec<EditorApp> {
    find_installed_editors(&crate::terminals::default_roots())
}

/// Build the remote URI for `editor` pointing at `target`, if that editor
/// supports direct SSH remote opening.
pub fn remote_editor_uri(editor_name: &str, target: &RemoteSshTarget) -> Option<String> {
    let path = if target.remote_path.starts_with('/') {
        target.remote_path.clone()
    } else {
        format!("/{}", target.remote_path)
    };
    let authority = match target.port {
        Some(port) if port != 22 => format!("{}@{}:{}", target.user, target.host, port),
        _ => format!("{}@{}", target.user, target.host),
    };
    match editor_name {
        "Zed" => Some(format!("ssh://{authority}{path}")),
        "Cursor" | "Visual Studio Code" | "Windsurf" => {
            Some(format!("vscode-remote://ssh-remote+{authority}{path}"))
        }
        _ => None,
    }
}

/// Open a local file or directory in `editor`.
pub fn open_local_in_editor(editor: &EditorApp, path: &Path) -> Result<(), String> {
    let status = Command::new("open")
        .arg("-a")
        .arg(&editor.name)
        .arg(path)
        .status()
        .map_err(|e| format!("Failed to launch {}: {e}", editor.name))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{} exited with {status}", editor.name))
    }
}

/// Open a remote SFTP directory in `editor` using its native SSH remote URI.
pub fn open_remote_in_editor(
    editor: &EditorApp,
    target: &RemoteSshTarget,
    is_dir: bool,
) -> Result<(), String> {
    let uri = remote_editor_uri(&editor.name, target)
        .ok_or_else(|| format!("{} does not support SSH remote URIs", editor.name))?;

    // Try the bundled CLI binary inside the `.app` first so it works even when
    // the user never added `zed` / `cursor` / `code` to `$PATH`.
    let bundled_cli = match editor.name.as_str() {
        "Zed" => Some(editor.bundle.join("Contents/MacOS/cli")),
        "Cursor" | "Visual Studio Code" | "Windsurf" => Some(
            editor
                .bundle
                .join(format!("Contents/Resources/app/bin/{}", editor.cli)),
        ),
        _ => None,
    };

    if let Some(cli) = bundled_cli.filter(|p| p.is_file()) {
        let mut cmd = Command::new(cli);
        if editor.name == "Zed" {
            cmd.arg(&uri);
        } else {
            cmd.arg(if is_dir { "--folder-uri" } else { "--file-uri" })
                .arg(&uri);
        }
        if cmd.status().is_ok_and(|s| s.success()) {
            return Ok(());
        }
    }

    // Fallback: ask macOS LaunchServices to open the URI with the app.
    let status = Command::new("open")
        .arg("-a")
        .arg(&editor.name)
        .arg(&uri)
        .status()
        .map_err(|e| format!("Failed to launch {}: {e}", editor.name))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{} could not open {uri}", editor.name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovers_known_editors_in_priority_order() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("Cursor.app/Contents")).unwrap();
        std::fs::create_dir_all(root.path().join("Zed.app/Contents")).unwrap();
        std::fs::create_dir_all(root.path().join("Notes.app/Contents")).unwrap();

        let found = find_installed_editors(&[root.path().to_path_buf()]);
        let names: Vec<&str> = found.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["Zed", "Cursor"]);
    }

    #[test]
    fn builds_remote_ssh_uris_for_zed_and_vscode_family() {
        let target = RemoteSshTarget {
            user: "deploy".into(),
            host: "prod.example.com".into(),
            port: Some(2222),
            remote_path: "/srv/app".into(),
        };
        assert_eq!(
            remote_editor_uri("Zed", &target).as_deref(),
            Some("ssh://deploy@prod.example.com:2222/srv/app")
        );
        assert_eq!(
            remote_editor_uri("Cursor", &target).as_deref(),
            Some("vscode-remote://ssh-remote+deploy@prod.example.com:2222/srv/app")
        );
        assert_eq!(
            remote_editor_uri("Visual Studio Code", &target).as_deref(),
            Some("vscode-remote://ssh-remote+deploy@prod.example.com:2222/srv/app")
        );
        assert!(remote_editor_uri("Xcode", &target).is_none());
    }
}
