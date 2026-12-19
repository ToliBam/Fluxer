use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager, State};

const DEFAULT_GITHUB_REPO: &str = "ToliBam/Fluxer";
const CACHE_TTL: Duration = Duration::from_secs(5 * 60);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(300);
pub const UPDATE_CHANNEL_MARKER_KEY: &str = "tauri.updateChannel";

fn github_repo() -> &'static str {
    option_env!("FLUXER_GITHUB_REPO").unwrap_or(DEFAULT_GITHUB_REPO)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UpdateChannel {
    Stable,
    Dev,
}

impl UpdateChannel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Dev => "dev",
        }
    }

    pub fn from_raw(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "stable" | "release" => Some(Self::Stable),
            "dev" | "test" | "canary" | "prerelease" | "beta" => Some(Self::Dev),
            _ => None,
        }
    }

    pub fn default_for_version(version: &str) -> Self {
        if parse_semver(version).is_some_and(|v| v.prerelease.is_some()) {
            Self::Dev
        } else {
            Self::Stable
        }
    }
}

#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InstallMode {
    DevUnpackaged,
    WindowsPortable,
    WindowsInstaller,
    LinuxAppImage,
    PackageManaged,
}

impl InstallMode {
    pub fn is_portable(self) -> bool {
        matches!(self, Self::WindowsPortable | Self::LinuxAppImage)
    }

    pub fn can_self_update(self) -> bool {
        matches!(
            self,
            Self::WindowsPortable | Self::WindowsInstaller | Self::LinuxAppImage
        )
    }
}

pub fn detect_install_mode() -> InstallMode {
    let Ok(exe) = std::env::current_exe() else {
        return InstallMode::PackageManaged;
    };
    let path_lower = exe.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
    if path_lower.contains("/target/debug/") || path_lower.contains("/target/release/") {
        return InstallMode::DevUnpackaged;
    }

    #[cfg(target_os = "windows")]
    {
        let file_name = exe
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let dir = exe.parent();
        let has_portable_marker = dir.is_some_and(|d| {
            d.join("portable.marker").exists() || d.join("fluxer-data").is_dir()
        });
        if file_name.contains("portable") || has_portable_marker {
            return InstallMode::WindowsPortable;
        }
        let has_uninstaller = dir.is_some_and(|d| {
            d.join("uninstall.exe").exists() || d.join("unins000.exe").exists()
        });
        let in_program_files = path_lower.contains("/program files")
            || path_lower.contains("/appdata/local/programs/");
        if has_uninstaller || in_program_files {
            return InstallMode::WindowsInstaller;
        }
        // Standalone single .exe dropped in any user folder
        return InstallMode::WindowsPortable;
    }

    #[cfg(target_os = "linux")]
    {
        if std::env::var_os("APPIMAGE").is_some() {
            return InstallMode::LinuxAppImage;
        }
        return InstallMode::PackageManaged;
    }

    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        InstallMode::PackageManaged
    }
}

/// Cleans up `<exe>.old` left behind after an in-place Windows portable self-update.
pub fn cleanup_old_executable() {
    if let Ok(exe) = std::env::current_exe() {
        let old_path = PathBuf::from(format!("{}.old", exe.display()));
        if old_path.exists() {
            let _ = fs::remove_file(&old_path);
        }
    }
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateCheckResult {
    pub current_version: String,
    pub latest_version: Option<String>,
    pub channel: String,
    pub is_prerelease: bool,
    pub update_available: bool,
    pub can_self_update: bool,
    pub portable: bool,
    pub release_url: Option<String>,
    pub download_url: Option<String>,
    pub asset_name: Option<String>,
    pub sha256: Option<String>,
    pub release_notes: Option<String>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopUpdateStatePayload {
    pub available: bool,
    pub updating: bool,
    pub replaces_shell: bool,
    pub version: Option<String>,
    pub channel: String,
}

struct CachedUpdateCheck {
    checked_at: Instant,
    channel: UpdateChannel,
    result: UpdateCheckResult,
}

#[derive(Default)]
pub struct UpdaterState {
    cache: Mutex<Option<CachedUpdateCheck>>,
    updating: Mutex<bool>,
}

impl UpdaterState {
    pub fn invalidate_cache(&self) {
        *self.cache.lock().unwrap() = None;
    }

    pub fn desktop_update_state(&self, default_channel: UpdateChannel) -> DesktopUpdateStatePayload {
        let updating = *self.updating.lock().unwrap();
        let guard = self.cache.lock().unwrap();
        if let Some(cached) = guard.as_ref() {
            let available =
                !updating && cached.result.update_available && cached.result.can_self_update;
            DesktopUpdateStatePayload {
                available,
                updating,
                replaces_shell: available,
                version: cached.result.latest_version.clone(),
                channel: cached.channel.as_str().to_string(),
            }
        } else {
            DesktopUpdateStatePayload {
                available: false,
                updating,
                replaces_shell: false,
                version: None,
                channel: default_channel.as_str().to_string(),
            }
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct GitHubReleaseAsset {
    pub name: String,
    pub browser_download_url: String,
}

#[derive(Clone, Debug, Deserialize)]
struct GitHubReleaseResponse {
    tag_name: String,
    html_url: Option<String>,
    body: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GitHubReleaseAsset>,
}

pub fn normalize_version_tag(raw: &str) -> String {
    let trimmed = raw.trim();
    for prefix in ["tauri-v", "tauri-", "desktop-v", "desktop-", "v", "V"] {
        if let Some(rest) = trimmed.strip_prefix(prefix)
            && rest.chars().next().is_some_and(|c| c.is_ascii_digit())
        {
            return rest.to_string();
        }
    }
    trimmed.to_string()
}

#[derive(Debug, Eq, PartialEq)]
struct ParsedSemver {
    major: u64,
    minor: u64,
    patch: u64,
    prerelease: Option<String>,
}

fn parse_semver(raw: &str) -> Option<ParsedSemver> {
    let normalized = normalize_version_tag(raw);
    let without_build = normalized.split('+').next()?.trim();
    let (core, prerelease) = match without_build.split_once('-') {
        Some((c, pre)) if !pre.is_empty() => (c, Some(pre.to_string())),
        Some((c, _)) => (c, None),
        None => (without_build, None),
    };
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = match parts.next() {
        Some(p) => p.parse::<u64>().ok()?,
        None => 0,
    };
    if parts.next().is_some() {
        return None;
    }
    Some(ParsedSemver {
        major,
        minor,
        patch,
        prerelease,
    })
}

fn compare_prerelease_ident(a: &str, b: &str) -> Ordering {
    match (a.parse::<u64>(), b.parse::<u64>()) {
        (Ok(na), Ok(nb)) => na.cmp(&nb),
        (Ok(_), Err(_)) => Ordering::Less,
        (Err(_), Ok(_)) => Ordering::Greater,
        (Err(_), Err(_)) => a.cmp(b),
    }
}

fn compare_prerelease(a: &str, b: &str) -> Ordering {
    let mut it_a = a.split('.');
    let mut it_b = b.split('.');
    loop {
        match (it_a.next(), it_b.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(pa), Some(pb)) => {
                let ord = compare_prerelease_ident(pa, pb);
                if ord != Ordering::Equal {
                    return ord;
                }
            }
        }
    }
}

pub fn compare_versions(a: &str, b: &str) -> Option<Ordering> {
    let (pa, pb) = (parse_semver(a)?, parse_semver(b)?);
    let core_ord = (pa.major, pa.minor, pa.patch).cmp(&(pb.major, pb.minor, pb.patch));
    if core_ord != Ordering::Equal {
        return Some(core_ord);
    }
    Some(match (pa.prerelease.as_deref(), pb.prerelease.as_deref()) {
        (None, None) => Ordering::Equal,
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (Some(ap), Some(bp)) => compare_prerelease(ap, bp),
    })
}

pub fn is_newer_version(current: &str, candidate: &str) -> bool {
    compare_versions(candidate, current) == Some(Ordering::Greater)
}

fn is_ignored_helper_asset(lower_name: &str) -> bool {
    lower_name.starts_with("linuxdeploy")
        || lower_name.starts_with("sha256sums")
        || lower_name.ends_with(".txt")
        || lower_name.ends_with(".sig")
        || lower_name.ends_with(".sha256")
}

pub fn select_platform_asset_for_target<'a>(
    assets: &'a [GitHubReleaseAsset],
    os: &str,
    arch: &str,
    portable: bool,
) -> Option<&'a GitHubReleaseAsset> {
    let valid: Vec<&GitHubReleaseAsset> = assets
        .iter()
        .filter(|a| !is_ignored_helper_asset(&a.name.to_ascii_lowercase()))
        .collect();
    if valid.is_empty() {
        return None;
    }

    let arch_hints: &[&str] = match arch {
        "aarch64" | "arm64" => &["arm64", "aarch64"],
        "x86" | "i686" => &["x86", "i686", "win32"],
        _ => &["x64", "x86_64", "amd64"],
    };

    let matches_arch = |lower: &str| arch_hints.iter().any(|h| lower.contains(h));

    if os == "windows" {
        if portable {
            if let Some(a) = valid.iter().copied().find(|a| {
                let l = a.name.to_ascii_lowercase();
                l.ends_with(".exe") && l.contains("portable") && matches_arch(&l)
            }) {
                return Some(a);
            }
            if let Some(a) = valid.iter().copied().find(|a| {
                let l = a.name.to_ascii_lowercase();
                l.ends_with(".exe") && l.contains("portable")
            }) {
                return Some(a);
            }
        } else {
            // Prefer NSIS *-setup.exe, then *.msi (skip portable .exe first for installed mode)
            if let Some(a) = valid.iter().copied().find(|a| {
                let l = a.name.to_ascii_lowercase();
                l.ends_with(".exe") && !l.contains("portable") && matches_arch(&l)
            }) {
                return Some(a);
            }
            if let Some(a) = valid.iter().copied().find(|a| {
                let l = a.name.to_ascii_lowercase();
                l.ends_with(".msi") && matches_arch(&l)
            }) {
                return Some(a);
            }
        }
        // Generic Windows fallback
        for ext in [".exe", ".msi"] {
            if let Some(a) = valid.iter().copied().find(|a| {
                let l = a.name.to_ascii_lowercase();
                l.ends_with(ext) && matches_arch(&l)
            }) {
                return Some(a);
            }
            if let Some(a) = valid
                .iter()
                .copied()
                .find(|a| a.name.to_ascii_lowercase().ends_with(ext))
            {
                return Some(a);
            }
        }
        return None;
    }

    if os == "macos" {
        for ext in [".dmg", ".app.tar.gz", ".zip"] {
            if let Some(a) = valid.iter().copied().find(|a| {
                let l = a.name.to_ascii_lowercase();
                l.ends_with(ext) && matches_arch(&l)
            }) {
                return Some(a);
            }
            if let Some(a) = valid
                .iter()
                .copied()
                .find(|a| a.name.to_ascii_lowercase().ends_with(ext))
            {
                return Some(a);
            }
        }
        return None;
    }

    // Linux
    let exts: &[&str] = if portable {
        &[".appimage", ".deb", ".rpm", ".tar.gz"]
    } else {
        &[".appimage", ".deb", ".rpm", ".tar.gz"]
    };
    for ext in exts {
        if let Some(a) = valid.iter().copied().find(|a| {
            let l = a.name.to_ascii_lowercase();
            l.ends_with(ext) && matches_arch(&l)
        }) {
            return Some(a);
        }
        if let Some(a) = valid
            .iter()
            .copied()
            .find(|a| a.name.to_ascii_lowercase().ends_with(ext))
        {
            return Some(a);
        }
    }
    None
}

pub fn parse_sha256_for_asset(sums_text: &str, asset_name: &str) -> Option<String> {
    for line in sums_text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(hash) = parts.next() else { continue };
        let rest = trimmed[hash.len()..].trim().trim_start_matches('*');
        let file_only = rest.rsplit(['/', '\\']).next().unwrap_or(rest);
        if hash.len() == 64
            && hash.chars().all(|c| c.is_ascii_hexdigit())
            && file_only.eq_ignore_ascii_case(asset_name)
        {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

// Minimal pure-Rust SHA-256 (FIPS 180-4) for verifying release binaries without extra crates.
struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_len: u64,
}

impl Sha256 {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c,
                0x1f83d9ab, 0x5be0cd19,
            ],
            buf: [0u8; 64],
            buf_len: 0,
            total_len: 0,
        }
    }

    fn compress_block(state: &mut [u32; 8], block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(Self::K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
        state[5] = state[5].wrapping_add(f);
        state[6] = state[6].wrapping_add(g);
        state[7] = state[7].wrapping_add(h);
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                Self::compress_block(&mut self.state, &self.buf);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            let block: &[u8; 64] = data[..64].try_into().unwrap();
            Self::compress_block(&mut self.state, block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    fn finalize_hex(mut self) -> String {
        let bit_len = self.total_len.wrapping_mul(8);
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            for b in &mut self.buf[self.buf_len..64] {
                *b = 0;
            }
            Self::compress_block(&mut self.state, &self.buf);
            self.buf_len = 0;
        }
        for b in &mut self.buf[self.buf_len..56] {
            *b = 0;
        }
        self.buf[56..64].copy_from_slice(&bit_len.to_be_bytes());
        Self::compress_block(&mut self.state, &self.buf);

        let mut out = String::with_capacity(64);
        for word in self.state {
            use std::fmt::Write as _;
            let _ = write!(&mut out, "{word:08x}");
        }
        out
    }
}

fn select_best_release(
    releases: &[GitHubReleaseResponse],
    channel: UpdateChannel,
) -> Option<GitHubReleaseResponse> {
    let has_tauri_prefixed = releases
        .iter()
        .any(|r| !r.draft && r.tag_name.trim().starts_with("tauri-v"));

    let mut best: Option<GitHubReleaseResponse> = None;
    for rel in releases {
        if rel.draft {
            continue;
        }
        let tag = rel.tag_name.trim();
        if has_tauri_prefixed && !tag.starts_with("tauri-v") {
            continue;
        }
        let Some(parsed) = parse_semver(tag) else {
            continue;
        };
        let is_pre = rel.prerelease || parsed.prerelease.is_some();
        if channel == UpdateChannel::Stable && is_pre {
            continue;
        }
        let replace = match &best {
            None => true,
            Some(prev) => compare_versions(&prev.tag_name, &rel.tag_name) == Some(Ordering::Less),
        };
        if replace {
            best = Some(rel.clone());
        }
    }
    best
}

fn fetch_release_for_channel(
    current_version: &str,
    channel: UpdateChannel,
    install_mode: InstallMode,
) -> Result<UpdateCheckResult, String> {
    let repo = github_repo();
    let api_url = format!("https://api.github.com/repos/{repo}/releases?per_page=25");
    let fallback_release_url = format!("https://github.com/{repo}/releases");

    let config = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(REQUEST_TIMEOUT))
        .build();
    let agent: ureq::Agent = config.into();

    let mut resp = agent
        .get(&api_url)
        .header("User-Agent", &format!("Fluxer-Tauri/{current_version}"))
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .call()
        .map_err(|e| format!("Failed to check GitHub releases: {e}"))?;

    let status = resp.status().as_u16();
    if status == 404 {
        return Ok(UpdateCheckResult {
            current_version: current_version.to_string(),
            latest_version: None,
            channel: channel.as_str().to_string(),
            is_prerelease: false,
            update_available: false,
            can_self_update: false,
            portable: install_mode.is_portable(),
            release_url: Some(fallback_release_url),
            download_url: None,
            asset_name: None,
            sha256: None,
            release_notes: None,
        });
    }
    if status != 200 {
        return Err(format!("GitHub releases request returned HTTP {status}"));
    }

    let body = resp
        .body_mut()
        .read_to_string()
        .map_err(|e| format!("Failed reading GitHub releases response: {e}"))?;
    let releases: Vec<GitHubReleaseResponse> = serde_json::from_str(&body)
        .map_err(|e| format!("Invalid GitHub releases JSON: {e}"))?;

    let Some(release) = select_best_release(&releases, channel) else {
        return Ok(UpdateCheckResult {
            current_version: current_version.to_string(),
            latest_version: None,
            channel: channel.as_str().to_string(),
            is_prerelease: false,
            update_available: false,
            can_self_update: false,
            portable: install_mode.is_portable(),
            release_url: Some(fallback_release_url),
            download_url: None,
            asset_name: None,
            sha256: None,
            release_notes: None,
        });
    };

    let latest_version = normalize_version_tag(&release.tag_name);
    let is_prerelease =
        release.prerelease || parse_semver(&latest_version).is_some_and(|v| v.prerelease.is_some());
    let update_available = is_newer_version(current_version, &latest_version);
    let release_url = release.html_url.clone().or(Some(fallback_release_url));

    let chosen_asset = select_platform_asset_for_target(
        &release.assets,
        std::env::consts::OS,
        std::env::consts::ARCH,
        install_mode.is_portable(),
    );

    let (download_url, asset_name, can_self_update, sha256) = if update_available {
        if let Some(asset) = chosen_asset {
            let sums_asset = release
                .assets
                .iter()
                .find(|a| a.name.eq_ignore_ascii_case("SHA256SUMS.txt"));
            let sha = sums_asset.and_then(|sa| {
                let mut r = agent
                    .get(&sa.browser_download_url)
                    .header("User-Agent", &format!("Fluxer-Tauri/{current_version}"))
                    .call()
                    .ok()?;
                if r.status().as_u16() != 200 {
                    return None;
                }
                let text = r.body_mut().read_to_string().ok()?;
                parse_sha256_for_asset(&text, &asset.name)
            });
            let asset_lower = asset.name.to_ascii_lowercase();
            let self_updatable_asset = match install_mode {
                InstallMode::WindowsPortable => asset_lower.ends_with(".exe") && asset_lower.contains("portable"),
                InstallMode::WindowsInstaller => asset_lower.ends_with(".exe") || asset_lower.ends_with(".msi"),
                InstallMode::LinuxAppImage => asset_lower.ends_with(".appimage"),
                _ => false,
            };
            (
                Some(asset.browser_download_url.clone()),
                Some(asset.name.clone()),
                install_mode.can_self_update() && self_updatable_asset,
                sha,
            )
        } else {
            (release_url.clone(), None, false, None)
        }
    } else {
        (None, None, false, None)
    };

    Ok(UpdateCheckResult {
        current_version: current_version.to_string(),
        latest_version: Some(latest_version),
        channel: channel.as_str().to_string(),
        is_prerelease,
        update_available,
        can_self_update,
        portable: install_mode.is_portable(),
        release_url,
        download_url,
        asset_name,
        sha256,
        release_notes: release.body,
    })
}

fn emit_desktop_update_state(app: &AppHandle, state: &DesktopUpdateStatePayload) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.emit("fluxer://desktop-update-state", state);
    }
}

fn download_and_verify_asset(
    url: &str,
    asset_name: &str,
    expected_sha256: Option<&str>,
    current_version: &str,
) -> Result<PathBuf, String> {
    let config = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(DOWNLOAD_TIMEOUT))
        .build();
    let agent: ureq::Agent = config.into();

    let mut resp = agent
        .get(url)
        .header("User-Agent", &format!("Fluxer-Tauri/{current_version}"))
        .call()
        .map_err(|e| format!("Failed to download update: {e}"))?;

    let status = resp.status().as_u16();
    if status != 200 {
        return Err(format!("Update download returned HTTP {status}"));
    }

    let safe_name: String = asset_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let dest = std::env::temp_dir().join(format!("fluxer-update-{}-{safe_name}", std::process::id()));
    let mut file = File::create(&dest).map_err(|e| format!("Failed to create temp file: {e}"))?;

    let mut reader = resp.body_mut().as_reader();
    let mut hasher = Sha256::new();
    let mut chunk = [0u8; 64 * 1024];
    loop {
        let n = reader
            .read(&mut chunk)
            .map_err(|e| format!("Failed while reading update stream: {e}"))?;
        if n == 0 {
            break;
        }
        hasher.update(&chunk[..n]);
        file.write_all(&chunk[..n])
            .map_err(|e| format!("Failed writing update file: {e}"))?;
    }
    file.flush().map_err(|e| format!("Failed flushing update file: {e}"))?;
    drop(file);

    if let Some(expected) = expected_sha256 {
        let actual = hasher.finalize_hex();
        if !actual.eq_ignore_ascii_case(expected.trim()) {
            let _ = fs::remove_file(&dest);
            return Err(format!(
                "SHA-256 checksum mismatch (expected {expected}, got {actual})"
            ));
        }
    }

    Ok(dest)
}

fn execute_self_update(
    app: &AppHandle,
    install_mode: InstallMode,
    downloaded: &PathBuf,
    asset_name: &str,
) -> Result<(), String> {
    match install_mode {
        InstallMode::WindowsPortable => {
            let current_exe =
                std::env::current_exe().map_err(|e| format!("Cannot resolve current_exe: {e}"))?;
            let old_exe = PathBuf::from(format!("{}.old", current_exe.display()));
            let _ = fs::remove_file(&old_exe);
            fs::rename(&current_exe, &old_exe)
                .map_err(|e| format!("Failed to move running portable exe aside: {e}"))?;
            if let Err(copy_err) = fs::copy(downloaded, &current_exe) {
                // Roll back if copy fails
                let _ = fs::rename(&old_exe, &current_exe);
                return Err(format!("Failed to write new portable exe: {copy_err}"));
            }
            let _ = fs::remove_file(downloaded);
            Command::new(&current_exe)
                .spawn()
                .map_err(|e| format!("Failed to relaunch updated portable exe: {e}"))?;
            app.exit(0);
            Ok(())
        }
        InstallMode::WindowsInstaller => {
            let current_exe =
                std::env::current_exe().map_err(|e| format!("Cannot resolve current_exe: {e}"))?;
            let lower = asset_name.to_ascii_lowercase();
            if lower.ends_with(".msi") {
                Command::new("msiexec")
                    .args(["/i", &downloaded.to_string_lossy(), "/passive"])
                    .spawn()
                    .map_err(|e| format!("Failed to launch MSI installer: {e}"))?;
            } else {
                // Run NSIS silent update (/S) and relaunch Fluxer once installer exits
                let script = format!(
                    "Start-Process -FilePath '{}' -ArgumentList '/S' -Wait; Start-Process -FilePath '{}'",
                    downloaded.display().to_string().replace('\'', "''"),
                    current_exe.display().to_string().replace('\'', "''"),
                );
                Command::new("powershell")
                    .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &script])
                    .spawn()
                    .map_err(|e| format!("Failed to launch NSIS updater: {e}"))?;
            }
            app.exit(0);
            Ok(())
        }
        InstallMode::LinuxAppImage => {
            let appimage_str = std::env::var("APPIMAGE")
                .map_err(|_| "APPIMAGE environment variable is not set".to_string())?;
            let appimage_path = PathBuf::from(&appimage_str);
            let staged_path = PathBuf::from(format!("{appimage_str}.new"));
            fs::copy(downloaded, &staged_path)
                .map_err(|e| format!("Failed staging new AppImage: {e}"))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&staged_path, fs::Permissions::from_mode(0o755));
            }
            fs::rename(&staged_path, &appimage_path)
                .map_err(|e| format!("Failed replacing AppImage: {e}"))?;
            let _ = fs::remove_file(downloaded);
            Command::new(&appimage_path)
                .spawn()
                .map_err(|e| format!("Failed relaunching AppImage: {e}"))?;
            app.exit(0);
            Ok(())
        }
        _ => Err("In-app self-update is not supported for this installation mode".to_string()),
    }
}

pub fn resolve_active_channel(app: &AppHandle, saved_marker: Option<&str>) -> UpdateChannel {
    if let Some(raw) = saved_marker
        && let Some(ch) = UpdateChannel::from_raw(raw)
    {
        return ch;
    }
    let ver = app.package_info().version.to_string();
    UpdateChannel::default_for_version(&ver)
}

#[tauri::command]
pub fn get_current_version(app: AppHandle) -> String {
    app.package_info().version.to_string()
}

#[tauri::command]
pub fn get_desktop_update_state(
    app: AppHandle,
    store: State<'_, crate::AppStoreState>,
    state: State<'_, UpdaterState>,
) -> DesktopUpdateStatePayload {
    let saved = store.get_marker_value(UPDATE_CHANNEL_MARKER_KEY);
    let channel = resolve_active_channel(&app, saved.as_deref());
    state.desktop_update_state(channel)
}

#[tauri::command]
pub async fn check_for_updates(
    app: AppHandle,
    store: State<'_, crate::AppStoreState>,
    state: State<'_, UpdaterState>,
    force: Option<bool>,
    channel: Option<String>,
) -> Result<UpdateCheckResult, String> {
    let saved = store.get_marker_value(UPDATE_CHANNEL_MARKER_KEY);
    let active_channel = channel
        .as_deref()
        .and_then(UpdateChannel::from_raw)
        .unwrap_or_else(|| resolve_active_channel(&app, saved.as_deref()));

    let force_refresh = force.unwrap_or(false);
    if !force_refresh {
        let guard = state.cache.lock().unwrap();
        if let Some(cached) = guard.as_ref()
            && cached.channel == active_channel
            && cached.checked_at.elapsed() < CACHE_TTL
        {
            return Ok(cached.result.clone());
        }
    }

    let current_version = app.package_info().version.to_string();
    let install_mode = detect_install_mode();
    let result = tauri::async_runtime::spawn_blocking(move || {
        fetch_release_for_channel(&current_version, active_channel, install_mode)
    })
    .await
    .map_err(|e| e.to_string())??;

    {
        let mut guard = state.cache.lock().unwrap();
        *guard = Some(CachedUpdateCheck {
            checked_at: Instant::now(),
            channel: active_channel,
            result: result.clone(),
        });
    }

    let update_state = state.desktop_update_state(active_channel);
    emit_desktop_update_state(&app, &update_state);

    Ok(result)
}

#[tauri::command]
pub async fn apply_desktop_update(
    app: AppHandle,
    store: State<'_, crate::AppStoreState>,
    state: State<'_, UpdaterState>,
) -> Result<(), String> {
    {
        let mut updating = state.updating.lock().unwrap();
        if *updating {
            return Ok(());
        }
        *updating = true;
    }

    let saved = store.get_marker_value(UPDATE_CHANNEL_MARKER_KEY);
    let active_channel = resolve_active_channel(&app, saved.as_deref());
    emit_desktop_update_state(&app, &state.desktop_update_state(active_channel));

    let current_version = app.package_info().version.to_string();
    let install_mode = detect_install_mode();

    let outcome: Result<(), String> = async {
        let check = {
            let cached = state.cache.lock().unwrap().as_ref().map(|c| c.result.clone());
            match cached {
                Some(c) if c.update_available && c.download_url.is_some() => c,
                _ => {
                    let ver = current_version.clone();
                    tauri::async_runtime::spawn_blocking(move || {
                        fetch_release_for_channel(&ver, active_channel, install_mode)
                    })
                    .await
                    .map_err(|e| e.to_string())??
                }
            }
        };

        if !check.update_available {
            return Err("No update is currently available".to_string());
        }
        if !check.can_self_update {
            return Err("Self-update is not supported for this build".to_string());
        }
        let url = check
            .download_url
            .ok_or_else(|| "Release has no matching platform download URL".to_string())?;
        let asset_name = check
            .asset_name
            .unwrap_or_else(|| "Fluxer-update.bin".to_string());
        let expected_sha = check.sha256;
        let ver = current_version.clone();
        let name_for_dl = asset_name.clone();

        let downloaded_path = tauri::async_runtime::spawn_blocking(move || {
            download_and_verify_asset(&url, &name_for_dl, expected_sha.as_deref(), &ver)
        })
        .await
        .map_err(|e| e.to_string())??;

        execute_self_update(&app, install_mode, &downloaded_path, &asset_name)
    }
    .await;

    if outcome.is_err() {
        *state.updating.lock().unwrap() = false;
        emit_desktop_update_state(&app, &state.desktop_update_state(active_channel));
    }

    outcome
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_release_tag_prefixes() {
        assert_eq!(normalize_version_tag("v0.2.0"), "0.2.0");
        assert_eq!(normalize_version_tag("tauri-v1.2.3"), "1.2.3");
        assert_eq!(normalize_version_tag("tauri-v0.2.0-dev.4"), "0.2.0-dev.4");
        assert_eq!(normalize_version_tag("desktop-v0.1.5-rc.1"), "0.1.5-rc.1");
        assert_eq!(normalize_version_tag("0.1.0"), "0.1.0");
    }

    #[test]
    fn compares_versions_and_dev_prereleases() {
        assert!(!is_newer_version("0.1.0", "0.1.0"));
        assert!(!is_newer_version("0.1.0", "tauri-v0.1.0"));
        assert!(is_newer_version("0.1.0", "v0.1.1"));
        assert!(is_newer_version("0.1.0", "tauri-v0.2.0-dev.1"));
        assert!(is_newer_version("0.2.0-dev.1", "0.2.0-dev.2"));
        assert!(is_newer_version("0.2.0-dev.2", "0.2.0-dev.10"));
        assert!(is_newer_version("0.2.0-dev.10", "0.2.0"));
        assert!(!is_newer_version("0.2.0", "0.2.0-dev.10"));
        assert!(is_newer_version("0.2.0", "0.2.1-dev.1"));
        assert!(!is_newer_version("0.10.0", "0.2.0"));
    }

    #[test]
    fn filters_releases_by_channel() {
        let releases = vec![
            GitHubReleaseResponse {
                tag_name: "tauri-v0.1.0".into(),
                html_url: None,
                body: None,
                draft: false,
                prerelease: false,
                assets: vec![],
            },
            GitHubReleaseResponse {
                tag_name: "tauri-v0.2.0-dev.3".into(),
                html_url: None,
                body: None,
                draft: false,
                prerelease: true,
                assets: vec![],
            },
        ];
        let stable = select_best_release(&releases, UpdateChannel::Stable).unwrap();
        assert_eq!(stable.tag_name, "tauri-v0.1.0");

        let dev = select_best_release(&releases, UpdateChannel::Dev).unwrap();
        assert_eq!(dev.tag_name, "tauri-v0.2.0-dev.3");
    }

    #[test]
    fn selects_portable_and_excludes_linuxdeploy() {
        let assets = vec![
            GitHubReleaseAsset {
                name: "linuxdeploy-07333c6-x86_64.AppImage".into(),
                browser_download_url: "https://example.com/linuxdeploy".into(),
            },
            GitHubReleaseAsset {
                name: "Fluxer_0.2.0_amd64.AppImage".into(),
                browser_download_url: "https://example.com/fluxer.AppImage".into(),
            },
            GitHubReleaseAsset {
                name: "Fluxer_0.2.0_x64-setup.exe".into(),
                browser_download_url: "https://example.com/setup.exe".into(),
            },
            GitHubReleaseAsset {
                name: "Fluxer_0.2.0_windows_x64_portable.exe".into(),
                browser_download_url: "https://example.com/portable.exe".into(),
            },
            GitHubReleaseAsset {
                name: "SHA256SUMS.txt".into(),
                browser_download_url: "https://example.com/sums".into(),
            },
        ];

        let win_portable =
            select_platform_asset_for_target(&assets, "windows", "x86_64", true).unwrap();
        assert_eq!(win_portable.name, "Fluxer_0.2.0_windows_x64_portable.exe");

        let win_installer =
            select_platform_asset_for_target(&assets, "windows", "x86_64", false).unwrap();
        assert_eq!(win_installer.name, "Fluxer_0.2.0_x64-setup.exe");

        let linux_appimage =
            select_platform_asset_for_target(&assets, "linux", "x86_64", true).unwrap();
        assert_eq!(linux_appimage.name, "Fluxer_0.2.0_amd64.AppImage");
    }

    #[test]
    fn verifies_sha256_and_parses_sums() {
        let mut empty = Sha256::new();
        empty.update(b"");
        assert_eq!(
            empty.finalize_hex(),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );

        let mut abc = Sha256::new();
        abc.update(b"abc");
        assert_eq!(
            abc.finalize_hex(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );

        let sums = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad  Fluxer_0.2.0_windows_x64_portable.exe\n";
        assert_eq!(
            parse_sha256_for_asset(sums, "Fluxer_0.2.0_windows_x64_portable.exe").as_deref(),
            Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        );
    }
}
