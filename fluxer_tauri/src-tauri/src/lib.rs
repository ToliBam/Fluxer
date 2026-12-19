mod native_audio;
mod screen_capture;
mod updater;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;
use tauri::{
    Emitter, Manager, State, UserAttentionType, WebviewWindowBuilder, WebviewUrl,
    menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem, Submenu},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
};
use tauri_plugin_opener::OpenerExt;

const BRIDGE_INIT_SCRIPT: &str = include_str!("../../dist/bridge.js");

#[derive(Default, Serialize, Deserialize)]
struct PersistedStoreData {
    known_instances: Vec<Value>,
    accounts: Vec<Value>,
    storage: HashMap<String, HashMap<String, StorageEntry>>,
    markers: HashMap<String, String>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StorageEntry {
    key: String,
    value: String,
    updated_at: u64,
}

pub(crate) struct AppStoreState {
    path: PathBuf,
    data: Mutex<PersistedStoreData>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct DesktopHandoffInstance {
    api_endpoint: String,
    api_version: u32,
    web_app_endpoint: String,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct DesktopHandoffSession {
    instance: DesktopHandoffInstance,
    code: String,
    expires_at: String,
    return_method: String,
}

struct StoredHandoffSession {
    instance: DesktopHandoffInstance,
    poll_secret: Option<String>,
}

#[derive(Default)]
struct HandoffState {
    sessions: Mutex<HashMap<String, StoredHandoffSession>>,
}

fn origin_from_url(raw: &str) -> Result<String, String> {
    let parsed = tauri::Url::parse(raw).map_err(|e| format!("Invalid URL {raw}: {e}"))?;
    let host = parsed.host_str().ok_or_else(|| "URL missing host".to_string())?;
    let mut origin = format!("{}://{}", parsed.scheme(), host);
    if let Some(port) = parsed.port() {
        origin.push_str(&format!(":{port}"));
    }
    Ok(origin)
}

#[tauri::command]
async fn handoff_initiate(
    state: State<'_, HandoffState>,
    instance: DesktopHandoffInstance,
) -> Result<DesktopHandoffSession, String> {
    let api_base = instance.api_endpoint.trim_end_matches('/').to_string();
    let url = format!("{api_base}/v{}/auth/handoff/initiate", instance.api_version);
    let origin = origin_from_url(&instance.web_app_endpoint)?;

    let body_json: Value = tauri::async_runtime::spawn_blocking(move || -> Result<Value, String> {
        let mut resp = ureq::post(&url)
            .header("Origin", &origin)
            .header("Accept", "application/json")
            .header("Content-Type", "application/json")
            .send("{}")
            .map_err(|e| format!("Handoff initiate request failed: {e}"))?;
        let text = resp
            .body_mut()
            .read_to_string()
            .map_err(|e| format!("Failed reading handoff initiate body: {e}"))?;
        serde_json::from_str::<Value>(&text)
            .map_err(|e| format!("Invalid handoff initiate JSON: {e}"))
    })
    .await
    .map_err(|e| e.to_string())??;

    let code = body_json
        .get("code")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "Missing handoff code".to_string())?
        .to_string();
    let expires_at = body_json
        .get("expires_at")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "Missing expires_at".to_string())?
        .to_string();
    let poll_secret = body_json
        .get("poll_secret")
        .and_then(|v| v.as_str())
        .map(str::to_owned);
    let return_method = body_json
        .get("return_method")
        .and_then(|v| v.as_str())
        .unwrap_or("code")
        .to_string();

    state.sessions.lock().unwrap().insert(
        code.clone(),
        StoredHandoffSession {
            instance: instance.clone(),
            poll_secret,
        },
    );

    Ok(DesktopHandoffSession {
        instance,
        code,
        expires_at,
        return_method,
    })
}

#[tauri::command]
async fn handoff_status(state: State<'_, HandoffState>, code: String) -> Result<Value, String> {
    let session = {
        let guard = state.sessions.lock().unwrap();
        guard
            .get(&code)
            .map(|s| (s.instance.clone(), s.poll_secret.clone()))
            .ok_or_else(|| "Unknown handoff session".to_string())?
    };
    let (instance, poll_secret) = session;
    let api_base = instance.api_endpoint.trim_end_matches('/').to_string();
    let url = format!("{api_base}/v{}/auth/handoff/{code}/status", instance.api_version);
    let origin = origin_from_url(&instance.web_app_endpoint)?;

    let payload: Value = tauri::async_runtime::spawn_blocking(move || -> Result<Value, String> {
        let mut resp = if let Some(secret) = poll_secret {
            let body = serde_json::to_string(&serde_json::json!({ "poll_secret": secret }))
                .map_err(|e| e.to_string())?;
            ureq::post(&url)
                .header("Origin", &origin)
                .header("Accept", "application/json")
                .header("Content-Type", "application/json")
                .send(body)
                .map_err(|e| format!("Handoff status request failed: {e}"))?
        } else {
            ureq::get(&url)
                .header("Accept", "application/json")
                .call()
                .map_err(|e| format!("Handoff status request failed: {e}"))?
        };
        let text = resp
            .body_mut()
            .read_to_string()
            .map_err(|e| format!("Failed reading handoff status body: {e}"))?;
        serde_json::from_str::<Value>(&text)
            .map_err(|e| format!("Invalid handoff status JSON: {e}"))
    })
    .await
    .map_err(|e| e.to_string())??;

    let status = payload
        .get("status")
        .and_then(|v| v.as_str())
        .unwrap_or("pending");

    if status == "expired" || status == "denied" {
        state.sessions.lock().unwrap().remove(&code);
        return Ok(serde_json::json!({ "status": status }));
    }
    if status != "completed" {
        return Ok(serde_json::json!({ "status": "pending" }));
    }

    state.sessions.lock().unwrap().remove(&code);
    let token = payload
        .get("token")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "Missing token in completed handoff".to_string())?;
    let user_id = payload
        .get("user_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "Missing user_id in completed handoff".to_string())?;
    let user = payload.get("user").cloned().unwrap_or(Value::Null);

    Ok(serde_json::json!({
        "status": "completed",
        "token": token,
        "userId": user_id,
        "user": user,
    }))
}

impl AppStoreState {
    fn load(path: PathBuf) -> Self {
        let data = fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        Self {
            path,
            data: Mutex::new(data),
        }
    }

    fn save_locked(&self, data: &PersistedStoreData) {
        if let Some(parent) = self.path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string(data) {
            let _ = fs::write(&self.path, json);
        }
    }

    pub(crate) fn get_marker_value(&self, key: &str) -> Option<String> {
        self.data.lock().unwrap().markers.get(key).cloned()
    }

    pub(crate) fn set_marker_value(&self, key: String, value: String) {
        let mut data = self.data.lock().unwrap();
        data.markers.insert(key, value);
        self.save_locked(&data);
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[tauri::command]
fn store_known_instances_get_all(state: State<'_, AppStoreState>) -> Vec<Value> {
    state.data.lock().unwrap().known_instances.clone()
}

#[tauri::command]
fn store_known_instances_upsert(state: State<'_, AppStoreState>, instance: Value) {
    let mut data = state.data.lock().unwrap();
    let key = instance.get("instanceKey").and_then(|v| v.as_str()).map(str::to_owned);
    if let Some(k) = key {
        data.known_instances
            .retain(|x| x.get("instanceKey").and_then(|v| v.as_str()) != Some(k.as_str()));
    }
    data.known_instances.push(instance);
    state.save_locked(&data);
}

#[tauri::command]
fn store_known_instances_delete(state: State<'_, AppStoreState>, instance_key: String) {
    let mut data = state.data.lock().unwrap();
    data.known_instances
        .retain(|x| x.get("instanceKey").and_then(|v| v.as_str()) != Some(instance_key.as_str()));
    state.save_locked(&data);
}

#[tauri::command]
fn store_accounts_get_all(state: State<'_, AppStoreState>) -> Vec<Value> {
    state.data.lock().unwrap().accounts.clone()
}

#[tauri::command]
fn store_accounts_get(state: State<'_, AppStoreState>, storage_key: String) -> Option<Value> {
    state
        .data
        .lock()
        .unwrap()
        .accounts
        .iter()
        .find(|x| x.get("storageKey").and_then(|v| v.as_str()) == Some(storage_key.as_str()))
        .cloned()
}

#[tauri::command]
fn store_accounts_upsert(state: State<'_, AppStoreState>, account: Value) {
    let mut data = state.data.lock().unwrap();
    if let Some(k) = account.get("storageKey").and_then(|v| v.as_str()).map(str::to_owned) {
        data.accounts
            .retain(|x| x.get("storageKey").and_then(|v| v.as_str()) != Some(k.as_str()));
    }
    data.accounts.push(account);
    state.save_locked(&data);
}

#[tauri::command]
fn store_accounts_delete(state: State<'_, AppStoreState>, storage_key: String) {
    let mut data = state.data.lock().unwrap();
    data.accounts
        .retain(|x| x.get("storageKey").and_then(|v| v.as_str()) != Some(storage_key.as_str()));
    state.save_locked(&data);
}

#[tauri::command]
fn store_storage_load(state: State<'_, AppStoreState>, scope: String) -> Vec<StorageEntry> {
    let data = state.data.lock().unwrap();
    data.storage
        .get(&scope)
        .map(|m| m.values().cloned().collect())
        .unwrap_or_default()
}

#[tauri::command]
fn store_storage_get(state: State<'_, AppStoreState>, scope: String, key: String) -> Option<StorageEntry> {
    let data = state.data.lock().unwrap();
    data.storage.get(&scope).and_then(|m| m.get(&key)).cloned()
}

#[tauri::command]
fn store_storage_set(state: State<'_, AppStoreState>, scope: String, key: String, value: String) {
    let mut data = state.data.lock().unwrap();
    let entry = StorageEntry {
        key: key.clone(),
        value,
        updated_at: now_ms(),
    };
    data.storage.entry(scope).or_default().insert(key, entry);
    state.save_locked(&data);
}

#[tauri::command]
fn store_storage_delete(state: State<'_, AppStoreState>, scope: String, key: String) {
    let mut data = state.data.lock().unwrap();
    if let Some(m) = data.storage.get_mut(&scope) {
        m.remove(&key);
    }
    state.save_locked(&data);
}

#[tauri::command]
fn store_storage_clear_scope(state: State<'_, AppStoreState>, scope: String) {
    let mut data = state.data.lock().unwrap();
    data.storage.remove(&scope);
    state.save_locked(&data);
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StorageWriteInput {
    scope: String,
    key: String,
    value: String,
    if_absent: Option<bool>,
}

#[tauri::command]
fn store_storage_set_many(state: State<'_, AppStoreState>, writes: Vec<StorageWriteInput>) {
    let mut data = state.data.lock().unwrap();
    let ts = now_ms();
    for w in writes {
        let scope_map = data.storage.entry(w.scope).or_default();
        if w.if_absent.unwrap_or(false) && scope_map.contains_key(&w.key) {
            continue;
        }
        scope_map.insert(
            w.key.clone(),
            StorageEntry {
                key: w.key,
                value: w.value,
                updated_at: ts,
            },
        );
    }
    state.save_locked(&data);
}

#[tauri::command]
fn store_storage_get_marker(state: State<'_, AppStoreState>, key: String) -> Option<String> {
    state.data.lock().unwrap().markers.get(&key).cloned()
}

#[tauri::command]
fn store_storage_set_marker(state: State<'_, AppStoreState>, key: String, value: String) {
    let mut data = state.data.lock().unwrap();
    data.markers.insert(key, value);
    state.save_locked(&data);
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ChromiumRuntimeInfo {
    enable_features: Vec<String>,
    disable_features: Vec<String>,
    switches: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DesktopInfo {
    version: String,
    channel: &'static str,
    arch: &'static str,
    hardware_arch: &'static str,
    running_under_rosetta: bool,
    os: &'static str,
    os_version: &'static str,
    electron_version: &'static str,
    chrome_version: &'static str,
    node_version: &'static str,
    wayland_session: bool,
    portable: bool,
    flatpak: bool,
    flatpak_app_id: Option<&'static str>,
    shell_updates: &'static str,
    chromium_runtime: ChromiumRuntimeInfo,
    platform: &'static str,
    app_version: String,
    build_channel: &'static str,
    runtime: &'static str,
}

fn normalized_arch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        "x86" => "x86",
        other => other,
    }
}

#[tauri::command]
fn get_desktop_info(app: tauri::AppHandle, store: State<'_, AppStoreState>) -> DesktopInfo {
    let version = app.package_info().version.to_string();
    let platform = if cfg!(target_os = "windows") {
        "win32"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    };
    let arch = normalized_arch();
    let wayland_session = cfg!(target_os = "linux") && std::env::var_os("WAYLAND_DISPLAY").is_some();
    let install_mode = updater::detect_install_mode();
    let saved_channel = store.get_marker_value(updater::UPDATE_CHANNEL_MARKER_KEY);
    let active_channel = updater::resolve_active_channel(&app, saved_channel.as_deref());

    DesktopInfo {
        version: version.clone(),
        channel: active_channel.as_str(),
        arch,
        hardware_arch: arch,
        running_under_rosetta: false,
        os: platform,
        os_version: "",
        electron_version: "",
        chrome_version: "",
        node_version: "",
        wayland_session,
        portable: install_mode.is_portable(),
        flatpak: false,
        flatpak_app_id: None,
        shell_updates: if install_mode.can_self_update() {
            "app"
        } else {
            "download"
        },
        chromium_runtime: ChromiumRuntimeInfo {
            enable_features: Vec::new(),
            disable_features: Vec::new(),
            switches: Vec::new(),
        },
        platform,
        app_version: version,
        build_channel: active_channel.as_str(),
        runtime: "tauri",
    }
}

#[tauri::command]
fn get_update_channel(app: tauri::AppHandle, store: State<'_, AppStoreState>) -> String {
    let saved = store.get_marker_value(updater::UPDATE_CHANNEL_MARKER_KEY);
    updater::resolve_active_channel(&app, saved.as_deref())
        .as_str()
        .to_string()
}

#[tauri::command]
fn set_update_channel(
    app: tauri::AppHandle,
    store: State<'_, AppStoreState>,
    updater_state: State<'_, updater::UpdaterState>,
    channel: String,
) -> Result<String, String> {
    let parsed = updater::UpdateChannel::from_raw(&channel)
        .ok_or_else(|| format!("Invalid update channel: {channel} (expected 'stable' or 'dev')"))?;
    store.set_marker_value(
        updater::UPDATE_CHANNEL_MARKER_KEY.to_string(),
        parsed.as_str().to_string(),
    );
    updater_state.invalidate_cache();
    refresh_tray_menu(&app);
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.emit("fluxer://updater-channel-changed", parsed.as_str());
    }
    Ok(parsed.as_str().to_string())
}

#[tauri::command]
fn window_minimize(window: tauri::WebviewWindow) {
    let _ = window.minimize();
}

#[tauri::command]
fn window_maximize(window: tauri::WebviewWindow) {
    if window.is_maximized().unwrap_or(false) {
        let _ = window.unmaximize();
    } else {
        let _ = window.maximize();
    }
}

#[tauri::command]
fn window_close(window: tauri::WebviewWindow) {
    let _ = window.hide();
    set_webview_memory_low(&window, true, Some(false));
    let _ = window.emit("fluxer://window-shown-change", false);
}

#[tauri::command]
fn window_is_maximized(window: tauri::WebviewWindow) -> bool {
    window.is_maximized().unwrap_or(false)
}

#[tauri::command]
fn window_is_shown(window: tauri::WebviewWindow) -> bool {
    window.is_visible().unwrap_or(true)
}

#[tauri::command]
fn set_zoom_factor(window: tauri::WebviewWindow, factor: f64) {
    let clamped = factor.clamp(0.5, 3.0);
    let _ = window.set_zoom(clamped);
}

#[tauri::command]
fn flash_frame(window: tauri::WebviewWindow, persistent: Option<bool>) {
    let kind = if persistent.unwrap_or(false) {
        UserAttentionType::Critical
    } else {
        UserAttentionType::Informational
    };
    let _ = window.request_user_attention(Some(kind));
}

#[tauri::command]
fn stop_flash_frame(window: tauri::WebviewWindow) {
    let _ = window.request_user_attention(None);
}

#[tauri::command]
fn open_external(app: tauri::AppHandle, url: String) -> Result<(), String> {
    if url.starts_with("https://") || url.starts_with("http://") || url.starts_with("mailto:") {
        app.opener()
            .open_url(url, None::<&str>)
            .map_err(|e| e.to_string())
    } else {
        Err("Unsupported URL scheme".to_string())
    }
}

#[tauri::command]
fn desktop_app_relaunch(app: tauri::AppHandle) {
    app.restart();
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProxyHttpRequest {
    url: String,
    method: String,
    headers: HashMap<String, String>,
    body: Option<String>,
    timeout_ms: Option<u64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ProxyHttpResponse {
    status: u16,
    headers: HashMap<String, String>,
    body: String,
}

#[derive(Default)]
struct ProxyHostFallbacks {
    overrides: Mutex<HashMap<String, String>>,
}

fn migrated_fallback_host(host: &str) -> Option<&'static str> {
    if host.eq_ignore_ascii_case("web.fluxer.app") {
        Some("fluxer.com")
    } else if host.eq_ignore_ascii_case("web.canary.fluxer.app") {
        Some("canary.fluxer.com")
    } else {
        None
    }
}

fn rewrite_url_host(raw: &str, new_host: &str) -> Option<String> {
    let mut parsed = tauri::Url::parse(raw).ok()?;
    parsed.set_host(Some(new_host)).ok()?;
    Some(parsed.to_string())
}

fn execute_proxy_http_once(
    url: &str,
    method: &str,
    headers: &HashMap<String, String>,
    body: Option<&str>,
    timeout_ms: Option<u64>,
) -> Result<ProxyHttpResponse, String> {
    let origin = origin_from_url(url)?;
    let global_timeout = std::time::Duration::from_millis(timeout_ms.unwrap_or(20_000).clamp(1_000, 120_000));
    let connect_timeout = std::time::Duration::from_secs(5).min(global_timeout);

    let config = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_connect(Some(connect_timeout))
        .timeout_global(Some(global_timeout))
        .build();
    let agent: ureq::Agent = config.into();

    let mut has_origin = false;
    let mut extra_headers: Vec<(String, String)> = Vec::new();
    for (k, v) in headers {
        if k.eq_ignore_ascii_case("origin") {
            has_origin = true;
            extra_headers.push((k.clone(), origin.clone()));
        } else if !k.eq_ignore_ascii_case("host") && !k.eq_ignore_ascii_case("content-length") {
            extra_headers.push((k.clone(), v.clone()));
        }
    }
    if !has_origin && method != "GET" && method != "HEAD" {
        extra_headers.push(("Origin".to_string(), origin));
    }

    let mut resp = match method {
        "GET" | "DELETE" | "HEAD" => {
            let mut builder = match method {
                "GET" => agent.get(url),
                "DELETE" => agent.delete(url),
                _ => agent.head(url),
            };
            for (k, v) in &extra_headers {
                builder = builder.header(k, v);
            }
            builder
                .call()
                .map_err(|e| format!("HTTP proxy request failed: {e}"))?
        }
        "POST" | "PUT" | "PATCH" => {
            let mut builder = match method {
                "POST" => agent.post(url),
                "PUT" => agent.put(url),
                _ => agent.patch(url),
            };
            for (k, v) in &extra_headers {
                builder = builder.header(k, v);
            }
            builder
                .send(body.unwrap_or_default())
                .map_err(|e| format!("HTTP proxy request failed: {e}"))?
        }
        _ => return Err(format!("Unsupported HTTP method: {method}")),
    };

    let status = resp.status().as_u16();
    let mut resp_headers = HashMap::new();
    for (name, value) in resp.headers().iter() {
        if let Ok(v) = value.to_str() {
            resp_headers.insert(name.as_str().to_lowercase(), v.to_string());
        }
    }
    let resp_body = if status == 204 || status == 205 || status == 304 || method == "HEAD" {
        String::new()
    } else {
        resp.body_mut()
            .with_config()
            .limit(32 * 1024 * 1024)
            .read_to_string()
            .map_err(|e| format!("Failed reading HTTP proxy response body: {e}"))?
    };

    Ok(ProxyHttpResponse {
        status,
        headers: resp_headers,
        body: resp_body,
    })
}

#[tauri::command]
async fn proxy_http(
    state: State<'_, ProxyHostFallbacks>,
    req: ProxyHttpRequest,
) -> Result<ProxyHttpResponse, String> {
    let parsed_host = tauri::Url::parse(&req.url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_ascii_lowercase));

    let cached_fallback = parsed_host
        .as_deref()
        .and_then(|h| state.overrides.lock().unwrap().get(h).cloned());

    let effective_url = match (&parsed_host, &cached_fallback) {
        (Some(_), Some(target_host)) => rewrite_url_host(&req.url, target_host).unwrap_or_else(|| req.url.clone()),
        _ => req.url.clone(),
    };

    let method = req.method.to_uppercase();
    let headers = req.headers;
    let body = req.body;
    let timeout_ms = req.timeout_ms;

    let first_url = effective_url.clone();
    let first_method = method.clone();
    let first_headers = headers.clone();
    let first_body = body.clone();

    let first_res = tauri::async_runtime::spawn_blocking(move || {
        execute_proxy_http_once(
            &first_url,
            &first_method,
            &first_headers,
            first_body.as_deref(),
            timeout_ms,
        )
    })
    .await
    .map_err(|e| e.to_string())?;

    if first_res.is_ok() {
        return first_res;
    }

    if cached_fallback.is_none()
        && let Some(ref host) = parsed_host
        && let Some(fallback_host) = migrated_fallback_host(host)
        && let Some(fallback_url) = rewrite_url_host(&req.url, fallback_host)
    {
        let fb_url = fallback_url.clone();
        let fb_res = tauri::async_runtime::spawn_blocking(move || {
            execute_proxy_http_once(&fb_url, &method, &headers, body.as_deref(), timeout_ms)
        })
        .await
        .map_err(|e| e.to_string())?;

        if fb_res.is_ok() {
            state
                .overrides
                .lock()
                .unwrap()
                .insert(host.clone(), fallback_host.to_string());
        }
        return fb_res;
    }

    first_res
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DesktopSource {
    id: String,
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    thumbnail_data_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    native_width: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    native_height: Option<i32>,
}

#[cfg(target_os = "windows")]
fn encode_bgra_to_png_data_url(width: u32, height: u32, bgra: &[u8]) -> Option<String> {
    use base64::Engine as _;
    let mut rgba = Vec::with_capacity(bgra.len());
    for chunk in bgra.chunks_exact(4) {
        rgba.push(chunk[2]);
        rgba.push(chunk[1]);
        rgba.push(chunk[0]);
        rgba.push(255);
    }
    let mut png_buf = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut png_buf, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().ok()?;
        writer.write_image_data(&rgba).ok()?;
    }
    let b64 = base64::engine::general_purpose::STANDARD.encode(&png_buf);
    Some(format!("data:image/png;base64,{b64}"))
}

#[cfg(target_os = "windows")]
fn capture_screen_thumbnail(x: i32, y: i32, src_w: i32, src_h: i32) -> Option<String> {
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC,
        DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits, HALFTONE, ReleaseDC, SRCCOPY,
        SelectObject, SetStretchBltMode, StretchBlt,
    };

    if src_w <= 0 || src_h <= 0 {
        return None;
    }
    let dst_w = 480i32;
    let dst_h = ((src_h as f64 / src_w as f64) * dst_w as f64).round().max(1.0) as i32;

    unsafe {
        let screen_dc = GetDC(None);
        if screen_dc.is_invalid() {
            return None;
        }
        let mem_dc = CreateCompatibleDC(Some(screen_dc));
        let bmp = CreateCompatibleBitmap(screen_dc, dst_w, dst_h);
        let old = SelectObject(mem_dc, bmp.into());
        let _ = SetStretchBltMode(mem_dc, HALFTONE);
        let ok = StretchBlt(
            mem_dc,
            0,
            0,
            dst_w,
            dst_h,
            Some(screen_dc),
            x,
            y,
            src_w,
            src_h,
            SRCCOPY,
        )
        .as_bool();

        let result = if ok {
            let mut bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: dst_w,
                    biHeight: -dst_h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut buf = vec![0u8; (dst_w * dst_h * 4) as usize];
            let lines = GetDIBits(
                mem_dc,
                bmp,
                0,
                dst_h as u32,
                Some(buf.as_mut_ptr() as *mut _),
                &mut bmi,
                DIB_RGB_COLORS,
            );
            if lines > 0 {
                encode_bgra_to_png_data_url(dst_w as u32, dst_h as u32, &buf)
            } else {
                None
            }
        } else {
            let _ = BitBlt(mem_dc, 0, 0, 1, 1, Some(screen_dc), 0, 0, SRCCOPY);
            None
        };

        SelectObject(mem_dc, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem_dc);
        ReleaseDC(None, screen_dc);
        result
    }
}

#[cfg(target_os = "windows")]
fn capture_window_thumbnail(hwnd: windows::Win32::Foundation::HWND) -> Option<String> {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleBitmap, CreateCompatibleDC,
        DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits, HALFTONE, ReleaseDC, SRCCOPY,
        SelectObject, SetStretchBltMode, StretchBlt,
    };
    use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
    use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;

    let mut rect = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut rect).is_err() } {
        return None;
    }
    let src_w = rect.right - rect.left;
    let src_h = rect.bottom - rect.top;
    if src_w <= 50 || src_h <= 50 {
        return None;
    }
    let dst_w = 480i32;
    let dst_h = ((src_h as f64 / src_w as f64) * dst_w as f64).round().max(1.0) as i32;

    unsafe {
        let screen_dc = GetDC(None);
        if screen_dc.is_invalid() {
            return None;
        }
        let src_dc = CreateCompatibleDC(Some(screen_dc));
        let src_bmp = CreateCompatibleBitmap(screen_dc, src_w, src_h);
        let old_src = SelectObject(src_dc, src_bmp.into());

        // PW_RENDERFULLCONTENT = 2 captures DWM/hardware-accelerated windows cleanly
        let printed = PrintWindow(hwnd, src_dc, PRINT_WINDOW_FLAGS(2)).as_bool()
            || PrintWindow(hwnd, src_dc, PRINT_WINDOW_FLAGS(0)).as_bool();

        let result = if printed {
            let dst_dc = CreateCompatibleDC(Some(screen_dc));
            let dst_bmp = CreateCompatibleBitmap(screen_dc, dst_w, dst_h);
            let old_dst = SelectObject(dst_dc, dst_bmp.into());
            let _ = SetStretchBltMode(dst_dc, HALFTONE);
            let stretched = StretchBlt(
                dst_dc,
                0,
                0,
                dst_w,
                dst_h,
                Some(src_dc),
                0,
                0,
                src_w,
                src_h,
                SRCCOPY,
            )
            .as_bool();

            let out = if stretched {
                let mut bmi = BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: dst_w,
                        biHeight: -dst_h,
                        biPlanes: 1,
                        biBitCount: 32,
                        biCompression: BI_RGB.0,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                let mut buf = vec![0u8; (dst_w * dst_h * 4) as usize];
                let lines = GetDIBits(
                    dst_dc,
                    dst_bmp,
                    0,
                    dst_h as u32,
                    Some(buf.as_mut_ptr() as *mut _),
                    &mut bmi,
                    DIB_RGB_COLORS,
                );
                if lines > 0 {
                    encode_bgra_to_png_data_url(dst_w as u32, dst_h as u32, &buf)
                } else {
                    None
                }
            } else {
                None
            };

            SelectObject(dst_dc, old_dst);
            let _ = DeleteObject(dst_bmp.into());
            let _ = DeleteDC(dst_dc);
            out
        } else {
            None
        };

        SelectObject(src_dc, old_src);
        let _ = DeleteObject(src_bmp.into());
        let _ = DeleteDC(src_dc);
        ReleaseDC(None, screen_dc);
        result
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GetDesktopSourcesOptions {
    list_only: Option<bool>,
}

#[tauri::command]
fn get_desktop_sources(
    types: Vec<String>,
    options: Option<GetDesktopSourcesOptions>,
) -> Vec<DesktopSource> {
    let want_screen = types.iter().any(|t| t == "screen");
    let want_window = types.iter().any(|t| t == "window");
    let list_only = options.and_then(|o| o.list_only).unwrap_or(false);
    let mut sources = Vec::new();

    #[cfg(target_os = "windows")]
    {
        use windows::Win32::Foundation::{HWND, LPARAM, RECT};
        use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
        use windows::Win32::Graphics::Gdi::{
            EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO,
        };
        use windows::Win32::UI::WindowsAndMessaging::{
            EnumWindows, GWL_EXSTYLE, GW_OWNER, GetWindow, GetWindowLongW, GetWindowRect,
            GetWindowTextLengthW, GetWindowTextW, IsIconic, IsWindowVisible, WS_EX_TOOLWINDOW,
        };
        use windows_core::BOOL;

        if want_screen {
            struct MonitorCtx {
                list: Vec<DesktopSource>,
                capture: bool,
            }
            unsafe extern "system" fn enum_monitor(
                hmon: HMONITOR,
                _hdc: HDC,
                _rect: *mut RECT,
                lparam: LPARAM,
            ) -> BOOL {
                let ctx = unsafe { &mut *(lparam.0 as *mut MonitorCtx) };
                let mut info = MONITORINFO {
                    cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                if unsafe { GetMonitorInfoW(hmon, &mut info).as_bool() } {
                    let idx = ctx.list.len();
                    let w = info.rcMonitor.right - info.rcMonitor.left;
                    let h = info.rcMonitor.bottom - info.rcMonitor.top;
                    let thumb = if ctx.capture {
                        capture_screen_thumbnail(info.rcMonitor.left, info.rcMonitor.top, w, h)
                    } else {
                        None
                    };
                    ctx.list.push(DesktopSource {
                        id: format!("screen:{idx}:0"),
                        name: format!("Screen {} ({w}x{h})", idx + 1),
                        thumbnail_data_url: thumb,
                        native_width: Some(w),
                        native_height: Some(h),
                    });
                }
                BOOL(1)
            }

            let mut ctx = MonitorCtx {
                list: Vec::new(),
                capture: !list_only,
            };
            unsafe {
                let _ = EnumDisplayMonitors(
                    None,
                    None,
                    Some(enum_monitor),
                    LPARAM(&mut ctx as *mut MonitorCtx as isize),
                );
            }
            sources.extend(ctx.list);
        }

        if want_window {
            struct WindowCtx {
                list: Vec<DesktopSource>,
                capture: bool,
            }
            unsafe extern "system" fn enum_window(hwnd: HWND, lparam: LPARAM) -> BOOL {
                if !unsafe { IsWindowVisible(hwnd).as_bool() } {
                    return BOOL(1);
                }
                if unsafe { IsIconic(hwnd).as_bool() } {
                    return BOOL(1);
                }
                let ex_style = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } as u32;
                if (ex_style & WS_EX_TOOLWINDOW.0) != 0 {
                    return BOOL(1);
                }
                if unsafe { GetWindow(hwnd, GW_OWNER) }.is_ok() {
                    return BOOL(1);
                }
                let mut cloaked: u32 = 0;
                if unsafe {
                    DwmGetWindowAttribute(
                        hwnd,
                        DWMWA_CLOAKED,
                        &mut cloaked as *mut u32 as *mut _,
                        std::mem::size_of::<u32>() as u32,
                    )
                }
                .is_ok()
                    && cloaked != 0
                {
                    return BOOL(1);
                }
                let mut rect = RECT::default();
                if unsafe { GetWindowRect(hwnd, &mut rect) }.is_err()
                    || (rect.right - rect.left) < 80
                    || (rect.bottom - rect.top) < 80
                {
                    return BOOL(1);
                }
                let len = unsafe { GetWindowTextLengthW(hwnd) };
                if len <= 0 {
                    return BOOL(1);
                }
                let mut buf = vec![0u16; (len + 1) as usize];
                let copied = unsafe { GetWindowTextW(hwnd, &mut buf) };
                if copied > 0 {
                    let title = String::from_utf16_lossy(&buf[..copied as usize]);
                    let trimmed = title.trim();
                    if !trimmed.is_empty() && trimmed != "Program Manager" {
                        let ctx = unsafe { &mut *(lparam.0 as *mut WindowCtx) };
                        let thumb = if ctx.capture {
                            capture_window_thumbnail(hwnd)
                        } else {
                            None
                        };
                        ctx.list.push(DesktopSource {
                            id: format!("window:{}:0", hwnd.0 as usize),
                            name: trimmed.to_string(),
                            thumbnail_data_url: thumb,
                            native_width: None,
                            native_height: None,
                        });
                    }
                }
                BOOL(1)
            }

            let mut ctx = WindowCtx {
                list: Vec::new(),
                capture: !list_only,
            };
            unsafe {
                let _ = EnumWindows(
                    Some(enum_window),
                    LPARAM(&mut ctx as *mut WindowCtx as isize),
                );
            }
            sources.extend(ctx.list);
        }
    }

    #[cfg(not(target_os = "windows"))]
    let _ = (want_screen, want_window, list_only);

    sources
}

#[derive(Default, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TrayRuntimePayload {
    voice_connected: Option<bool>,
    voice_channel_label: Option<String>,
    self_mute: Option<bool>,
    self_deaf: Option<bool>,
    status: Option<String>,
    custom_css_off: Option<bool>,
}

struct TrayMenuState {
    runtime: Mutex<TrayRuntimePayload>,
    strings: Mutex<HashMap<String, String>>,
    locale: Mutex<String>,
}

impl Default for TrayMenuState {
    fn default() -> Self {
        Self {
            runtime: Mutex::new(TrayRuntimePayload::default()),
            strings: Mutex::new(HashMap::new()),
            locale: Mutex::new(String::new()),
        }
    }
}

fn tray_str(strings: &HashMap<String, String>, key: &str, fallback: &str) -> String {
    strings
        .get(key)
        .filter(|s| !s.is_empty())
        .cloned()
        .unwrap_or_else(|| fallback.to_string())
}

fn build_tray_menu(app: &tauri::AppHandle) -> tauri::Result<Menu<tauri::Wry>> {
    let state = app.state::<TrayMenuState>();
    let runtime = state.runtime.lock().unwrap().clone();
    let strings = state.strings.lock().unwrap().clone();

    let is_visible = app
        .get_webview_window("main")
        .and_then(|w| w.is_visible().ok())
        .unwrap_or(true);
    let show_label = if is_visible {
        tray_str(&strings, "desktop.tray.hide", "Hide Fluxer")
    } else {
        tray_str(&strings, "desktop.tray.open", "Open Fluxer")
    };
    let show_item = MenuItem::with_id(app, "show-toggle", show_label, true, None::<&str>)?;
    let settings_item = MenuItem::with_id(
        app,
        "open-settings",
        tray_str(&strings, "desktop.tray.openSettings", "Settings"),
        true,
        None::<&str>,
    )?;
    let sep1 = PredefinedMenuItem::separator(app)?;

    let cur_status = runtime.status.as_deref().unwrap_or("online");
    let st_online = CheckMenuItem::with_id(
        app,
        "status:online",
        tray_str(&strings, "desktop.tray.statusOnline", "Online"),
        true,
        cur_status == "online",
        None::<&str>,
    )?;
    let st_idle = CheckMenuItem::with_id(
        app,
        "status:idle",
        tray_str(&strings, "desktop.tray.statusIdle", "Idle"),
        true,
        cur_status == "idle",
        None::<&str>,
    )?;
    let st_dnd = CheckMenuItem::with_id(
        app,
        "status:dnd",
        tray_str(&strings, "desktop.tray.statusDnd", "Do Not Disturb"),
        true,
        cur_status == "dnd",
        None::<&str>,
    )?;
    let st_inv = CheckMenuItem::with_id(
        app,
        "status:invisible",
        tray_str(&strings, "desktop.tray.statusInvisible", "Invisible"),
        true,
        cur_status == "invisible",
        None::<&str>,
    )?;
    let status_sub = Submenu::with_items(
        app,
        tray_str(&strings, "desktop.tray.status", "Status"),
        true,
        &[&st_online, &st_idle, &st_dnd, &st_inv],
    )?;

    let menu = Menu::new(app)?;
    menu.append(&show_item)?;
    menu.append(&settings_item)?;
    menu.append(&sep1)?;
    menu.append(&status_sub)?;

    if runtime.voice_connected.unwrap_or(false) {
        menu.append(&PredefinedMenuItem::separator(app)?)?;
        let mute_label = if runtime.self_mute.unwrap_or(false) {
            tray_str(&strings, "desktop.tray.unmuteMic", "Unmute Microphone")
        } else {
            tray_str(&strings, "desktop.tray.muteMic", "Mute Microphone")
        };
        menu.append(&MenuItem::with_id(
            app,
            "voice:toggle-mute",
            mute_label,
            true,
            None::<&str>,
        )?)?;

        let deaf_label = if runtime.self_deaf.unwrap_or(false) {
            tray_str(&strings, "desktop.tray.undeafen", "Undeafen")
        } else {
            tray_str(&strings, "desktop.tray.deafen", "Deafen")
        };
        menu.append(&MenuItem::with_id(
            app,
            "voice:toggle-deafen",
            deaf_label,
            true,
            None::<&str>,
        )?)?;

        let disconnect_label = match runtime.voice_channel_label.as_deref() {
            Some(ch) if !ch.is_empty() => format!(
                "{} ({ch})",
                tray_str(&strings, "desktop.tray.disconnectVoice", "Disconnect")
            ),
            _ => tray_str(&strings, "desktop.tray.disconnectVoice", "Disconnect"),
        };
        menu.append(&MenuItem::with_id(
            app,
            "voice:disconnect",
            disconnect_label,
            true,
            None::<&str>,
        )?)?;
    }

    if let Some(css_off) = runtime.custom_css_off {
        menu.append(&PredefinedMenuItem::separator(app)?)?;
        let css_label = if css_off {
            tray_str(&strings, "desktop.tray.turnOnCustomCss", "Turn On Custom CSS")
        } else {
            tray_str(&strings, "desktop.tray.turnOffCustomCss", "Turn Off Custom CSS")
        };
        menu.append(&MenuItem::with_id(
            app,
            "toggle-custom-css",
            css_label,
            true,
            None::<&str>,
        )?)?;
    }

    menu.append(&PredefinedMenuItem::separator(app)?)?;
    let is_ru = state
        .locale
        .lock()
        .unwrap()
        .to_ascii_lowercase()
        .starts_with("ru")
        || strings
            .get("desktop.tray.quit")
            .is_some_and(|s| s.chars().any(|c| ('\u{0400}'..='\u{04FF}').contains(&c)));
    let active_channel = {
        let store = app.state::<AppStoreState>();
        let saved = store.get_marker_value(updater::UPDATE_CHANNEL_MARKER_KEY);
        updater::resolve_active_channel(app, saved.as_deref())
    };
    let ch_stable_item = CheckMenuItem::with_id(
        app,
        "update-channel:stable",
        if is_ru {
            "Стабильный (Release)"
        } else {
            "Stable (Release)"
        },
        true,
        active_channel == updater::UpdateChannel::Stable,
        None::<&str>,
    )?;
    let ch_dev_item = CheckMenuItem::with_id(
        app,
        "update-channel:dev",
        if is_ru {
            "Тестовый (Dev)"
        } else {
            "Test (Dev)"
        },
        true,
        active_channel == updater::UpdateChannel::Dev,
        None::<&str>,
    )?;
    let channel_submenu = Submenu::with_items(
        app,
        if is_ru {
            "Канал обновлений"
        } else {
            "Update Channel"
        },
        true,
        &[&ch_stable_item, &ch_dev_item],
    )?;
    menu.append(&channel_submenu)?;
    menu.append(&MenuItem::with_id(
        app,
        "check-for-updates",
        tray_str(&strings, "desktop.tray.checkForUpdates", "Check for Updates"),
        true,
        None::<&str>,
    )?)?;
    menu.append(&MenuItem::with_id(
        app,
        "version-info",
        format!("Fluxer v{}", app.package_info().version),
        false,
        None::<&str>,
    )?)?;
    menu.append(&PredefinedMenuItem::separator(app)?)?;
    menu.append(&MenuItem::with_id(
        app,
        "restart",
        tray_str(&strings, "desktop.tray.restart", "Restart Fluxer"),
        true,
        None::<&str>,
    )?)?;
    menu.append(&MenuItem::with_id(
        app,
        "quit",
        tray_str(&strings, "desktop.tray.quit", "Quit Fluxer"),
        true,
        None::<&str>,
    )?)?;

    Ok(menu)
}

fn refresh_tray_menu(app: &tauri::AppHandle) {
    if let Some(tray) = app.tray_by_id("main-tray")
        && let Ok(menu) = build_tray_menu(app)
    {
        let _ = tray.set_menu(Some(menu));
    }
}

#[tauri::command]
fn set_tray_runtime_state(app: tauri::AppHandle, state: TrayRuntimePayload) {
    let changed = {
        let tray_state = app.state::<TrayMenuState>();
        let mut runtime = tray_state.runtime.lock().unwrap();
        let before = runtime.clone();
        if state.voice_connected.is_some() {
            runtime.voice_connected = state.voice_connected;
        }
        if state.voice_channel_label.is_some() {
            runtime.voice_channel_label = state.voice_channel_label;
        }
        if state.self_mute.is_some() {
            runtime.self_mute = state.self_mute;
        }
        if state.self_deaf.is_some() {
            runtime.self_deaf = state.self_deaf;
        }
        if state.status.is_some() {
            runtime.status = state.status;
        }
        if state.custom_css_off.is_some() {
            runtime.custom_css_off = state.custom_css_off;
        }
        *runtime != before
    };
    if changed {
        refresh_tray_menu(&app);
    }
}

#[tauri::command]
fn set_native_locale(app: tauri::AppHandle, locale: Option<String>, strings: HashMap<String, String>) {
    {
        let tray_state = app.state::<TrayMenuState>();
        if let Some(loc) = locale {
            *tray_state.locale.lock().unwrap() = loc;
        }
        *tray_state.strings.lock().unwrap() = strings;
    }
    refresh_tray_menu(&app);
}

#[tauri::command]
fn get_system_locale() -> String {
    std::env::var("LANG")
        .ok()
        .and_then(|v| v.split('.').next().map(|s| s.replace('_', "-")))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "en-US".to_string())
}

fn set_webview_memory_low(
    window: &tauri::WebviewWindow,
    low: bool,
    controller_visible: Option<bool>,
) {
    #[cfg(target_os = "windows")]
    {
        use webview2_com::Microsoft::Web::WebView2::Win32::{
            COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW,
            COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL, ICoreWebView2_19,
        };
        use windows_core::Interface;

        let _ = window.with_webview(move |webview| unsafe {
            let controller = webview.controller();
            if let Some(vis) = controller_visible {
                let _ = controller.SetIsVisible(vis);
            }
            if let Ok(core) = controller.CoreWebView2()
                && let Ok(core19) = core.cast::<ICoreWebView2_19>()
            {
                let level = if low {
                    COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW
                } else {
                    COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL
                };
                let _ = core19.SetMemoryUsageTargetLevel(level);
            }
        });
    }
    #[cfg(not(target_os = "windows"))]
    let _ = (window, low, controller_visible);
}

fn focus_main_window(app: &tauri::AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        set_webview_memory_low(&window, false, Some(true));
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
        let _ = window.emit("fluxer://window-shown-change", true);
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            focus_main_window(app);
        }))
        .invoke_handler(tauri::generate_handler![
            get_desktop_info,
            get_update_channel,
            set_update_channel,
            updater::get_current_version,
            updater::get_desktop_update_state,
            updater::check_for_updates,
            updater::apply_desktop_update,
            window_minimize,
            window_maximize,
            window_close,
            window_is_maximized,
            window_is_shown,
            set_zoom_factor,
            flash_frame,
            stop_flash_frame,
            open_external,
            desktop_app_relaunch,
            get_system_locale,
            store_known_instances_get_all,
            store_known_instances_upsert,
            store_known_instances_delete,
            store_accounts_get_all,
            store_accounts_get,
            store_accounts_upsert,
            store_accounts_delete,
            store_storage_load,
            store_storage_get,
            store_storage_set,
            store_storage_delete,
            store_storage_clear_scope,
            store_storage_set_many,
            store_storage_get_marker,
            store_storage_set_marker,
            handoff_initiate,
            handoff_status,
            proxy_http,
            get_desktop_sources,
            set_tray_runtime_state,
            set_native_locale,
            screen_capture::start_screen_capture,
            screen_capture::update_screen_capture,
            screen_capture::stop_screen_capture,
            screen_capture::ack_screen_capture_frame,
            native_audio::native_audio_get_availability,
            native_audio::native_audio_resolve_pid,
            native_audio::native_audio_start,
            native_audio::native_audio_stop,
        ])
        .setup(|app| {
            updater::cleanup_old_executable();
            let portable_data_dir = std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(|d| d.join("fluxer-data")))
                .filter(|d| d.is_dir());
            let base_data_dir = portable_data_dir.unwrap_or_else(|| {
                app.path()
                    .app_data_dir()
                    .unwrap_or_else(|_| PathBuf::from("."))
            });
            let store_path = base_data_dir.join("store.json");
            app.manage(AppStoreState::load(store_path));
            app.manage(HandoffState::default());
            app.manage(TrayMenuState::default());
            app.manage(ProxyHostFallbacks::default());
            app.manage(updater::UpdaterState::default());
            app.manage(screen_capture::ScreenCaptureState::default());
            // Build main window programmatically so we can inject the window.electron bridge
            // before any page scripts execute, without needing a separate preload process.
            let initial_url = WebviewUrl::App("index.html".into());

            let mut builder = WebviewWindowBuilder::new(app, "main", initial_url)
                .title("Fluxer")
                .inner_size(1280.0, 800.0)
                .min_inner_size(800.0, 600.0)
                .decorations(false)
                .center()
                .initialization_script(BRIDGE_INIT_SCRIPT);

            #[cfg(target_os = "windows")]
            {
                builder = builder.additional_browser_args(
                    "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection,Translate,OptimizationHints --disable-background-networking \"--js-flags=--optimize-for-size --max-old-space-size=256\"",
                );
            }

            let main_window = builder.build()?;

            // Emit maximize/visibility state changes & trim WebView2 memory when hidden/minimized
            let win_for_events = main_window.clone();
            main_window.on_window_event(move |event| match event {
                tauri::WindowEvent::CloseRequested { api, .. } => {
                    // Minimize to tray and stop WebView2 rendering + drop caches
                    api.prevent_close();
                    let _ = win_for_events.hide();
                    set_webview_memory_low(&win_for_events, true, Some(false));
                    let _ = win_for_events.emit("fluxer://window-shown-change", false);
                }
                tauri::WindowEvent::Resized(_) => {
                    let minimized = win_for_events.is_minimized().unwrap_or(false);
                    set_webview_memory_low(&win_for_events, minimized, Some(!minimized));
                    let _ = win_for_events.emit("fluxer://window-shown-change", !minimized);
                    let maximized = win_for_events.is_maximized().unwrap_or(false);
                    let _ = win_for_events.emit("fluxer://window-maximize-change", maximized);
                }
                _ => {}
            });

            // Boot trim + periodic background memory trim while window is hidden/minimized
            let win_for_boot_trim = main_window.clone();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_secs(5));
                set_webview_memory_low(&win_for_boot_trim, true, None);
                std::thread::sleep(std::time::Duration::from_millis(250));
                if !win_for_boot_trim.is_minimized().unwrap_or(false)
                    && win_for_boot_trim.is_visible().unwrap_or(true)
                {
                    set_webview_memory_low(&win_for_boot_trim, false, None);
                }
                loop {
                    std::thread::sleep(std::time::Duration::from_secs(30));
                    let hidden = win_for_boot_trim.is_minimized().unwrap_or(false)
                        || !win_for_boot_trim.is_visible().unwrap_or(true);
                    if hidden {
                        set_webview_memory_low(&win_for_boot_trim, true, Some(false));
                    }
                }
            });

            // Full desktop tray matching Fluxer Desktop
            let menu = build_tray_menu(app.handle())?;

            let tray_tooltip = format!("Fluxer v{}", app.package_info().version);
            let _tray = TrayIconBuilder::with_id("main-tray")
                .icon(app.default_window_icon().cloned().expect("default icon"))
                .menu(&menu)
                .tooltip(&tray_tooltip)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "show-toggle" => {
                        if let Some(window) = app.get_webview_window("main") {
                            if window.is_visible().unwrap_or(false)
                                && !window.is_minimized().unwrap_or(false)
                            {
                                let _ = window.hide();
                                set_webview_memory_low(&window, true, Some(false));
                                let _ = window.emit("fluxer://window-shown-change", false);
                            } else {
                                focus_main_window(app);
                            }
                            refresh_tray_menu(app);
                        }
                    }
                    "open-settings" => {
                        focus_main_window(app);
                        if let Some(window) = app.get_webview_window("main") {
                            let _ = window.emit("fluxer://open-settings", ());
                        }
                    }
                    id if id.starts_with("status:") => {
                        let status = id.trim_start_matches("status:");
                        if let Some(window) = app.get_webview_window("main") {
                            let _ = window.emit(
                                "fluxer://tray-action",
                                serde_json::json!({ "action": "set-status", "status": status }),
                            );
                        }
                    }
                    "voice:toggle-mute" => {
                        if let Some(window) = app.get_webview_window("main") {
                            let _ = window.emit(
                                "fluxer://tray-action",
                                serde_json::json!({ "action": "toggle-mute" }),
                            );
                        }
                    }
                    "voice:toggle-deafen" => {
                        if let Some(window) = app.get_webview_window("main") {
                            let _ = window.emit(
                                "fluxer://tray-action",
                                serde_json::json!({ "action": "toggle-deafen" }),
                            );
                        }
                    }
                    "voice:disconnect" => {
                        if let Some(window) = app.get_webview_window("main") {
                            let _ = window.emit(
                                "fluxer://tray-action",
                                serde_json::json!({ "action": "disconnect-voice" }),
                            );
                        }
                    }
                    "toggle-custom-css" => {
                        if let Some(window) = app.get_webview_window("main") {
                            let _ = window.emit(
                                "fluxer://tray-action",
                                serde_json::json!({ "action": "toggle-custom-css" }),
                            );
                        }
                    }
                    id if id.starts_with("update-channel:") => {
                        let raw_ch = id.trim_start_matches("update-channel:");
                        if let Some(parsed) = updater::UpdateChannel::from_raw(raw_ch) {
                            let store = app.state::<AppStoreState>();
                            store.set_marker_value(
                                updater::UPDATE_CHANNEL_MARKER_KEY.to_string(),
                                parsed.as_str().to_string(),
                            );
                            let updater_state = app.state::<updater::UpdaterState>();
                            updater_state.invalidate_cache();
                            refresh_tray_menu(app);
                            focus_main_window(app);
                            if let Some(window) = app.get_webview_window("main") {
                                let _ = window.emit("fluxer://updater-channel-changed", parsed.as_str());
                                let _ = window.emit(
                                    "fluxer://tray-action",
                                    serde_json::json!({ "action": "check-for-updates" }),
                                );
                            }
                        }
                    }
                    "check-for-updates" => {
                        focus_main_window(app);
                        if let Some(window) = app.get_webview_window("main") {
                            let _ = window.emit(
                                "fluxer://tray-action",
                                serde_json::json!({ "action": "check-for-updates" }),
                            );
                        }
                    }
                    "restart" => app.restart(),
                    "quit" => app.exit(0),
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        focus_main_window(tray.app_handle());
                        refresh_tray_menu(tray.app_handle());
                    }
                })
                .build(app)?;

            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running Fluxer Tauri");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrites_migrated_fluxer_hosts() {
        assert_eq!(migrated_fallback_host("web.fluxer.app"), Some("fluxer.com"));
        assert_eq!(
            migrated_fallback_host("web.canary.fluxer.app"),
            Some("canary.fluxer.com")
        );
        assert_eq!(migrated_fallback_host("fluxer.com"), None);
        assert_eq!(
            rewrite_url_host(
                "https://web.fluxer.app/api/v1/channels/123/messages?limit=50",
                "fluxer.com"
            )
            .as_deref(),
            Some("https://fluxer.com/api/v1/channels/123/messages?limit=50")
        );
    }
}
