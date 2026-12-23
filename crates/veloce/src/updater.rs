//! Self-update engine modeled on VeloDB: automatic domestic GitHub mirror
//! selection with direct GitHub fallback, `latest.json` + GitHub API + `ungh.cc`
//! metadata parsing, streaming SHA-256 verification, and atomic macOS `.app`
//! staging & replacement via `scripts/update-macos.sh`.

use std::{
    fs::File,
    io::{Read as _, Write as _},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use anyhow::{Context, Result, bail, ensure};
use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tempfile::TempDir;

use crate::{
    i18n::{tr, trf},
    settings::UpdateMirrorPref,
};

pub const CURRENT: &str = env!("CARGO_PKG_VERSION");
const DEFAULT_REPOSITORY: &str = "tyuan511/veloce";
const INSTALL_SCRIPT: &str = include_str!("../../../scripts/update-macos.sh");

const CHINA_GITHUB_MIRRORS: &[&str] = &["https://ghfast.top", "https://gh-proxy.com"];
const DIRECT_CONNECT_TIMEOUT_SECS: u64 = 3;
const DIRECT_REQUEST_TIMEOUT_SECS: u64 = 6;
const MIRROR_CONNECT_TIMEOUT_SECS: u64 = 4;
const MIRROR_REQUEST_TIMEOUT_SECS: u64 = 10;
const DOWNLOAD_CONNECT_TIMEOUT_SECS: u64 = 6;
const DOWNLOAD_MAX_TIME_SECS: u64 = 600;
const STATUS_MARKER: &str = "\n__VELOCE_HTTP_STATUS__:";

#[derive(Deserialize)]
struct GithubRelease {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<Asset>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LatestManifest {
    tag: String,
    #[serde(default)]
    assets: Vec<Asset>,
}

#[derive(Debug, Deserialize)]
struct UnghResponse {
    release: Option<UnghRelease>,
}

#[derive(Debug, Deserialize)]
struct UnghRelease {
    tag: String,
    #[serde(default)]
    assets: Vec<UnghAsset>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UnghAsset {
    #[serde(default)]
    size: u64,
    download_url: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct Asset {
    pub name: String,
    #[serde(default)]
    pub size: u64,
    #[serde(default, alias = "sha256")]
    digest: Option<String>,
    #[serde(default, alias = "url", alias = "downloadUrl")]
    browser_download_url: Option<String>,
    #[serde(skip)]
    mirror_urls: Vec<String>,
}

impl Asset {
    fn normalized_sha256(&self) -> Option<Vec<u8>> {
        let raw = self.digest.as_deref()?.trim();
        let hex_part = raw
            .strip_prefix("sha256:")
            .or_else(|| raw.strip_prefix("SHA256:"))
            .unwrap_or(raw);
        hex::decode(hex_part)
            .ok()
            .filter(|digest| digest.len() == 32)
    }

    fn canonical_url(&self, repo: &str, version: &Version) -> String {
        self.browser_download_url
            .clone()
            .filter(|u| !u.trim().is_empty())
            .unwrap_or_else(|| {
                format!(
                    "https://github.com/{repo}/releases/download/v{version}/{}",
                    self.name
                )
            })
    }

    fn download_candidates(&self, repo: &str, version: &Version) -> Vec<String> {
        let primary = self.canonical_url(repo, version);
        let mut candidates = Vec::with_capacity(1 + self.mirror_urls.len());
        candidates.push(primary);
        for url in &self.mirror_urls {
            if !candidates.contains(url) {
                candidates.push(url.clone());
            }
        }
        candidates
    }
}

#[derive(Clone, Debug)]
pub struct Release {
    pub version: Version,
    pub asset: Option<Asset>,
    pub(crate) repository: String,
}

impl Release {
    pub fn page(&self) -> String {
        format!(
            "https://github.com/{}/releases/tag/v{}",
            self.repository, self.version
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum MirrorPreference {
    Auto,
    DirectOnly,
    Custom(String),
}

fn update_repo() -> String {
    std::env::var("VELOCE_UPDATE_REPO")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_REPOSITORY.to_owned())
}

fn custom_update_api_url() -> Option<String> {
    std::env::var("VELOCE_UPDATE_API_URL")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn resolve_mirror_preference(env_val: Option<&str>, setting: UpdateMirrorPref) -> MirrorPreference {
    if let Some(raw) = env_val {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
            return MirrorPreference::Auto;
        }
        if trimmed.eq_ignore_ascii_case("direct")
            || trimmed.eq_ignore_ascii_case("off")
            || trimmed.eq_ignore_ascii_case("none")
        {
            return MirrorPreference::DirectOnly;
        }
        return MirrorPreference::Custom(trimmed.trim_end_matches('/').to_owned());
    }
    match setting {
        UpdateMirrorPref::Auto => MirrorPreference::Auto,
        UpdateMirrorPref::Direct => MirrorPreference::DirectOnly,
    }
}

fn mirror_prefixed_url(mirror_base: &str, target_url: &str) -> String {
    let base = mirror_base.trim_end_matches('/');
    if base.is_empty() || !target_url.starts_with("https://") {
        return target_url.to_owned();
    }
    format!("{base}/{target_url}")
}

fn latest_manifest_url(repo: &str) -> String {
    format!("https://github.com/{repo}/releases/latest/download/latest.json")
}

fn github_latest_release_url(repo: &str) -> String {
    format!("https://api.github.com/repos/{repo}/releases/latest")
}

fn ungh_latest_release_url(repo: &str) -> String {
    format!("https://ungh.cc/repos/{repo}/releases/latest")
}

fn newer_release_from_parts(
    repo: &str,
    tag_name: &str,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
    current: &Version,
    platform_asset: Option<&str>,
) -> Result<Option<Release>> {
    if draft || prerelease {
        return Ok(None);
    }
    let tag = tag_name
        .trim()
        .strip_prefix('v')
        .or_else(|| tag_name.trim().strip_prefix('V'))
        .context(tr("Unrecognized release tag"))?;
    let version = Version::parse(tag).context(tr("Unrecognized release version"))?;
    if !version.pre.is_empty() || !version.cmp_precedence(current).is_gt() {
        return Ok(None);
    }
    let asset = platform_asset.and_then(|suffix| {
        let name = format!("Veloce-v{version}-{suffix}.dmg");
        assets.into_iter().find(|asset| asset.name == name)
    });
    Ok(Some(Release {
        version,
        asset,
        repository: repo.to_owned(),
    }))
}

fn parse_latest_manifest_json(
    repo: &str,
    bytes: &[u8],
    current: &Version,
    platform_asset: Option<&str>,
) -> Result<Option<Release>> {
    let manifest: LatestManifest = serde_json::from_slice(bytes)?;
    if manifest.assets.is_empty() {
        return Ok(None);
    }
    newer_release_from_parts(
        repo,
        &manifest.tag,
        false,
        false,
        manifest.assets,
        current,
        platform_asset,
    )
}

fn parse_github_release_json(
    repo: &str,
    bytes: &[u8],
    current: &Version,
    platform_asset: Option<&str>,
) -> Result<Option<Release>> {
    let release: GithubRelease = serde_json::from_slice(bytes)?;
    newer_release_from_parts(
        repo,
        &release.tag_name,
        release.draft,
        release.prerelease,
        release.assets,
        current,
        platform_asset,
    )
}

fn parse_release_response(
    repo: &str,
    bytes: &[u8],
    current: &Version,
    platform_asset: Option<&str>,
) -> Result<Option<Release>> {
    if let Ok(result) = parse_latest_manifest_json(repo, bytes, current, platform_asset) {
        return Ok(result);
    }
    parse_github_release_json(repo, bytes, current, platform_asset)
}

fn parse_ungh_release_json(
    repo: &str,
    bytes: &[u8],
    current: &Version,
    platform_asset: Option<&str>,
) -> Result<Option<Release>> {
    let parsed: UnghResponse = serde_json::from_slice(bytes)?;
    let Some(release) = parsed.release else {
        return Ok(None);
    };
    let assets = release
        .assets
        .into_iter()
        .filter_map(|item| {
            let name = item.download_url.rsplit('/').next()?.to_owned();
            if name.is_empty() {
                return None;
            }
            Some(Asset {
                name,
                size: item.size,
                digest: None,
                browser_download_url: Some(item.download_url),
                mirror_urls: Vec::new(),
            })
        })
        .collect();
    newer_release_from_parts(
        repo,
        &release.tag,
        false,
        false,
        assets,
        current,
        platform_asset,
    )
}

fn apply_mirror_routes(
    release: &mut Release,
    preferred_mirror: Option<&str>,
    allow_mirrors: bool,
) {
    let Some(asset) = release.asset.as_mut() else {
        return;
    };
    if !allow_mirrors {
        asset.mirror_urls.clear();
        return;
    }

    let direct_url = asset.canonical_url(&release.repository, &release.version);
    let mut ordered_mirrors = Vec::new();
    if let Some(pref) = preferred_mirror {
        ordered_mirrors.push(mirror_prefixed_url(pref, &direct_url));
    }
    for &mirror in CHINA_GITHUB_MIRRORS {
        if preferred_mirror == Some(mirror) {
            continue;
        }
        let candidate = mirror_prefixed_url(mirror, &direct_url);
        if !ordered_mirrors.contains(&candidate) {
            ordered_mirrors.push(candidate);
        }
    }

    if !ordered_mirrors.is_empty() {
        // Prefer fast mirrors first; keep direct GitHub as final fallback.
        asset.browser_download_url = Some(ordered_mirrors.remove(0));
        ordered_mirrors.push(direct_url);
    } else {
        asset.browser_download_url = Some(direct_url);
    }

    asset.mirror_urls = ordered_mirrors;
}

fn parse_curl_response(raw: &[u8]) -> Result<(u16, Vec<u8>)> {
    let marker = STATUS_MARKER.as_bytes();
    let split_at = raw
        .windows(marker.len())
        .rposition(|window| window == marker)
        .context(tr("Malformed HTTP response"))?;
    let body = raw[..split_at].to_vec();
    let status_str = std::str::from_utf8(&raw[split_at + marker.len()..])?.trim();
    let status: u16 = status_str.parse().context(tr("Invalid HTTP status code"))?;
    Ok((status, body))
}

/// Fetches a URL over HTTPS via system `curl`, respecting macOS proxy settings
/// without bundling a separate TLS/HTTP runtime in the UI binary.
fn get_bytes(
    url: &str,
    accept: &str,
    github_api: bool,
    connect_timeout_secs: u64,
    request_timeout_secs: u64,
) -> Result<(u16, Vec<u8>)> {
    ensure!(
        url.starts_with("https://"),
        tr("Update requests require HTTPS")
    );
    let mut cmd = Command::new("/usr/bin/curl");
    cmd.args([
        "--silent",
        "--show-error",
        "--location",
        "--proto",
        "=https",
        "--proto-redir",
        "=https",
        "--connect-timeout",
        &connect_timeout_secs.to_string(),
        "--max-time",
        &request_timeout_secs.to_string(),
        "--user-agent",
        concat!("Veloce/", env!("CARGO_PKG_VERSION")),
        "-H",
        &format!("Accept: {accept}"),
        "-H",
        "Cache-Control: no-cache",
        "-H",
        "Pragma: no-cache",
    ]);
    if github_api {
        cmd.args(["-H", "X-GitHub-Api-Version: 2022-11-28"]);
    }
    cmd.args(["-w", &format!("{STATUS_MARKER}%{{http_code}}"), url]);
    let output = cmd.output().context(tr("Failed to run curl"))?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    parse_curl_response(&output.stdout)
}

fn fetch_from_api(
    repo: &str,
    url: &str,
    current: &Version,
    platform_asset: Option<&str>,
    connect_timeout_secs: u64,
    request_timeout_secs: u64,
) -> Result<Option<Release>> {
    let (status, bytes) = get_bytes(
        url,
        "application/vnd.github+json, application/json",
        true,
        connect_timeout_secs,
        request_timeout_secs,
    )
    .context(tr("Failed to connect to GitHub"))?;

    if status == 404 {
        return Ok(None);
    }
    if status == 403 {
        bail!(tr("GitHub API rate limit exceeded, please try again later"));
    }
    ensure!(
        (200..300).contains(&status),
        trf("Update server returned HTTP {}", &[&status.to_string()])
    );
    parse_release_response(repo, &bytes, current, platform_asset)
}

fn try_fetch_manifest(
    repo: &str,
    url: &str,
    current: &Version,
    platform_asset: Option<&str>,
    connect_timeout_secs: u64,
    request_timeout_secs: u64,
) -> Result<(u16, Option<Release>)> {
    let (status, bytes) = get_bytes(
        url,
        "application/json",
        false,
        connect_timeout_secs,
        request_timeout_secs,
    )?;
    if !(200..300).contains(&status) {
        return Ok((status, None));
    }
    let parsed = parse_latest_manifest_json(repo, &bytes, current, platform_asset)?;
    Ok((status, parsed))
}

fn fetch_via_china_mirrors(
    repo: &str,
    manifest_url: &str,
    current: &Version,
    platform_asset: Option<&str>,
) -> Result<Option<Release>> {
    let mut saw_404 = false;
    let mut saw_ok_none = false;
    let mut working_mirror: Option<&str> = None;

    for &mirror in CHINA_GITHUB_MIRRORS {
        let proxied = mirror_prefixed_url(mirror, manifest_url);
        if let Ok((status, maybe_release)) = try_fetch_manifest(
            repo,
            &proxied,
            current,
            platform_asset,
            MIRROR_CONNECT_TIMEOUT_SECS,
            MIRROR_REQUEST_TIMEOUT_SECS,
        ) {
            if (200..300).contains(&status) {
                if working_mirror.is_none() {
                    working_mirror = Some(mirror);
                }
                if let Some(mut r) = maybe_release {
                    apply_mirror_routes(&mut r, Some(mirror), true);
                    return Ok(Some(r));
                }
                // Don't stop early on `Ok(None)` in case this mirror serves a cached older manifest.
                saw_ok_none = true;
                continue;
            }
            if status == 404 {
                saw_404 = true;
                if working_mirror.is_none() {
                    working_mirror = Some(mirror);
                }
            }
        }
    }

    let api_url = github_latest_release_url(repo);
    let proxied_api = mirror_prefixed_url("https://gh-proxy.com", &api_url);
    if let Ok(parsed) = fetch_from_api(
        repo,
        &proxied_api,
        current,
        platform_asset,
        MIRROR_CONNECT_TIMEOUT_SECS,
        MIRROR_REQUEST_TIMEOUT_SECS,
    ) {
        if let Some(mut r) = parsed {
            let mirror = working_mirror.unwrap_or(CHINA_GITHUB_MIRRORS[0]);
            apply_mirror_routes(&mut r, Some(mirror), true);
            return Ok(Some(r));
        }
        saw_ok_none = true;
    }

    if let Ok((status, bytes)) = get_bytes(
        &ungh_latest_release_url(repo),
        "application/json",
        false,
        MIRROR_CONNECT_TIMEOUT_SECS,
        MIRROR_REQUEST_TIMEOUT_SECS,
    ) && (200..300).contains(&status)
        && let Ok(parsed) = parse_ungh_release_json(repo, &bytes, current, platform_asset)
    {
        if let Some(mut r) = parsed {
            let mirror = working_mirror.unwrap_or(CHINA_GITHUB_MIRRORS[0]);
            apply_mirror_routes(&mut r, Some(mirror), true);
            return Ok(Some(r));
        }
        saw_ok_none = true;
    }

    if saw_ok_none || saw_404 {
        return Ok(None);
    }
    bail!(tr("Failed to connect to GitHub or update mirrors"))
}

/// Checks for a newer stable release using automatic mirror selection and
/// direct GitHub failover. Runs blocking network I/O — call off the UI thread.
pub fn check(setting_mirror: UpdateMirrorPref) -> Result<Option<Release>> {
    let repo = update_repo();
    let current = Version::parse(CURRENT)?;
    let platform_asset = macos_asset();

    if let Some(custom_url) = custom_update_api_url() {
        return fetch_from_api(
            &repo,
            &custom_url,
            &current,
            platform_asset,
            MIRROR_CONNECT_TIMEOUT_SECS,
            MIRROR_REQUEST_TIMEOUT_SECS,
        );
    }

    let manifest_url = latest_manifest_url(&repo);
    let env_mirror = std::env::var("VELOCE_UPDATE_MIRROR").ok();
    let pref = resolve_mirror_preference(env_mirror.as_deref(), setting_mirror);

    if let MirrorPreference::Custom(ref custom_mirror) = pref {
        let proxied_manifest = mirror_prefixed_url(custom_mirror, &manifest_url);
        if let Ok((status, maybe_release)) = try_fetch_manifest(
            &repo,
            &proxied_manifest,
            &current,
            platform_asset,
            MIRROR_CONNECT_TIMEOUT_SECS,
            MIRROR_REQUEST_TIMEOUT_SECS,
        ) && (200..300).contains(&status)
        {
            return Ok(maybe_release.map(|mut r| {
                apply_mirror_routes(&mut r, Some(custom_mirror), true);
                r
            }));
        }

        let api_url = github_latest_release_url(&repo);
        let proxied_api = mirror_prefixed_url(custom_mirror, &api_url);
        let release = fetch_from_api(
            &repo,
            &proxied_api,
            &current,
            platform_asset,
            MIRROR_CONNECT_TIMEOUT_SECS,
            MIRROR_REQUEST_TIMEOUT_SECS,
        )?;
        return Ok(release.map(|mut r| {
            apply_mirror_routes(&mut r, Some(custom_mirror), true);
            r
        }));
    }

    let allow_mirrors = pref == MirrorPreference::Auto;

    // Step 1: When mirrors are allowed (default), prefer domestic mirrors first.
    let mirror_result = if allow_mirrors {
        match fetch_via_china_mirrors(&repo, &manifest_url, &current, platform_asset) {
            Ok(Some(r)) => return Ok(Some(r)),
            other => Some(other),
        }
    } else {
        None
    };

    // Step 2: Direct GitHub fallback (or primary when set to Direct).
    let mut direct_github_reachable = false;
    match get_bytes(
        &manifest_url,
        "application/json",
        false,
        DIRECT_CONNECT_TIMEOUT_SECS,
        DIRECT_REQUEST_TIMEOUT_SECS,
    ) {
        Ok((status, bytes)) if (200..300).contains(&status) => {
            if let Ok(parsed) = parse_latest_manifest_json(&repo, &bytes, &current, platform_asset)
            {
                return Ok(parsed.map(|mut r| {
                    apply_mirror_routes(&mut r, None, allow_mirrors);
                    r
                }));
            }
            direct_github_reachable = true;
        }
        Ok((404, _)) => {
            direct_github_reachable = true;
        }
        _ => {}
    }

    if direct_github_reachable {
        let api_url = github_latest_release_url(&repo);
        match fetch_from_api(
            &repo,
            &api_url,
            &current,
            platform_asset,
            DIRECT_CONNECT_TIMEOUT_SECS + 1,
            DIRECT_REQUEST_TIMEOUT_SECS + 2,
        ) {
            Ok(Some(mut r)) => {
                apply_mirror_routes(&mut r, None, allow_mirrors);
                return Ok(Some(r));
            }
            Ok(None) => return Ok(None),
            Err(err) if !allow_mirrors => return Err(err),
            Err(_) => {}
        }
    }

    if let Some(res) = mirror_result {
        return res;
    }

    bail!(tr(
        "Cannot reach GitHub directly and update mirrors are disabled"
    ))
}

fn macos_asset() -> Option<&'static str> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    if cfg!(target_arch = "aarch64") {
        Some("macos-arm64")
    } else {
        Some("macos-x86_64")
    }
}

/// Returns the `.app` bundle path when running from an installed `Veloce.app`.
pub fn installed_bundle() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
    let bundle = exe.ancestors().nth(3)?;
    (bundle.extension()? == "app"
        && exe.strip_prefix(bundle).ok()? == Path::new("Contents/MacOS/veloce"))
    .then(|| bundle.to_owned())
}

pub struct PreparedUpdate {
    root: TempDir,
    target: PathBuf,
}

impl PreparedUpdate {
    /// Launches the detached macOS swap-and-relaunch script; caller should quit
    /// immediately afterwards so the script can replace the bundle safely.
    pub fn restart(&mut self) -> Result<()> {
        Command::new("/bin/sh")
            .args(["-c", INSTALL_SCRIPT, "veloce-update", "install"])
            .arg(self.root.path())
            .arg(&self.target)
            .arg(std::process::id().to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .context(tr("Failed to launch update installer"))?;
        self.root.disable_cleanup(true);
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Progress {
    Download(u8),
    Preparing,
}

pub enum DownloadOutcome {
    Ready(PreparedUpdate),
    Manual,
    Cancelled,
}

/// Downloads the DMG via auto-selected mirrors (falling back to direct GitHub),
/// verifies its exact size & SHA-256 checksum, and stages `Veloce.app` next to
/// the installed bundle. Runs blocking I/O — call off the UI thread.
pub fn prepare(
    release: Release,
    target: PathBuf,
    progress: async_channel::Sender<Progress>,
    cancel: Arc<AtomicBool>,
) -> Result<DownloadOutcome> {
    let asset = release
        .asset
        .as_ref()
        .context(tr("No matching installer package found"))?;
    let Some(expected_sha256) = asset.normalized_sha256() else {
        return Ok(DownloadOutcome::Manual);
    };
    let parent = target
        .parent()
        .context(tr("Failed to locate application directory"))?;
    let mut staging = tempfile::Builder::new();
    staging.prefix(".veloce-update-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        staging.permissions(std::fs::Permissions::from_mode(0o700));
    }
    let root = match staging.tempdir_in(parent) {
        Ok(root) => root,
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::ReadOnlyFilesystem
            ) =>
        {
            return Ok(DownloadOutcome::Manual);
        }
        Err(e) => return Err(e.into()),
    };

    let dmg = root.path().join("update.dmg");
    let candidates = asset.download_candidates(&release.repository, &release.version);
    match download_with_mirrors(
        asset.size,
        &expected_sha256,
        &candidates,
        &dmg,
        &progress,
        &cancel,
    )? {
        DownloadResult::Completed => {}
        DownloadResult::Cancelled => return Ok(DownloadOutcome::Cancelled),
    }

    let _ = progress.try_send(Progress::Preparing);
    let result = Command::new("/bin/sh")
        .args(["-c", INSTALL_SCRIPT, "veloce-update", "stage"])
        .arg(root.path())
        .arg(&target)
        .arg(release.version.to_string())
        .arg(CURRENT)
        .output()
        .context(tr("Failed to prepare installer package"))?;
    ensure!(
        result.status.success(),
        trf(
            "Failed to prepare update: {}",
            &[String::from_utf8_lossy(&result.stderr).trim()]
        )
    );
    let _ = std::fs::remove_file(&dmg);
    Ok(DownloadOutcome::Ready(PreparedUpdate { root, target }))
}

enum DownloadResult {
    Completed,
    Cancelled,
}

fn download_with_mirrors(
    expected_size: u64,
    expected_sha256: &[u8],
    candidates: &[String],
    dmg: &Path,
    progress: &async_channel::Sender<Progress>,
    cancel: &AtomicBool,
) -> Result<DownloadResult> {
    ensure!(expected_size > 0, tr("GitHub installer package is empty"));
    let mut last_err: Option<anyhow::Error> = None;

    for url in candidates {
        if cancel.load(Ordering::Relaxed) {
            return Ok(DownloadResult::Cancelled);
        }
        let _ = progress.try_send(Progress::Download(0));
        match download_single(url, expected_size, expected_sha256, dmg, progress, cancel) {
            Ok(DownloadResult::Completed) => return Ok(DownloadResult::Completed),
            Ok(DownloadResult::Cancelled) => return Ok(DownloadResult::Cancelled),
            Err(err) => last_err = Some(err),
        }
    }

    Err(last_err.unwrap_or_else(|| anyhow::anyhow!(tr("Failed to download update package"))))
}

fn download_single(
    url: &str,
    expected_size: u64,
    expected_sha256: &[u8],
    dmg: &Path,
    progress: &async_channel::Sender<Progress>,
    cancel: &AtomicBool,
) -> Result<DownloadResult> {
    ensure!(
        url.starts_with("https://"),
        tr("Update requests require HTTPS")
    );
    let mut child = Command::new("/usr/bin/curl")
        .args([
            "--silent",
            "--show-error",
            "--fail",
            "--location",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--connect-timeout",
            &DOWNLOAD_CONNECT_TIMEOUT_SECS.to_string(),
            "--max-time",
            &DOWNLOAD_MAX_TIME_SECS.to_string(),
            "--user-agent",
            concat!("Veloce/", env!("CARGO_PKG_VERSION")),
            url,
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context(tr("Failed to run curl"))?;

    let mut stdout = child
        .stdout
        .take()
        .context(tr("Failed to read download stream"))?;
    let mut file = File::create(dmg)?;
    let mut digest = Sha256::new();
    let mut received = 0u64;
    let mut last_percent = 0u8;
    let mut buf = [0u8; 64 * 1024];

    loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(DownloadResult::Cancelled);
        }
        let n = stdout.read(&mut buf)?;
        if n == 0 {
            break;
        }
        received += n as u64;
        if received > expected_size {
            let _ = child.kill();
            let _ = child.wait();
            bail!(tr("Installer package exceeds size declared by GitHub"));
        }
        file.write_all(&buf[..n])?;
        digest.update(&buf[..n]);
        let percent = (received.saturating_mul(100) / expected_size) as u8;
        if percent != last_percent {
            last_percent = percent;
            let _ = progress.try_send(Progress::Download(percent));
        }
    }

    file.flush()?;
    let output = child.wait_with_output()?;
    if cancel.load(Ordering::Relaxed) {
        return Ok(DownloadResult::Cancelled);
    }
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    if received != expected_size || digest.finalize()[..] != *expected_sha256 {
        bail!(tr("Package size or SHA-256 checksum mismatch, please retry download"));
    }
    Ok(DownloadResult::Completed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample_release(tag: &str) -> GithubRelease {
        serde_json::from_value(json!({
            "tag_name": tag,
            "draft": false,
            "prerelease": false,
            "assets": [
                {"name": "Veloce-v1.10.0-macos-x86_64.dmg", "size": 42},
                {"name": "Veloce-v1.9.0-macos-arm64.dmg", "size": 42},
                {"name": "Veloce-v1.10.0-macos-arm64.dmg", "size": 42}
            ]
        }))
        .unwrap()
    }

    fn newer(
        release: GithubRelease,
        current: &Version,
        platform_asset: Option<&str>,
    ) -> Result<Option<Release>> {
        newer_release_from_parts(
            DEFAULT_REPOSITORY,
            &release.tag_name,
            release.draft,
            release.prerelease,
            release.assets,
            current,
            platform_asset,
        )
    }

    #[test]
    fn selects_only_the_exact_release_and_platform_asset() {
        let current = Version::new(1, 9, 0);
        let update = newer(sample_release("v1.10.0"), &current, Some("macos-arm64"))
            .unwrap()
            .unwrap();
        assert_eq!(update.asset.unwrap().name, "Veloce-v1.10.0-macos-arm64.dmg");

        let update = newer(sample_release("v1.10.0"), &current, Some("macos-x86_64"))
            .unwrap()
            .unwrap();
        assert_eq!(
            update.asset.unwrap().name,
            "Veloce-v1.10.0-macos-x86_64.dmg"
        );

        assert!(
            newer(sample_release("v1.10.0"), &current, None)
                .unwrap()
                .unwrap()
                .asset
                .is_none()
        );
        assert!(
            newer(sample_release("v1.11.0"), &current, Some("macos-arm64"))
                .unwrap()
                .unwrap()
                .asset
                .is_none()
        );
    }

    #[test]
    fn offers_only_a_newer_published_stable_version() {
        let current = Version::new(1, 9, 0);
        for tag in ["v1.9.0", "v1.8.9", "v2.0.0-rc.1"] {
            assert!(
                newer(sample_release(tag), &current, Some("macos-arm64"))
                    .unwrap()
                    .is_none()
            );
        }
        let mut draft = sample_release("v1.10.0");
        draft.draft = true;
        assert!(
            newer(draft, &current, Some("macos-arm64"))
                .unwrap()
                .is_none()
        );
        let mut preview = sample_release("v1.10.0");
        preview.prerelease = true;
        assert!(
            newer(preview, &current, Some("macos-arm64"))
                .unwrap()
                .is_none()
        );
        assert!(newer(sample_release("invalid"), &current, Some("macos-arm64")).is_err());
    }

    #[test]
    fn parses_latest_manifest_with_bare_and_prefixed_sha256() {
        let hex = "ac7f662631601efdc60de6aca8a65807c6b22613eb4f4406d5f2eac546154d83";
        let payload = serde_json::to_vec(&json!({
            "version": "0.2.0",
            "tag": "v0.2.0",
            "releaseUrl": "https://github.com/tyuan511/veloce/releases/tag/v0.2.0",
            "assets": [{
                "name": "Veloce-v0.2.0-macos-arm64.dmg",
                "size": 14713010,
                "sha256": hex,
                "url": "https://github.com/tyuan511/veloce/releases/download/v0.2.0/Veloce-v0.2.0-macos-arm64.dmg"
            }]
        }))
        .unwrap();

        let rel = parse_latest_manifest_json(
            DEFAULT_REPOSITORY,
            &payload,
            &Version::new(0, 1, 0),
            Some("macos-arm64"),
        )
        .unwrap()
        .unwrap();

        assert_eq!(rel.version, Version::new(0, 2, 0));
        let asset = rel.asset.unwrap();
        assert_eq!(asset.normalized_sha256().unwrap(), hex::decode(hex).unwrap());
        assert_eq!(
            asset.canonical_url(DEFAULT_REPOSITORY, &rel.version),
            "https://github.com/tyuan511/veloce/releases/download/v0.2.0/Veloce-v0.2.0-macos-arm64.dmg"
        );

        let prefixed = Asset {
            digest: Some(format!("sha256:{hex}")),
            ..asset
        };
        assert_eq!(
            prefixed.normalized_sha256().unwrap(),
            hex::decode(hex).unwrap()
        );
    }

    #[test]
    fn parses_ungh_release_and_derives_asset_name() {
        let payload = serde_json::to_vec(&json!({
            "release": {
                "tag": "v0.2.0",
                "assets": [{
                    "size": 12345,
                    "downloadUrl": "https://github.com/tyuan511/veloce/releases/download/v0.2.0/Veloce-v0.2.0-macos-arm64.dmg"
                }]
            }
        }))
        .unwrap();

        let rel = parse_ungh_release_json(
            DEFAULT_REPOSITORY,
            &payload,
            &Version::new(0, 1, 0),
            Some("macos-arm64"),
        )
        .unwrap()
        .unwrap();
        let asset = rel.asset.unwrap();
        assert_eq!(asset.name, "Veloce-v0.2.0-macos-arm64.dmg");
        assert!(asset.normalized_sha256().is_none());
    }

    #[test]
    fn apply_mirror_routes_orders_candidates_with_direct_fallback() {
        let base_release = Release {
            version: Version::new(0, 2, 0),
            repository: DEFAULT_REPOSITORY.to_owned(),
            asset: Some(Asset {
                name: "Veloce-v0.2.0-macos-arm64.dmg".into(),
                size: 100,
                digest: None,
                browser_download_url: Some(
                    "https://github.com/tyuan511/veloce/releases/download/v0.2.0/Veloce-v0.2.0-macos-arm64.dmg".into(),
                ),
                mirror_urls: Vec::new(),
            }),
        };

        let mut default_auto = base_release.clone();
        apply_mirror_routes(&mut default_auto, None, true);
        let candidates = default_auto
            .asset
            .as_ref()
            .unwrap()
            .download_candidates(DEFAULT_REPOSITORY, &default_auto.version);
        assert_eq!(
            candidates,
            vec![
                "https://ghfast.top/https://github.com/tyuan511/veloce/releases/download/v0.2.0/Veloce-v0.2.0-macos-arm64.dmg",
                "https://gh-proxy.com/https://github.com/tyuan511/veloce/releases/download/v0.2.0/Veloce-v0.2.0-macos-arm64.dmg",
                "https://github.com/tyuan511/veloce/releases/download/v0.2.0/Veloce-v0.2.0-macos-arm64.dmg",
            ]
        );

        let mut via_mirror = base_release.clone();
        apply_mirror_routes(&mut via_mirror, Some("https://gh-proxy.com"), true);
        let mirror_candidates = via_mirror
            .asset
            .as_ref()
            .unwrap()
            .download_candidates(DEFAULT_REPOSITORY, &via_mirror.version);
        assert_eq!(
            mirror_candidates,
            vec![
                "https://gh-proxy.com/https://github.com/tyuan511/veloce/releases/download/v0.2.0/Veloce-v0.2.0-macos-arm64.dmg",
                "https://ghfast.top/https://github.com/tyuan511/veloce/releases/download/v0.2.0/Veloce-v0.2.0-macos-arm64.dmg",
                "https://github.com/tyuan511/veloce/releases/download/v0.2.0/Veloce-v0.2.0-macos-arm64.dmg",
            ]
        );

        let mut direct_only = base_release;
        apply_mirror_routes(&mut direct_only, None, false);
        assert!(direct_only.asset.unwrap().mirror_urls.is_empty());
    }

    #[test]
    fn mirror_preference_respects_env_overrides_and_settings() {
        assert_eq!(
            resolve_mirror_preference(None, UpdateMirrorPref::Auto),
            MirrorPreference::Auto
        );
        assert_eq!(
            resolve_mirror_preference(None, UpdateMirrorPref::Direct),
            MirrorPreference::DirectOnly
        );
        assert_eq!(
            resolve_mirror_preference(Some("direct"), UpdateMirrorPref::Auto),
            MirrorPreference::DirectOnly
        );
        assert_eq!(
            resolve_mirror_preference(Some("https://mirror.example.com/"), UpdateMirrorPref::Direct),
            MirrorPreference::Custom("https://mirror.example.com".into())
        );
    }

    #[test]
    fn parses_curl_status_marker_and_rejects_malformed_output() {
        let raw = format!("{{\"ok\":true}}{STATUS_MARKER}200");
        let (status, body) = parse_curl_response(raw.as_bytes()).unwrap();
        assert_eq!(status, 200);
        assert_eq!(body, br#"{"ok":true}"#);
        assert!(parse_curl_response(b"no marker").is_err());
    }
}
