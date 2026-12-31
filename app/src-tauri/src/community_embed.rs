//! Route A: Tauri v2 child WebView embedding Mirafuwa-Web with 5-method host bridge & 30s SSO.
//!
//! Security model:
//! - Child webview label `"community"` is governed exclusively by `capabilities/community.json`.
//! - `capabilities/default.json` is scoped to `"webviews": ["main"]`, so `"community"` cannot
//!   access arbitrary host commands or plugins — only the 5 `community_bridge_*` commands.
//! - Desktop OIDC tokens stay strictly inside Rust; SSO handoff exchanges a 30s one-time code
//!   via `POST {account_base}/api/auth/sso/code`.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, LogicalPosition, LogicalSize, Manager, State, WebviewUrl};
use tauri_plugin_opener::OpenerExt;

use crate::{paths, pretrained, root_clone, AppState};

pub const COMMUNITY_WEBVIEW_LABEL: &str = "community";
const DEFAULT_WEB_URL: &str = "https://www.mirafuwa.com";
const DEFAULT_SITE_API_URL: &str = "https://api.mirafuwa.com";
const DEFAULT_HUB_WORK_ID: i64 = 2;
const HUB_SOURCES: &[&str] = &[
    "github:mirafuwa/rvc-fabric",
    "github:turing-mirror/rvc-fabric",
];

/// Exact `window.__MIRAFUWA_HOST__` contract matching `Mirafuwa-Web/app/lib/hostBridge.ts`.
const BRIDGE_INIT_SCRIPT: &str = r#"(function () {
  if (window.__MIRAFUWA_HOST__) return;
  function invokeCmd(cmd, args) {
    var t = window.__TAURI_INTERNALS__;
    if (!t || typeof t.invoke !== "function") {
      return Promise.reject(new Error("Tauri IPC unavailable"));
    }
    return t.invoke(cmd, args || {});
  }
  window.__MIRAFUWA_HOST__ = Object.freeze({
    getInstalledState: function (workIds) {
      return invokeCmd("plugin:mirafuwa-bridge|community_bridge_installed_state", {
        workIds: Array.isArray(workIds) ? workIds : []
      });
    },
    installWork: function (input) {
      return invokeCmd("plugin:mirafuwa-bridge|community_bridge_install_work", {
        payload: input || {}
      });
    },
    useWork: function (workId) {
      return invokeCmd("plugin:mirafuwa-bridge|community_bridge_use_work", {
        workId: Number(workId)
      });
    },
    openPublishWithDraft: function () {
      return invokeCmd("plugin:mirafuwa-bridge|community_bridge_take_publish_draft", {});
    },
    attachDiagnostics: function () {
      return invokeCmd("plugin:mirafuwa-bridge|community_bridge_diagnostics", {});
    },
    requestSignIn: function (next) {
      return invokeCmd("plugin:mirafuwa-bridge|community_bridge_request_sign_in", {
        next: typeof next === "string" ? next : null
      });
    }
  });
})();"#;

/// Inlined Tauri v2 plugin exposing strictly the 6 host-bridge commands to the
/// remote `"community"` child webview (governed by `capabilities/community.json`)
/// without activating app-wide `AppManifest` ACL mode on local `"main"` commands.
pub fn bridge_plugin() -> tauri::plugin::TauriPlugin<tauri::Wry> {
    tauri::plugin::Builder::new("mirafuwa-bridge")
        .invoke_handler(tauri::generate_handler![
            community_bridge_installed_state,
            community_bridge_install_work,
            community_bridge_use_work,
            community_bridge_take_publish_draft,
            community_bridge_diagnostics,
            community_bridge_request_sign_in,
        ])
        .build()
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallWorkPayload {
    pub work_id: i64,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub source_url: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    pub source_path: Option<String>,
    #[serde(default)]
    pub download_url: Option<String>,
    #[serde(default)]
    pub sha256: Option<String>,
    #[serde(default)]
    pub meta: Option<Value>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstalledWorkState {
    pub work_id: i64,
    pub status: String,
    pub installed: bool,
    pub update_available: bool,
    pub progress: Option<u8>,
    pub version: Option<String>,
    pub path: Option<String>,
    pub error: Option<String>,
}

struct ActiveInstall {
    title: String,
    progress: u8,
    cancel: Arc<AtomicBool>,
}

#[derive(Default)]
struct EmbedRuntime {
    hub_path: Option<String>,
    last_target_path: Option<String>,
    last_auth_signed_in: Option<bool>,
    last_lang: Option<String>,
}

#[derive(Clone)]
struct StagedHelpDraft {
    work_id: i64,
    diagnostic_id: Option<String>,
    summary: fabric_diagnostics::DiagnosticSummary,
    summary_markdown: String,
    suggested_title: String,
    suggested_body: String,
    zip_bytes: Option<Vec<u8>>,
}

static RUNTIME: OnceLock<Mutex<EmbedRuntime>> = OnceLock::new();
static SYNC_LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
static STAGED_DRAFT: OnceLock<Mutex<Option<Value>>> = OnceLock::new();
static STAGED_HELP: OnceLock<Mutex<Option<StagedHelpDraft>>> = OnceLock::new();
static ACTIVE_INSTALLS: OnceLock<Mutex<HashMap<i64, ActiveInstall>>> = OnceLock::new();

fn runtime() -> &'static Mutex<EmbedRuntime> {
    RUNTIME.get_or_init(|| Mutex::new(EmbedRuntime::default()))
}

fn sync_lock() -> &'static tokio::sync::Mutex<()> {
    SYNC_LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

fn staged_draft() -> &'static Mutex<Option<Value>> {
    STAGED_DRAFT.get_or_init(|| Mutex::new(None))
}

fn staged_help() -> &'static Mutex<Option<StagedHelpDraft>> {
    STAGED_HELP.get_or_init(|| Mutex::new(None))
}

fn active_installs() -> &'static Mutex<HashMap<i64, ActiveInstall>> {
    ACTIVE_INSTALLS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn is_loopback(url: &Url) -> bool {
    matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
}

pub fn web_base_url() -> Result<Url, String> {
    if let Ok(raw) = std::env::var("MIRAFUWA_WEB_URL") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let url = Url::parse(trimmed).map_err(|e| format!("Invalid MIRAFUWA_WEB_URL: {e}"))?;
            let allowed = url.scheme() == "https"
                || (url.scheme() == "http" && is_loopback(&url));
            if !allowed || url.host_str().is_none() {
                return Err("MIRAFUWA_WEB_URL must be https or loopback http".into());
            }
            return Ok(url);
        }
    }
    Url::parse(DEFAULT_WEB_URL).map_err(|e| e.to_string())
}

fn site_api_base_url() -> Result<Url, String> {
    for var in ["MIRAFUWA_API_BASE", "MIRAFUWA_API_URL"] {
        if let Ok(raw) = std::env::var(var) {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                let url = Url::parse(trimmed).map_err(|e| e.to_string())?;
                if url.scheme() == "https" || (url.scheme() == "http" && is_loopback(&url)) {
                    return Ok(url);
                }
            }
        }
    }
    Url::parse(DEFAULT_SITE_API_URL).map_err(|e| e.to_string())
}

fn resolved_hub_work_id() -> i64 {
    let cached = runtime()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .hub_path
        .clone();
    if let Some(path) = cached {
        if let Some(rest) = path.strip_prefix("/w/") {
            let num: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(id) = num.parse::<i64>() {
                if id > 0 {
                    return id;
                }
            }
        }
    }
    DEFAULT_HUB_WORK_ID
}

fn parse_diagnostic_upload_id(body: &Value) -> Option<String> {
    body.pointer("/diagnostic/id")
        .or_else(|| body.get("diagnosticId"))
        .or_else(|| body.get("id"))
        .or_else(|| body.pointer("/data/diagnosticId"))
        .or_else(|| body.pointer("/data/id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
}

async fn upload_diagnostic_zip(token: &str, work_id: i64, zip_bytes: Vec<u8>) -> Result<String, String> {
    let api = site_api_base_url()?;
    let endpoint = api
        .join("/v1/community/site/diagnostics")
        .map_err(|e| e.to_string())?;
    let client = async_http(20)?;
    let resp = client
        .post(endpoint)
        .bearer_auth(token)
        .header("Content-Type", "application/zip")
        .header("X-Work-Id", work_id.to_string())
        .body(zip_bytes)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("diagnostic upload HTTP {}", resp.status().as_u16()));
    }
    let body: Value = resp
        .text()
        .await
        .map_err(|e| e.to_string())
        .and_then(|t| serde_json::from_str(&t).map_err(|e| e.to_string()))?;
    parse_diagnostic_upload_id(&body).ok_or_else(|| "diagnostic upload missing id".to_string())
}

fn build_help_post_path(work_id: i64, diagnostic_id: Option<&str>) -> String {
    match diagnostic_id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(id) => format!("/p/new?type=question&work={work_id}&diag={id}&fromHost=1"),
        None => format!("/p/new?type=question&work={work_id}&fromHost=1"),
    }
}

fn diagnostics_bridge_payload(
    work_id: i64,
    diagnostic_id: Option<&str>,
    summary: &fabric_diagnostics::DiagnosticSummary,
    summary_markdown: &str,
    suggested_title: &str,
    suggested_body: &str,
) -> Value {
    let summary_json = summary.to_bounded_json().unwrap_or_default();
    json!({
        "appId": summary.app_id,
        "appVersion": summary.app_version,
        "workId": work_id,
        "diagnosticId": diagnostic_id,
        "errorCode": summary.error_code,
        "errorId": summary.error_id,
        "fingerprint": summary.fingerprint,
        "suggestedTitle": suggested_title,
        "suggestedBody": suggested_body,
        "summary": summary,
        "summaryJson": summary_json,
        "summaryMarkdown": summary_markdown,
        "meta": {
            "workId": work_id,
            "errorCode": summary.error_code,
            "errorId": summary.error_id,
            "fingerprint": summary.fingerprint,
            "stage": summary.stage,
        }
    })
}

fn async_http(timeout_secs: u64) -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .user_agent(crate::community_catalog::USER_AGENT)
        .timeout(Duration::from_secs(timeout_secs))
        .build()
        .map_err(|e| e.to_string())
}

fn normalize_relative_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "/".into();
    }
    if trimmed.starts_with('/') && !trimmed.starts_with("//") {
        trimmed.to_string()
    } else {
        "/".into()
    }
}

/// Sanitize a post-sign-in `next` path: only safe relative site paths starting with `/`
/// (rejecting `//`, `\`, control chars, non-local origins, and `/auth/*` or `/api/*` loops).
pub fn sanitize_sign_in_next(raw: Option<&str>) -> String {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return "/".into();
    };
    if !trimmed.starts_with('/')
        || trimmed.starts_with("//")
        || trimmed.contains('\\')
        || trimmed.chars().any(char::is_control)
    {
        return "/".into();
    }
    let Ok(base) = Url::parse("https://local.invalid") else {
        return "/".into();
    };
    let Ok(parsed) = base.join(trimmed) else {
        return "/".into();
    };
    if parsed.scheme() != "https" || parsed.host_str() != Some("local.invalid") {
        return "/".into();
    }
    let p = parsed.path();
    if p.eq_ignore_ascii_case("/auth")
        || p.to_ascii_lowercase().starts_with("/auth/")
        || p.eq_ignore_ascii_case("/api")
        || p.to_ascii_lowercase().starts_with("/api/")
    {
        return "/".into();
    }
    let mut out = p.to_string();
    if let Some(q) = parsed.query() {
        out.push('?');
        out.push_str(q);
    }
    if let Some(f) = parsed.fragment() {
        out.push('#');
        out.push_str(f);
    }
    out
}

fn extract_sign_in_next(url: &Url) -> String {
    let next = url
        .query_pairs()
        .find(|(k, _)| k == "next")
        .map(|(_, v)| v.into_owned());
    sanitize_sign_in_next(next.as_deref())
}

#[derive(Debug, PartialEq, Eq)]
enum CommunityNavDecision {
    Allow,
    RequestSignIn(String),
    OpenExternal,
    Block,
}

fn classify_community_navigation(web_base: &Url, nav_url: &Url) -> CommunityNavDecision {
    if origin_matches(nav_url, web_base) {
        if nav_url.path() == "/auth/sign-in" {
            return CommunityNavDecision::RequestSignIn(extract_sign_in_next(nav_url));
        }
        return CommunityNavDecision::Allow;
    }
    if matches!(nav_url.scheme(), "http" | "https") {
        CommunityNavDecision::OpenExternal
    } else {
        CommunityNavDecision::Block
    }
}

fn emit_request_sign_in(app: &AppHandle, next: &str) {
    let _ = app.emit_to("main", "community-request-sign-in", json!({ "next": next }));
}

#[tauri::command]
fn community_bridge_request_sign_in(app: AppHandle, next: Option<String>) -> Value {
    let clean_next = sanitize_sign_in_next(next.as_deref());
    emit_request_sign_in(&app, &clean_next);
    json!({ "ok": true, "next": clean_next })
}

/// Returns true for community routes that redirect to `/auth/sign-in` when anonymous.
pub fn should_navigate_path(
    explicit_path: bool,
    reload: bool,
    last_target_path: Option<&str>,
    target_path: &str,
) -> bool {
    explicit_path || (reload && last_target_path != Some(target_path))
}

fn should_exchange_sso(
    explicit_path: bool,
    reload: bool,
    explicit_sign_out: bool,
    was_signed_in: bool,
    has_token: bool,
    target_path: &str,
) -> bool {
    !explicit_sign_out
        && (reload
            || (explicit_path && is_auth_gated_path(target_path) && !was_signed_in && has_token))
}

fn is_auth_gated_path(path: &str) -> bool {
    let raw = path.split(['?', '#']).next().unwrap_or("").trim();
    let trimmed = raw.trim_end_matches('/').to_ascii_lowercase();
    if trimmed.is_empty() {
        return false;
    }
    matches!(
        trimmed.as_str(),
        "/p/new" | "/w/new" | "/admin" | "/m" | "/f" | "/auth"
    ) || trimmed.starts_with("/admin/")
        || trimmed.starts_with("/m/")
        || trimmed.starts_with("/f/")
        || trimmed.starts_with("/auth/")
        || (trimmed.starts_with("/p/") && trimmed.ends_with("/edit"))
        || (trimmed.starts_with("/w/") && trimmed.ends_with("/edit"))
}

fn cache_resolved_hub_path(slot: &mut Option<String>, resolved: &str) {
    if resolved != "/" && resolved.starts_with('/') {
        *slot = Some(resolved.to_string());
    }
}

fn should_reresolve_hub(last_target_path: Option<&str>, force_reload: bool) -> bool {
    match last_target_path {
        None => true,
        Some("/") => force_reload,
        Some(_) => false,
    }
}

/// Resolve the RVC Fabric hub work path via `GET {api}/site/works/resolve?source=github:mirafuwa/rvc-fabric`.
/// Falls back cleanly to `/` if offline or unresolved (without poisoning the cache).
async fn resolve_hub_path() -> String {
    if let Some(cached) = runtime().lock().unwrap_or_else(|e| e.into_inner()).hub_path.clone() {
        return cached;
    }
    let resolved = async {
        let api = site_api_base_url().ok()?;
        let client = async_http(8).ok()?;
        for source in HUB_SOURCES {
            let mut url = api.join("/v1/community/site/works/resolve").ok()?;
            url.query_pairs_mut().append_pair("source", source);
            let Ok(resp) = client.get(url).send().await else {
                continue;
            };
            if !resp.status().is_success() {
                continue;
            }
            let Some(body) = resp
                .text()
                .await
                .ok()
                .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            else {
                continue;
            };
            if let Some(path) = body
                .get("path")
                .or_else(|| body.pointer("/data/path"))
                .and_then(Value::as_str)
                .filter(|p| p.starts_with('/'))
            {
                return Some(format!("{path}?tab=related"));
            }
            if let Some(id) = body
                .get("workId")
                .or_else(|| body.get("id"))
                .or_else(|| body.pointer("/data/id"))
                .or_else(|| body.pointer("/work/id"))
                .and_then(Value::as_i64)
                .filter(|id| *id > 0)
            {
                return Some(format!("/w/{id}?tab=related"));
            }
        }
        None
    }
    .await
    .unwrap_or_else(|| "/".into());

    cache_resolved_hub_path(
        &mut runtime().lock().unwrap_or_else(|e| e.into_inner()).hub_path,
        &resolved,
    );
    resolved
}

/// Request a 30s one-time SSO handoff code from Mirafuwa ID using the desktop Bearer token.
async fn request_sso_code(token: &str) -> Option<String> {
    let account = crate::community_account::account_base().ok()?;
    let endpoint = account.join("/api/auth/sso/code").ok()?;
    let client = async_http(6).ok()?;
    let resp = client
        .post(endpoint)
        .bearer_auth(token)
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body: Value = resp
        .text()
        .await
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())?;
    body.get("code")
        .or_else(|| body.pointer("/data/code"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
}

/// Build the target Mirafuwa-Web URL, with optional SSO code handoff or anonymous `?embed=rvcf`.
pub fn build_embed_url(base: &Url, target_path: &str, sso_code: Option<&str>) -> Result<Url, String> {
    let clean_target = normalize_relative_path(target_path);
    if let Some(code) = sso_code.filter(|c| !c.trim().is_empty()) {
        let mut url = base
            .join("/auth/sso-handoff")
            .map_err(|e| e.to_string())?;
        url.query_pairs_mut()
            .append_pair("code", code.trim())
            .append_pair("embed", "rvcf")
            .append_pair("next", &clean_target);
        return Ok(url);
    }
    let mut url = base.join(&clean_target).map_err(|e| e.to_string())?;
    let has_embed = url.query_pairs().any(|(k, _)| k == "embed");
    if !has_embed {
        url.query_pairs_mut().append_pair("embed", "rvcf");
    }
    Ok(url)
}

fn append_embed_lang(mut url: Url, lang: Option<&str>) -> Url {
    if let Some(code) = lang.map(str::trim).filter(|s| !s.is_empty()) {
        if !url.query_pairs().any(|(k, _)| k == "lang") {
            url.query_pairs_mut().append_pair("lang", code);
        }
    }
    url
}

async fn resolve_initial_url(
    target_path: &str,
    use_sso: bool,
    lang: Option<&str>,
) -> Result<(Url, bool), String> {
    let base = web_base_url()?;
    if use_sso {
        if let Some(token) = crate::community_account::signed_in_token().await {
            if let Some(code) = request_sso_code(&token).await {
                let u = append_embed_lang(build_embed_url(&base, target_path, Some(&code))?, lang);
                return Ok((u, true));
            }
            let u = append_embed_lang(build_embed_url(&base, target_path, None)?, lang);
            return Ok((u, true));
        }
    }
    let u = append_embed_lang(build_embed_url(&base, target_path, None)?, lang);
    Ok((u, false))
}

fn origin_matches(a: &Url, b: &Url) -> bool {
    a.scheme() == b.scheme()
        && a.host_str() == b.host_str()
        && a.port_or_known_default() == b.port_or_known_default()
}

/// Sync the embedded `"community"` child webview bounds, visibility, and target path.
#[tauri::command]
pub async fn community_webview_sync(
    app: AppHandle,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    visible: bool,
    path: Option<String>,
    force_reload: Option<bool>,
    lang: Option<String>,
    sign_out: Option<bool>,
) -> Result<Value, crate::diagnostics::CommandError> {
    let _sync_guard = sync_lock().lock().await;
    let result: Result<Value, String> = async {
        let existing = app.get_webview(COMMUNITY_WEBVIEW_LABEL);
        if !visible {
            let created = existing.is_some();
            if let Some(ref wv) = existing {
                let _ = wv.hide();
            }
            return Ok(json!({ "ok": true, "visible": false, "created": created }));
        }

        let reload = force_reload.unwrap_or(false);
        let mut target_path = match path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(p) => normalize_relative_path(p),
            None => {
                let cached = runtime()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .last_target_path
                    .clone();
                if should_reresolve_hub(cached.as_deref(), reload)
                    || cached.as_deref().is_some_and(is_auth_gated_path)
                {
                    resolve_hub_path().await
                } else {
                    cached.unwrap_or_else(|| "/".into())
                }
            }
        };

        let w = width.max(1.0);
        let h = height.max(1.0);
        let pos = LogicalPosition::new(x.max(0.0), y.max(0.0));
        let size = LogicalSize::new(w, h);

        let incoming_lang = lang
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);

        if let Some(wv) = existing {
            let _ = wv.set_position(pos);
            let _ = wv.set_size(size);
            let explicit_path = path.is_some();
            let (path_changed, lang_changed, was_signed_in) = {
                let rt = runtime().lock().unwrap_or_else(|e| e.into_inner());
                let p_chg = should_navigate_path(
                    explicit_path,
                    reload,
                    rt.last_target_path.as_deref(),
                    &target_path,
                );
                let l_chg = incoming_lang.is_some() && rt.last_lang != incoming_lang;
                (p_chg, l_chg, rt.last_auth_signed_in == Some(true))
            };
            let explicit_sign_out = sign_out.unwrap_or(false);
            if reload || path_changed || lang_changed || explicit_sign_out {
                let effective_lang = incoming_lang.clone().or_else(|| {
                    runtime()
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .last_lang
                        .clone()
                });
                let has_token = !explicit_sign_out
                    && crate::community_account::signed_in_token().await.is_some();
                if !has_token && is_auth_gated_path(&target_path) && (reload || explicit_sign_out) {
                    target_path = resolve_hub_path().await;
                }
                let exchange_sso = should_exchange_sso(
                    explicit_path,
                    reload,
                    explicit_sign_out,
                    was_signed_in,
                    has_token,
                    &target_path,
                );
                let (url, signed_in) = resolve_initial_url(
                    &target_path,
                    exchange_sso,
                    effective_lang.as_deref(),
                )
                .await?;
                let effective_signed_in = signed_in || has_token;
                {
                    let mut rt = runtime().lock().unwrap_or_else(|e| e.into_inner());
                    if effective_signed_in || !is_auth_gated_path(&target_path) {
                        rt.last_target_path = Some(target_path.clone());
                    }
                    if incoming_lang.is_some() {
                        rt.last_lang = incoming_lang.clone();
                    }
                    if reload || explicit_sign_out || exchange_sso {
                        rt.last_auth_signed_in = Some(signed_in);
                    }
                }
                let web_base = web_base_url()?;
                let should_sign_out_web = !signed_in && (explicit_sign_out || (reload && was_signed_in));
                let same_origin_now = wv
                    .url()
                    .ok()
                    .is_some_and(|cur| origin_matches(&cur, &web_base));
                if should_sign_out_web && same_origin_now {
                    if let Ok(target_json) = serde_json::to_string(url.as_str()) {
                        let js = format!(
                            "fetch('/auth/sign-out', {{ method: 'POST', credentials: 'same-origin' }}).catch(function () {{}}).finally(function () {{ window.location.replace({target_json}); }});"
                        );
                        if wv.eval(&js).is_err() {
                            wv.navigate(url)
                                .map_err(|e| format!("Failed to navigate community webview: {e}"))?;
                        }
                    } else {
                        wv.navigate(url)
                            .map_err(|e| format!("Failed to navigate community webview: {e}"))?;
                    }
                } else {
                    wv.navigate(url)
                        .map_err(|e| format!("Failed to navigate community webview: {e}"))?;
                }
            }
            wv.show().map_err(|e| format!("Failed to show community webview: {e}"))?;
            return Ok(json!({ "ok": true, "visible": true, "created": true, "path": target_path }));
        }

        let (mut url, signed_in) =
            resolve_initial_url(&target_path, true, incoming_lang.as_deref()).await?;
        if !signed_in && is_auth_gated_path(&target_path) {
            target_path = resolve_hub_path().await;
            let (safe_url, _) =
                resolve_initial_url(&target_path, false, incoming_lang.as_deref()).await?;
            url = safe_url;
        }
        let web_base = web_base_url()?;
        let nav_web_base = web_base.clone();
        let nav_app = app.clone();
        let new_win_web_base = web_base.clone();
        let new_win_app = app.clone();

        let main_window = app
            .get_window("main")
            .ok_or_else(|| "Main window not found".to_string())?;

        let builder = tauri::webview::WebviewBuilder::new(
            COMMUNITY_WEBVIEW_LABEL,
            WebviewUrl::External(url.clone()),
        )
        .initialization_script(BRIDGE_INIT_SCRIPT)
        .on_navigation(move |nav_url| match classify_community_navigation(&nav_web_base, nav_url) {
            CommunityNavDecision::Allow => true,
            CommunityNavDecision::RequestSignIn(next) => {
                emit_request_sign_in(&nav_app, &next);
                false
            }
            CommunityNavDecision::OpenExternal => {
                let _ = nav_app.opener().open_url(nav_url.as_str(), None::<&str>);
                false
            }
            CommunityNavDecision::Block => false,
        })
        .on_new_window(move |new_url, _features| {
            match classify_community_navigation(&new_win_web_base, &new_url) {
                CommunityNavDecision::RequestSignIn(next) => {
                    emit_request_sign_in(&new_win_app, &next);
                }
                CommunityNavDecision::Allow | CommunityNavDecision::OpenExternal => {
                    if matches!(new_url.scheme(), "http" | "https") {
                        let _ = new_win_app.opener().open_url(new_url.as_str(), None::<&str>);
                    }
                }
                CommunityNavDecision::Block => {}
            }
            tauri::webview::NewWindowResponse::Deny
        });

        let wv = main_window
            .add_child(builder, pos, size)
            .map_err(|e| format!("Failed to create community child webview: {e}"))?;
        let _ = wv.show();

        {
            let mut rt = runtime().lock().unwrap_or_else(|e| e.into_inner());
            if signed_in || !is_auth_gated_path(&target_path) {
                rt.last_target_path = Some(target_path.clone());
            }
            rt.last_auth_signed_in = Some(signed_in);
            if incoming_lang.is_some() {
                rt.last_lang = incoming_lang;
            }
        }

        Ok(json!({
            "ok": true,
            "visible": true,
            "created": true,
            "path": target_path,
            "url": url.as_str(),
        }))
    }
    .await;
    result.map_err(|error| crate::diagnostics::command_error("community_webview_sync", error))
}

#[tauri::command]
pub async fn community_webview_back(
    app: AppHandle,
) -> Result<bool, crate::diagnostics::CommandError> {
    if let Some(wv) = app.get_webview(COMMUNITY_WEBVIEW_LABEL) {
        wv.eval("if (window.history.length > 1) window.history.back();")
            .map_err(|e| crate::diagnostics::command_error("community_webview_back", e.to_string()))?;
        return Ok(true);
    }
    Ok(false)
}

/// Emit a `mirafuwa:install-state` CustomEvent into the embedded `"community"` child webview.
fn push_install_state(app: &AppHandle, state: &InstalledWorkState) {
    let Ok(payload) = serde_json::to_string(state) else {
        return;
    };
    if let Some(wv) = app.get_webview(COMMUNITY_WEBVIEW_LABEL) {
        let js = format!(
            "window.dispatchEvent(new CustomEvent('mirafuwa:install-state', {{ detail: {payload} }}));"
        );
        let _ = wv.eval(&js);
    }
    let _ = app.emit("community-bridge-install", state);
}

/// Scan `User_Data/models/` for a voice installed with `mirafuwa_work_id`.
fn find_installed_voice_by_work_id(root: &Path, work_id: i64) -> Option<(PathBuf, Value)> {
    let models_dir = paths::models_dir(root);
    let rd = fs::read_dir(&models_dir).ok()?;
    for entry in rd.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let cfg_path = dir.join("config.json");
        let Ok(text) = fs::read_to_string(&cfg_path) else {
            continue;
        };
        let Ok(cfg) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        let wid = cfg
            .get("mirafuwa_work_id")
            .or_else(|| cfg.get("mirafuwaWorkId"))
            .and_then(Value::as_i64);
        if wid == Some(work_id) {
            return Some((dir, cfg));
        }
    }
    None
}

fn find_pth_in_dir(dir: &Path) -> Option<PathBuf> {
    let rd = fs::read_dir(dir).ok()?;
    for entry in rd.flatten() {
        let p = entry.path();
        if p.is_file()
            && p.extension()
                .and_then(|s| s.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("pth"))
        {
            return Some(p);
        }
    }
    None
}

fn compute_installed_state(root: &Path, work_id: i64) -> InstalledWorkState {
    if let Some(active) = active_installs()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&work_id)
    {
        return InstalledWorkState {
            work_id,
            status: "installing".into(),
            installed: false,
            update_available: false,
            progress: Some(active.progress),
            version: None,
            path: None,
            error: None,
        };
    }
    if let Some((manifest, dir)) = pretrained::find_by_work_id(root, work_id) {
        return InstalledWorkState {
            work_id,
            status: "installed".into(),
            installed: true,
            update_available: false,
            progress: None,
            version: manifest.version,
            path: Some(dir.to_string_lossy().into_owned()),
            error: None,
        };
    }
    if let Some((dir, cfg)) = find_installed_voice_by_work_id(root, work_id) {
        return InstalledWorkState {
            work_id,
            status: "installed".into(),
            installed: true,
            update_available: false,
            progress: None,
            version: cfg
                .get("version")
                .and_then(Value::as_str)
                .map(String::from),
            path: Some(dir.to_string_lossy().into_owned()),
            error: None,
        };
    }
    InstalledWorkState {
        work_id,
        status: "not_installed".into(),
        installed: false,
        update_available: false,
        progress: None,
        version: None,
        path: None,
        error: None,
    }
}

/// Bridge method 1: batch query installed status for work IDs.
#[tauri::command]
pub fn community_bridge_installed_state(
    state: State<'_, Mutex<AppState>>,
    work_ids: Vec<i64>,
) -> Result<Value, String> {
    let root = root_clone(&state)?;
    let mut map = serde_json::Map::new();
    for id in work_ids.into_iter().filter(|id| *id > 0).take(200) {
        let entry = compute_installed_state(&root, id);
        map.insert(id.to_string(), serde_json::to_value(entry).unwrap_or(Value::Null));
    }
    Ok(Value::Object(map))
}

fn validate_download_url(raw: &str) -> Result<String, String> {
    let url = Url::parse(raw.trim()).map_err(|_| "无效的下载地址。".to_string())?;
    let ok = url.scheme() == "https" || (url.scheme() == "http" && is_loopback(&url));
    if !ok || url.host_str().is_none() || !url.username().is_empty() || url.password().is_some() {
        return Err("仅支持 HTTPS 下载地址。".into());
    }
    Ok(url.into())
}

fn payload_hints_pretrained(payload: &InstallWorkPayload) -> bool {
    if let Some(ref kind) = payload.kind {
        let k = kind.to_ascii_lowercase();
        if k.contains("pretrained") || k.contains("base_model") || k.contains("base-model") {
            return true;
        }
    }
    if let Some(ref meta) = payload.meta {
        let text = meta.to_string().to_ascii_lowercase();
        if text.contains("rvc-v2-hifigan")
            || text.contains("pretrained")
            || text.contains("base_model")
            || text.contains("basemodel")
        {
            return true;
        }
    }
    false
}

/// Bridge method 2: download, verify, and install a community work (voice or pretrained base model).
#[tauri::command]
pub async fn community_bridge_install_work(
    app: AppHandle,
    state: State<'_, Mutex<AppState>>,
    payload: InstallWorkPayload,
) -> Result<Value, String> {
    if payload.work_id <= 0 {
        return Ok(json!({ "ok": false, "error": "Invalid workId" }));
    }
    let root = root_clone(&state)?;
    let url_raw = payload
        .download_url
        .as_deref()
        .or(payload.source_url.as_deref())
        .unwrap_or("")
        .trim()
        .to_string();
    let download_url = match validate_download_url(&url_raw) {
        Ok(u) => u,
        Err(err) => return Ok(json!({ "ok": false, "error": err })),
    };

    let cancel = Arc::new(AtomicBool::new(false));
    let work_id = payload.work_id;
    let title = payload
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or_else(|| format!("Work #{work_id}"));

    {
        let mut active = active_installs().lock().unwrap_or_else(|e| e.into_inner());
        if active.contains_key(&work_id) {
            return Ok(json!({ "ok": true }));
        }
        active.insert(
            work_id,
            ActiveInstall {
                title: title.clone(),
                progress: 0,
                cancel: cancel.clone(),
            },
        );
    }

    push_install_state(
        &app,
        &InstalledWorkState {
            work_id,
            status: "installing".into(),
            installed: false,
            update_available: false,
            progress: Some(0),
            version: payload.version.clone(),
            path: None,
            error: None,
        },
    );

    let app_bg = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let stage_dir = paths::update_cache(&root).join("community_bridge");
        let _ = fs::create_dir_all(&stage_dir);
        let zip_path = stage_dir.join(format!("work-{work_id}.zip"));

        let app_cb = app_bg.clone();
        let ver_cb = payload.version.clone();
        let last_pct = Arc::new(std::sync::atomic::AtomicU8::new(0));
        let last_pct_cb = last_pct.clone();
        let cb: crate::download::ProgressFn = Arc::new(move |done, total, _phase| {
            let pct = if total > 0 {
                ((done as f64 / total as f64) * 95.0).clamp(1.0, 95.0) as u8
            } else {
                0
            };
            if pct > last_pct_cb.load(Ordering::Relaxed) {
                last_pct_cb.store(pct, Ordering::Relaxed);
                if let Some(entry) = active_installs()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get_mut(&work_id)
                {
                    entry.progress = pct;
                }
                push_install_state(
                    &app_cb,
                    &InstalledWorkState {
                        work_id,
                        status: "installing".into(),
                        installed: false,
                        update_available: false,
                        progress: Some(pct),
                        version: ver_cb.clone(),
                        path: None,
                        error: None,
                    },
                );
            }
        });

        let expected_sha = payload
            .sha256
            .as_deref()
            .map(str::trim)
            .filter(|s| s.len() == 64)
            .unwrap_or("");

        let outcome: Result<(String, bool), String> = (|| {
            crate::download::download_file(
                &[download_url.clone()],
                &zip_path,
                expected_sha,
                cancel.clone(),
                Some(cb),
            )?;

            let is_pretrained =
                payload_hints_pretrained(&payload) || pretrained::is_pretrained_zip(&zip_path);
            if is_pretrained {
                let manifest = pretrained::import_zip(
                    &root,
                    &zip_path,
                    pretrained::ImportMeta {
                        name: Some(title.clone()),
                        version: payload.version.clone(),
                        mirafuwa_work_id: Some(work_id),
                        source_url: payload.source_url.clone().or(payload.download_url.clone()),
                        ..Default::default()
                    },
                )?;
                let dest = paths::pretrained_dir(&root).join(&manifest.id);
                Ok((dest.to_string_lossy().into_owned(), true))
            } else {
                let voice_id = format!("mirafuwa-{work_id}");
                let res = crate::store::install_voice_pack_zip(
                    &root,
                    &zip_path,
                    &voice_id,
                    &title,
                    false,
                    None,
                )?;
                let dir_str = res["dir"]
                    .as_str()
                    .map(String::from)
                    .unwrap_or_else(|| paths::models_dir(&root).join(&voice_id).to_string_lossy().into_owned());
                // Persist mirafuwa_work_id & version into voice config.json for installed state + useWork lookup.
                let cfg_path = PathBuf::from(&dir_str).join("config.json");
                let mut cfg: serde_json::Map<String, Value> = fs::read_to_string(&cfg_path)
                    .ok()
                    .and_then(|t| serde_json::from_str::<Value>(&t).ok())
                    .and_then(|v| v.as_object().cloned())
                    .unwrap_or_default();
                cfg.insert("mirafuwa_work_id".into(), json!(work_id));
                if let Some(ref v) = payload.version {
                    cfg.insert("version".into(), json!(v));
                }
                if let Some(ref src) = payload.source_url {
                    cfg.insert("source_url".into(), json!(src));
                }
                let _ = fs::write(
                    &cfg_path,
                    serde_json::to_string_pretty(&Value::Object(cfg)).unwrap_or_default(),
                );
                Ok((dir_str, false))
            }
        })();

        let _ = fs::remove_file(&zip_path);
        active_installs()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&work_id);

        match outcome {
            Ok((installed_path, is_pretrained)) => {
                if is_pretrained {
                    let _ = app_bg.emit("pretrained-changed", json!({ "workId": work_id }));
                } else {
                    let _ = app_bg.emit("voices-changed", json!({ "workId": work_id }));
                }
                push_install_state(
                    &app_bg,
                    &InstalledWorkState {
                        work_id,
                        status: "installed".into(),
                        installed: true,
                        update_available: false,
                        progress: Some(100),
                        version: payload.version,
                        path: Some(installed_path),
                        error: None,
                    },
                );
            }
            Err(err) => {
                push_install_state(
                    &app_bg,
                    &InstalledWorkState {
                        work_id,
                        status: "error".into(),
                        installed: false,
                        update_available: false,
                        progress: None,
                        version: payload.version,
                        path: None,
                        error: Some(err),
                    },
                );
            }
        }
    });

    Ok(json!({ "ok": true }))
}

/// Cancel an active community bridge install (called from host UI DownloadOrb).
#[tauri::command]
pub fn community_bridge_cancel_install(work_id: i64) -> bool {
    if let Some(entry) = active_installs()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&work_id)
    {
        entry.cancel.store(true, Ordering::SeqCst);
        true
    } else {
        false
    }
}

/// List active bridge downloads for host UI DownloadOrb recovery.
#[tauri::command]
pub fn community_bridge_active_installs() -> Value {
    let items: Vec<Value> = active_installs()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .map(|(work_id, item)| {
            json!({
                "workId": work_id,
                "title": item.title,
                "progress": item.progress,
            })
        })
        .collect();
    json!(items)
}

/// Bridge method 3: switch active voice (or open training with base model) for an installed work.
#[tauri::command]
pub fn community_bridge_use_work(
    app: AppHandle,
    state: State<'_, Mutex<AppState>>,
    work_id: i64,
) -> Result<Value, String> {
    let root = root_clone(&state)?;
    if let Some((dir, cfg)) = find_installed_voice_by_work_id(&root, work_id) {
        let Some(pth) = find_pth_in_dir(&dir) else {
            return Ok(json!({ "ok": false, "error": "Voice weights missing on disk." }));
        };
        let name = cfg
            .get("name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .unwrap_or_else(|| {
                dir.file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("voice")
                    .to_string()
            });
        let _ = app.emit(
            "community-use-work",
            json!({
                "workId": work_id,
                "name": name,
                "dir": dir.to_string_lossy(),
                "path": pth.to_string_lossy(),
            }),
        );
        return Ok(json!({ "ok": true }));
    }
    if let Some((manifest, _)) = pretrained::find_by_work_id(&root, work_id) {
        let _ = app.emit(
            "community-use-pretrained",
            json!({
                "workId": work_id,
                "id": manifest.id,
                "sampleRate": manifest.sample_rate,
                "name": manifest.name,
            }),
        );
        return Ok(json!({ "ok": true }));
    }
    Ok(json!({ "ok": false, "error": "Work is not installed locally." }))
}

/// Bridge method 4: take and clear the publish draft staged by the host UI.
#[tauri::command]
pub fn community_bridge_take_publish_draft() -> Value {
    staged_draft()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
        .unwrap_or(Value::Null)
}

/// Bridge method 5: return structured diagnostics + diagnosticId for community help posts.
/// If a help draft was staged before sign-in, preserves `STAGED_HELP` while signed out and
/// uploads the pure-text zip once a valid desktop token is available.
#[tauri::command]
pub async fn community_bridge_diagnostics(
    state: State<'_, Mutex<AppState>>,
) -> Result<Value, String> {
    let peeked = staged_help()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    if let Some(mut draft) = peeked {
        if draft.diagnostic_id.is_some() {
            let _ = staged_help().lock().unwrap_or_else(|e| e.into_inner()).take();
            return Ok(diagnostics_bridge_payload(
                draft.work_id,
                draft.diagnostic_id.as_deref(),
                &draft.summary,
                &draft.summary_markdown,
                &draft.suggested_title,
                &draft.suggested_body,
            ));
        }
        if let Some(token) = crate::community_account::signed_in_token().await {
            if let Some(zip_bytes) = draft.zip_bytes.take() {
                match upload_diagnostic_zip(&token, draft.work_id, zip_bytes).await {
                    Ok(id) => {
                        draft.diagnostic_id = Some(id);
                        let _ = staged_help().lock().unwrap_or_else(|e| e.into_inner()).take();
                    }
                    Err(err) => crate::logging::shell_log!("diagnostic lazy upload failed: {err}"),
                }
            }
        }
        return Ok(diagnostics_bridge_payload(
            draft.work_id,
            draft.diagnostic_id.as_deref(),
            &draft.summary,
            &draft.summary_markdown,
            &draft.suggested_title,
            &draft.suggested_body,
        ));
    }

    let root = root_clone(&state)?;
    let work_id = resolved_hub_work_id();
    let (summary, zip_bytes) = tauri::async_runtime::spawn_blocking(move || {
        let summary = crate::shell_extras::build_diagnostic_summary(&root, None, None, None);
        let zip = crate::shell_extras::build_community_diagnostic_zip(&root, &summary, None, None).ok();
        (summary, zip)
    })
    .await
    .map_err(|e| e.to_string())?;

    let mut diagnostic_id = None;
    if let Some(bytes) = zip_bytes {
        if let Some(token) = crate::community_account::signed_in_token().await {
            match upload_diagnostic_zip(&token, work_id, bytes).await {
                Ok(id) => diagnostic_id = Some(id),
                Err(err) => crate::logging::shell_log!("diagnostic on-demand upload failed: {err}"),
            }
        }
    }
    let summary_markdown = summary.render_markdown();
    let suggested_title = summary.error_title.clone().unwrap_or_default();
    Ok(diagnostics_bridge_payload(
        work_id,
        diagnostic_id.as_deref(),
        &summary,
        &summary_markdown,
        &suggested_title,
        "",
    ))
}

/// Host command: prepare structured diagnostics + pure-text zip, upload immediately if signed in
/// (or stage for post-sign-in upload), and open the embedded Community help composer.
#[tauri::command]
pub async fn community_open_help(
    app: AppHandle,
    state: State<'_, Mutex<AppState>>,
    title: Option<String>,
    description: Option<String>,
    diagnostic: Option<fabric_diagnostics::Diagnostic>,
    feature: Option<String>,
) -> Result<Value, crate::diagnostics::CommandError> {
    let result: Result<Value, String> = async {
        let root = root_clone(&state)?;
        let work_id = resolved_hub_work_id();
        let title_clone = title.clone();
        let desc_clone = description.clone();
        let feat_clone = feature.clone();
        let diag_clone = diagnostic.clone();

        let (summary, zip_bytes) = tauri::async_runtime::spawn_blocking(move || {
            let summary = crate::shell_extras::build_diagnostic_summary(
                &root,
                diag_clone.as_ref(),
                title_clone.as_deref(),
                feat_clone.as_deref(),
            );
            let zip = crate::shell_extras::build_community_diagnostic_zip(
                &root,
                &summary,
                feat_clone.as_deref(),
                desc_clone.as_deref(),
            )?;
            Ok::<_, String>((summary, zip))
        })
        .await
        .map_err(|e| e.to_string())??;

        let summary_markdown = summary.render_markdown();
        let suggested_title = title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(fabric_diagnostics::scrub_text_env)
            .or_else(|| summary.error_title.clone())
            .unwrap_or_default();
        let suggested_body = description
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(fabric_diagnostics::scrub_text_env)
            .unwrap_or_default();

        let mut diagnostic_id = None;
        let mut remaining_zip = Some(zip_bytes);
        let token = crate::community_account::signed_in_token().await;
        if let Some(ref tok) = token {
            if let Some(bytes) = remaining_zip.clone() {
                match upload_diagnostic_zip(tok, work_id, bytes).await {
                    Ok(id) => {
                        diagnostic_id = Some(id);
                        remaining_zip = None;
                    }
                    Err(err) => {
                        crate::logging::shell_log!("diagnostic pre-upload failed: {err}");
                    }
                }
            }
        }

        let help_path = build_help_post_path(work_id, diagnostic_id.as_deref());
        *staged_help().lock().unwrap_or_else(|e| e.into_inner()) = Some(StagedHelpDraft {
            work_id,
            diagnostic_id: diagnostic_id.clone(),
            summary,
            summary_markdown,
            suggested_title,
            suggested_body,
            zip_bytes: remaining_zip,
        });

        let (emit_path, sign_in_next) = if token.is_some() {
            (help_path.clone(), None)
        } else {
            // Anonymous: load the public hub page immediately so the WebView never hits
            // a blank redirected `/auth/sign-in` screen, and hand off native sign-in cleanly.
            (resolve_hub_path().await, Some(help_path.clone()))
        };

        if let Some(main) = app.get_window("main") {
            let _ = main.unminimize();
            let _ = main.show();
            let _ = main.set_focus();
        }
        let _ = app.emit_to(
            "main",
            "open-community-path",
            json!({ "path": emit_path, "signInNext": sign_in_next }),
        );
        Ok(json!({
            "ok": true,
            "path": emit_path,
            "signInNext": sign_in_next,
            "workId": work_id,
            "diagnosticId": diagnostic_id,
        }))
    }
    .await;
    result.map_err(|error| crate::diagnostics::command_error("community_open_help", error))
}

/// Host command: stage a raw `HostPublishDraft` before navigating Community to `/w/new?fromHost=1`.
#[tauri::command]
pub fn community_stage_publish_draft(draft: Value) -> Value {
    *staged_draft().lock().unwrap_or_else(|e| e.into_inner()) = Some(draft);
    json!({ "ok": true })
}

/// Build a `HostPublishDraft` from a local voice directory (including `base_model` -> `basedOn`).
pub fn build_voice_publish_draft(voice_dir: &Path) -> Value {
    let cfg: Value = fs::read_to_string(voice_dir.join("config.json"))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_else(|| json!({}));
    let fallback_name = voice_dir
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("Voice")
        .to_string();
    let title = cfg
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&fallback_name)
        .to_string();
    let sr = cfg
        .get("sample_rate")
        .and_then(Value::as_str)
        .unwrap_or("");
    let mut tags = vec!["RVC".to_string(), "RVC-v2".to_string()];
    if !sr.is_empty() {
        tags.push(sr.to_string());
    }
    let mut based_on = Vec::new();
    if let Some(bm) = cfg.get("base_model").and_then(Value::as_object) {
        let bm_title = bm
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let bm_work_id = bm
            .get("mirafuwa_work_id")
            .or_else(|| bm.get("mirafuwaWorkId"))
            .and_then(Value::as_i64);
        if !bm_title.is_empty() || bm_work_id.is_some() {
            based_on.push(json!({
                "workId": bm_work_id,
                "title": bm_title,
            }));
        }
    }
    json!({
        "kind": "model",
        "title": title,
        "version": cfg.get("version").and_then(Value::as_str).unwrap_or("v1"),
        "summary": cfg.get("description").and_then(Value::as_str).unwrap_or(""),
        "tags": tags,
        "basedOn": based_on,
        "appliesTo": [{ "title": "RVC Fabric" }],
    })
}

/// Host command: stage a single voice for community publishing.
#[tauri::command]
pub fn community_stage_voice_publish(
    state: State<'_, Mutex<AppState>>,
    dir: String,
) -> Result<Value, crate::diagnostics::CommandError> {
    let result: Result<Value, String> = (|| {
        let _root = root_clone(&state)?;
        let p = PathBuf::from(dir.trim());
        let voice_dir = if p.is_file() {
            p.parent().unwrap_or(&p).to_path_buf()
        } else {
            p
        };
        let draft = build_voice_publish_draft(&voice_dir);
        *staged_draft().lock().unwrap_or_else(|e| e.into_inner()) = Some(draft.clone());
        Ok(draft)
    })();
    result.map_err(|error| crate::diagnostics::command_error("community_stage_voice_publish", error))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_sso_and_anonymous_embed_urls() {
        let base = Url::parse("https://www.mirafuwa.com").unwrap();
        let sso = build_embed_url(&base, "/w/42", Some("abc123")).unwrap();
        assert_eq!(
            sso.as_str(),
            "https://www.mirafuwa.com/auth/sso-handoff?code=abc123&embed=rvcf&next=%2Fw%2F42"
        );
        let anon = build_embed_url(&base, "/w/new?fromHost=1", None).unwrap();
        assert_eq!(
            anon.as_str(),
            "https://www.mirafuwa.com/w/new?fromHost=1&embed=rvcf"
        );
    }

    #[test]
    fn staged_publish_draft_is_consumed_once() {
        let draft = json!({ "kind": "model", "title": "Test Voice" });
        community_stage_publish_draft(draft.clone());
        assert_eq!(community_bridge_take_publish_draft(), draft);
        assert_eq!(community_bridge_take_publish_draft(), Value::Null);
    }

    #[test]
    fn builds_voice_draft_with_base_model_lineage() {
        let dir = crate::testutil::scratch("voice-publish-draft");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("config.json"),
            json!({
                "name": "Miku",
                "sample_rate": "48k",
                "base_model": {
                    "id": "ov2-super",
                    "name": "Ov2 Super 48k",
                    "mirafuwa_work_id": 77
                }
            })
            .to_string(),
        )
        .unwrap();
        let draft = build_voice_publish_draft(&dir);
        assert_eq!(draft["title"], "Miku");
        assert_eq!(draft["kind"], "model");
        assert_eq!(draft["basedOn"][0]["workId"], 77);
        assert_eq!(draft["basedOn"][0]["title"], "Ov2 Super 48k");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn fallback_root_is_never_cached_and_refresh_retries_resolution() {
        let mut slot: Option<String> = None;
        cache_resolved_hub_path(&mut slot, "/");
        assert!(slot.is_none());
        cache_resolved_hub_path(&mut slot, "/w/2?tab=related");
        assert_eq!(slot.as_deref(), Some("/w/2?tab=related"));

        assert!(should_reresolve_hub(None, false));
        assert!(!should_reresolve_hub(Some("/"), false));
        assert!(should_reresolve_hub(Some("/"), true));
        assert!(!should_reresolve_hub(Some("/w/2?tab=related"), true));
    }

    #[test]
    fn sanitizes_sign_in_next_and_classifies_navigation_strictly() {
        assert_eq!(sanitize_sign_in_next(None), "/");
        assert_eq!(sanitize_sign_in_next(Some("")), "/");
        assert_eq!(sanitize_sign_in_next(Some("/w/2?tab=related#top")), "/w/2?tab=related#top");
        assert_eq!(sanitize_sign_in_next(Some("//evil.invalid/x")), "/");
        assert_eq!(sanitize_sign_in_next(Some("https://evil.invalid/x")), "/");
        assert_eq!(sanitize_sign_in_next(Some("/\\evil")), "/");
        assert_eq!(sanitize_sign_in_next(Some("/w/2\nfoo")), "/");
        assert_eq!(sanitize_sign_in_next(Some("/auth/sign-in")), "/");
        assert_eq!(sanitize_sign_in_next(Some("/auth/callback?code=1")), "/");
        assert_eq!(sanitize_sign_in_next(Some("/api/site/works")), "/");

        let base = Url::parse("https://www.mirafuwa.com").unwrap();
        assert_eq!(
            classify_community_navigation(&base, &Url::parse("https://www.mirafuwa.com/w/2").unwrap()),
            CommunityNavDecision::Allow
        );
        assert_eq!(
            classify_community_navigation(
                &base,
                &Url::parse("https://www.mirafuwa.com/auth/sign-in?next=%2Fw%2Fnew%3FfromHost%3D1").unwrap()
            ),
            CommunityNavDecision::RequestSignIn("/w/new?fromHost=1".into())
        );
        assert_eq!(
            classify_community_navigation(
                &base,
                &Url::parse("https://www.mirafuwa.com/auth/sign-in?next=https%3A%2F%2Fevil.invalid").unwrap()
            ),
            CommunityNavDecision::RequestSignIn("/".into())
        );
        assert_eq!(
            classify_community_navigation(&base, &Url::parse("https://id.mirafuwa.com/sign-in").unwrap()),
            CommunityNavDecision::OpenExternal
        );
        assert_eq!(
            classify_community_navigation(&base, &Url::parse("https://github.com/login/oauth/authorize").unwrap()),
            CommunityNavDecision::OpenExternal
        );
        assert_eq!(
            classify_community_navigation(&base, &Url::parse("javascript:alert(1)").unwrap()),
            CommunityNavDecision::Block
        );
    }

    #[test]
    fn builds_help_post_paths_and_bridge_payload_contract() {
        assert_eq!(
            parse_diagnostic_upload_id(&json!({ "diagnostic": { "id": "diag_123" } })).as_deref(),
            Some("diag_123")
        );
        assert_eq!(
            parse_diagnostic_upload_id(&json!({ "diagnosticId": "diag_456" })).as_deref(),
            Some("diag_456")
        );
        assert_eq!(
            build_help_post_path(2, None),
            "/p/new?type=question&work=2&fromHost=1"
        );
        assert_eq!(
            build_help_post_path(2, Some("diag_abc123")),
            "/p/new?type=question&work=2&diag=diag_abc123&fromHost=1"
        );
        let summary = fabric_diagnostics::DiagnosticSummary {
            schema_version: 1,
            app_id: "rvc-fabric".into(),
            app_name: "RVC Fabric".into(),
            app_version: "2.0.1".into(),
            os: "Windows 11".into(),
            arch: "x86_64".into(),
            error_code: Some("diag.gpu.oom".into()),
            error_id: Some("1-2-3".into()),
            fingerprint: Some("0123456789abcdef".into()),
            ..Default::default()
        };
        let payload = diagnostics_bridge_payload(
            2,
            Some("diag_abc123"),
            &summary,
            "- RVC Fabric 2.0.1",
            "GPU OOM",
            "Happened during training",
        );
        assert_eq!(payload["workId"], 2);
        assert_eq!(payload["diagnosticId"], "diag_abc123");
        assert_eq!(payload["errorCode"], "diag.gpu.oom");
        assert_eq!(payload["suggestedTitle"], "GPU OOM");
        assert_eq!(payload["suggestedBody"], "Happened during training");
        assert_eq!(payload["summary"]["schemaVersion"], 1);
    }

    #[test]
    fn classifies_auth_gated_paths_accurately() {
        for gated in [
            "/p/new",
            "/p/new?type=question&work=2&fromHost=1",
            "/w/new?fromHost=1",
            "/p/42/edit",
            "/w/2/edit?tab=info",
            "/admin",
            "/admin/users",
            "/m",
            "/m/inbox",
            "/f",
            "/f/following",
            "/auth/sign-in?next=%2Fp%2Fnew",
        ] {
            assert!(is_auth_gated_path(gated), "expected gated: {gated}");
        }
        for public in [
            "/",
            "/w/2",
            "/w/2?tab=related",
            "/p/42",
            "/search?q=rvc",
            "/about",
        ] {
            assert!(!is_auth_gated_path(public), "expected public: {public}");
        }
    }

    #[test]
    fn explicit_path_always_navigates_and_exchanges_sso_for_auth_gated_targets() {
        // Clicking the inbox bell (/m) or re-running the same search must navigate
        // even when last_target_path already equals the requested path.
        assert!(should_navigate_path(true, false, Some("/m"), "/m"));
        assert!(should_navigate_path(true, false, Some("/search?q=rvc"), "/search?q=rvc"));
        assert!(!should_navigate_path(false, false, Some("/m"), "/m"));
        assert!(!should_navigate_path(false, true, Some("/w/2"), "/w/2"));
        assert!(should_navigate_path(false, true, Some("/"), "/w/2"));

        // Explicit navigation to /m with a desktop token when webview wasn't signed in yet exchanges SSO.
        assert!(should_exchange_sso(true, false, false, false, true, "/m"));
        // Already signed in or public path doesn't re-exchange SSO unnecessarily.
        assert!(!should_exchange_sso(true, false, false, true, true, "/m"));
        assert!(!should_exchange_sso(true, false, false, false, true, "/w/2"));
        assert!(!should_exchange_sso(true, false, false, false, false, "/m"));
        // Explicit sign-out never exchanges SSO.
        assert!(!should_exchange_sso(true, true, true, false, true, "/m"));
    }
}
