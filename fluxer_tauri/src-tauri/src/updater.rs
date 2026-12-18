use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tauri::State;

const DEFAULT_GITHUB_REPO: &str = "ToliBam/Fluxer";
const CACHE_TTL: Duration = Duration::from_secs(5 * 60);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

fn github_repo() -> &'static str {
    option_env!("FLUXER_GITHUB_REPO").unwrap_or(DEFAULT_GITHUB_REPO)
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateCheckResult {
    pub current_version: String,
    pub latest_version: Option<String>,
    pub update_available: bool,
    pub release_url: Option<String>,
    pub download_url: Option<String>,
}

struct CachedUpdateCheck {
    checked_at: Instant,
    result: UpdateCheckResult,
}

#[derive(Default)]
pub struct UpdaterState {
    cache: Mutex<Option<CachedUpdateCheck>>,
}

#[derive(Deserialize)]
struct GitHubReleaseAsset {
    name: String,
    browser_download_url: String,
}

#[derive(Deserialize)]
struct GitHubReleaseResponse {
    tag_name: String,
    html_url: Option<String>,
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

pub fn is_newer_version(current: &str, candidate: &str) -> bool {
    let (Some(curr), Some(cand)) = (parse_semver(current), parse_semver(candidate)) else {
        return false;
    };
    let core_ord = (cand.major, cand.minor, cand.patch).cmp(&(curr.major, curr.minor, curr.patch));
    if core_ord != Ordering::Equal {
        return core_ord == Ordering::Greater;
    }
    match (curr.prerelease.as_deref(), cand.prerelease.as_deref()) {
        (None, None) => false,
        (Some(_), None) => true,
        (None, Some(_)) => false,
        (Some(curr_pre), Some(cand_pre)) => compare_prerelease(cand_pre, curr_pre) == Ordering::Greater,
    }
}

fn select_platform_asset_url(assets: &[GitHubReleaseAsset]) -> Option<String> {
    if assets.is_empty() {
        return None;
    }
    let arch_hints: &[&str] = if cfg!(target_arch = "aarch64") {
        &["arm64", "aarch64"]
    } else if cfg!(target_arch = "x86") {
        &["x86", "i686", "win32"]
    } else {
        &["x64", "x86_64", "amd64"]
    };

    let extensions: &[&str] = if cfg!(target_os = "windows") {
        &[".exe", ".msi"]
    } else if cfg!(target_os = "macos") {
        &[".dmg", ".app.tar.gz", ".zip"]
    } else {
        &[".appimage", ".deb", ".rpm", ".tar.gz"]
    };

    for ext in extensions {
        if let Some(asset) = assets.iter().find(|a| {
            let lower = a.name.to_ascii_lowercase();
            lower.ends_with(ext) && arch_hints.iter().any(|h| lower.contains(h))
        }) {
            return Some(asset.browser_download_url.clone());
        }
        if let Some(asset) = assets
            .iter()
            .find(|a| a.name.to_ascii_lowercase().ends_with(ext))
        {
            return Some(asset.browser_download_url.clone());
        }
    }
    None
}

fn fetch_latest_release(current_version: &str) -> Result<UpdateCheckResult, String> {
    let repo = github_repo();
    let api_url = format!("https://api.github.com/repos/{repo}/releases/latest");
    let fallback_release_url = format!("https://github.com/{repo}/releases/latest");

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
            update_available: false,
            release_url: Some(fallback_release_url),
            download_url: None,
        });
    }
    if status != 200 {
        return Err(format!("GitHub releases request returned HTTP {status}"));
    }

    let body = resp
        .body_mut()
        .read_to_string()
        .map_err(|e| format!("Failed reading GitHub releases response: {e}"))?;
    let release: GitHubReleaseResponse = serde_json::from_str(&body)
        .map_err(|e| format!("Invalid GitHub releases JSON: {e}"))?;

    let latest_version = normalize_version_tag(&release.tag_name);
    let update_available = is_newer_version(current_version, &latest_version);
    let release_url = release.html_url.or(Some(fallback_release_url));
    let download_url = if update_available {
        select_platform_asset_url(&release.assets).or_else(|| release_url.clone())
    } else {
        None
    };

    Ok(UpdateCheckResult {
        current_version: current_version.to_string(),
        latest_version: Some(latest_version),
        update_available,
        release_url,
        download_url,
    })
}

#[tauri::command]
pub fn get_current_version(app: tauri::AppHandle) -> String {
    app.package_info().version.to_string()
}

#[tauri::command]
pub async fn check_for_updates(
    app: tauri::AppHandle,
    state: State<'_, UpdaterState>,
    force: Option<bool>,
) -> Result<UpdateCheckResult, String> {
    let force_refresh = force.unwrap_or(false);
    if !force_refresh {
        let guard = state.cache.lock().unwrap();
        if let Some(cached) = guard.as_ref()
            && cached.checked_at.elapsed() < CACHE_TTL
        {
            return Ok(cached.result.clone());
        }
    }

    let current_version = app.package_info().version.to_string();
    let result = tauri::async_runtime::spawn_blocking(move || fetch_latest_release(&current_version))
        .await
        .map_err(|e| e.to_string())??;

    let mut guard = state.cache.lock().unwrap();
    *guard = Some(CachedUpdateCheck {
        checked_at: Instant::now(),
        result: result.clone(),
    });
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_release_tag_prefixes() {
        assert_eq!(normalize_version_tag("v0.2.0"), "0.2.0");
        assert_eq!(normalize_version_tag("tauri-v1.2.3"), "1.2.3");
        assert_eq!(normalize_version_tag("desktop-v0.1.5-rc.1"), "0.1.5-rc.1");
        assert_eq!(normalize_version_tag("0.1.0"), "0.1.0");
    }

    #[test]
    fn compares_versions_numerically() {
        assert!(!is_newer_version("0.1.0", "0.1.0"));
        assert!(!is_newer_version("0.1.0", "v0.1.0"));
        assert!(!is_newer_version("0.1.0", "tauri-v0.1.0"));
        assert!(is_newer_version("0.1.0", "v0.1.1"));
        assert!(is_newer_version("0.1.0", "tauri-v0.2.0"));
        assert!(!is_newer_version("0.10.0", "0.2.0"));
        assert!(is_newer_version("0.2.0-rc.1", "0.2.0"));
        assert!(!is_newer_version("0.2.0", "0.2.0-rc.1"));
        assert!(is_newer_version("0.2.0-beta.2", "0.2.0-beta.10"));
    }
}
