//! Third-party standard RVC v2 pretrained base model storage, inspection, and resolution.
//!
//! Layout under `User_Data/pretrained/<base_id>/`:
//! - `manifest.json` (schemaVersion = 1)
//! - `<gFile>` (Generator weights)
//! - `<dFile>` (Discriminator weights)

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::paths;

pub const SCHEMA_VERSION: u32 = 1;
pub const ARCH_RVC_V2_HIFIGAN: &str = "rvc-v2-hifigan";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PretrainedManifest {
    pub schema_version: u32,
    pub id: String,
    pub name: String,
    pub sample_rate: String,
    pub arch: String,
    pub f0: bool,
    pub g_file: String,
    pub d_file: String,
    pub g_sha256: String,
    pub d_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mirafuwa_work_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compat_spec: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub license: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportMeta {
    pub name: Option<String>,
    pub author: Option<String>,
    pub version: Option<String>,
    pub mirafuwa_work_id: Option<i64>,
    pub compat_spec: Option<String>,
    pub source_url: Option<String>,
    pub license: Option<String>,
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct ResolvedPretrained {
    pub id: String,
    pub name: String,
    pub sample_rate: String,
    pub spec: String,
    pub g_path: PathBuf,
    pub d_path: PathBuf,
    pub mirafuwa_work_id: Option<i64>,
    pub g_sha256: Option<String>,
    pub official: bool,
}

impl ResolvedPretrained {
    pub fn meta_json(&self) -> Value {
        let mut obj = serde_json::Map::new();
        obj.insert("id".into(), json!(self.id));
        obj.insert("name".into(), json!(self.name));
        obj.insert("spec".into(), json!(self.spec));
        if let Some(work_id) = self.mirafuwa_work_id {
            obj.insert("mirafuwa_work_id".into(), json!(work_id));
        }
        if let Some(ref sha) = self.g_sha256 {
            obj.insert("g_sha256".into(), json!(sha));
        }
        Value::Object(obj)
    }
}

#[derive(Debug, Deserialize)]
struct InspectOutput {
    ok: bool,
    sample_rate: Option<String>,
    arch: Option<String>,
    error_code: Option<String>,
    error: Option<String>,
}

pub fn official_id(sr: &str) -> String {
    format!("official-rvc-v2-{sr}")
}

pub fn is_official_id(id: &str) -> bool {
    matches!(
        id,
        "official-rvc-v2-32k" | "official-rvc-v2-40k" | "official-rvc-v2-48k"
    )
}

pub fn valid_base_id(id: &str) -> bool {
    let trimmed = id.trim();
    !trimmed.is_empty()
        && trimmed.len() <= 80
        && !matches!(trimmed, "." | "..")
        && !trimmed.starts_with('.')
        && trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
}

fn safe_filename(name: &str) -> Result<String, String> {
    let base = Path::new(name)
        .file_name()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .unwrap_or("");
    if base.is_empty() || matches!(base, "." | "..") || base.contains(['/', '\\', ':', '\0']) {
        return Err("底模文件名无效。".into());
    }
    Ok(base.to_string())
}

fn slugify(raw: &str, fallback_hex: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !out.is_empty() && !last_dash {
            out.push('-');
            last_dash = true;
        }
        if out.len() >= 48 {
            break;
        }
    }
    let out = out.trim_matches('-').to_string();
    if out.is_empty() {
        format!("custom-{}", &fallback_hex[..fallback_hex.len().min(8)])
    } else {
        out
    }
}

fn unique_base_id(root: &Path, preferred: &str, g_sha256: &str) -> String {
    let base_root = paths::pretrained_dir(root);
    let candidate = slugify(preferred, g_sha256);
    let mut id = if is_official_id(&candidate) {
        format!("custom-{candidate}")
    } else {
        candidate.clone()
    };
    if !base_root.join(&id).exists() {
        return id;
    }
    let short = &g_sha256[..g_sha256.len().min(8)];
    id = format!("{candidate}-{short}");
    let mut n = 2u32;
    while base_root.join(&id).exists() {
        id = format!("{candidate}-{short}-{n}");
        n += 1;
    }
    id
}

fn dir_size(dir: &Path) -> u64 {
    let Ok(rd) = fs::read_dir(dir) else {
        return 0;
    };
    rd.flatten()
        .map(|e| {
            let p = e.path();
            if p.is_dir() {
                dir_size(&p)
            } else {
                p.metadata().map(|m| m.len()).unwrap_or(0)
            }
        })
        .sum()
}

/// Read all valid third-party manifests from `User_Data/pretrained/`.
pub fn list_manifests(root: &Path) -> Vec<(PretrainedManifest, PathBuf, PathBuf, u64)> {
    let dir = paths::pretrained_dir(root);
    let Ok(rd) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in rd.flatten() {
        let p = entry.path();
        if !p.is_dir() {
            continue;
        }
        let Some(folder_name) = p.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if folder_name.starts_with('.') || !valid_base_id(folder_name) {
            continue;
        }
        let manifest_path = p.join("manifest.json");
        let Ok(text) = fs::read_to_string(&manifest_path) else {
            continue;
        };
        let Ok(mut m) = serde_json::from_str::<PretrainedManifest>(&text) else {
            continue;
        };
        if m.id.is_empty() {
            m.id = folder_name.to_string();
        }
        if !crate::train::SAMPLE_RATES.contains(&m.sample_rate.as_str()) {
            continue;
        }
        let (Ok(gf), Ok(df)) = (safe_filename(&m.g_file), safe_filename(&m.d_file)) else {
            continue;
        };
        let g_path = p.join(&gf);
        let d_path = p.join(&df);
        if !g_path.is_file() || !d_path.is_file() {
            continue;
        }
        let size = dir_size(&p);
        out.push((m, g_path, d_path, size));
    }
    out.sort_by(|a, b| {
        a.0.sample_rate
            .cmp(&b.0.sample_rate)
            .then_with(|| a.0.name.to_lowercase().cmp(&b.0.name.to_lowercase()))
            .then_with(|| a.0.id.cmp(&b.0.id))
    });
    out
}

pub fn list_json(root: &Path) -> Value {
    let official: Vec<Value> = crate::train::SAMPLE_RATES
        .iter()
        .map(|sr| {
            json!({
                "id": official_id(sr),
                "name": format!("RVC v2 {sr}"),
                "sampleRate": sr,
                "arch": ARCH_RVC_V2_HIFIGAN,
                "f0": true,
                "official": true,
                "ready": crate::train::pretrained_ready(root, sr),
            })
        })
        .collect();
    let items: Vec<Value> = list_manifests(root)
        .into_iter()
        .map(|(m, g_path, d_path, size)| {
            let mut v = serde_json::to_value(&m).unwrap_or_else(|_| json!({}));
            if let Some(obj) = v.as_object_mut() {
                obj.insert("sizeBytes".into(), json!(size));
                obj.insert("gPath".into(), json!(g_path.to_string_lossy()));
                obj.insert("dPath".into(), json!(d_path.to_string_lossy()));
                obj.insert("official".into(), json!(false));
                obj.insert("ready".into(), json!(true));
            }
            v
        })
        .collect();
    json!({
        "official": official,
        "items": items,
    })
}

/// Find an already-installed base model by its Mirafuwa work ID.
pub fn find_by_work_id(root: &Path, work_id: i64) -> Option<(PretrainedManifest, PathBuf)> {
    list_manifests(root)
        .into_iter()
        .find(|(m, _, _, _)| m.mirafuwa_work_id == Some(work_id))
        .map(|(m, g_path, _, _)| {
            let dir = g_path.parent().unwrap_or(&g_path).to_path_buf();
            (m, dir)
        })
}

/// Resolve a base model ID (or default official base model for `sr`) into verified G & D paths.
pub fn resolve(
    root: &Path,
    sr: &str,
    pretrained_id: Option<&str>,
) -> Result<ResolvedPretrained, String> {
    if !crate::train::SAMPLE_RATES.contains(&sr) {
        return Err(crate::i18n::te("s.ab1660b1a1", &sr));
    }
    let off = official_id(sr);
    let requested = pretrained_id.map(str::trim).filter(|s| !s.is_empty());
    if requested.is_none() || requested == Some(off.as_str()) {
        if !crate::train::pretrained_ready(root, sr) {
            return Err(crate::i18n::te("s.c7a9f88925", &sr));
        }
        let dir = root.join("assets").join("pretrained_v2");
        return Ok(ResolvedPretrained {
            id: off,
            name: format!("RVC v2 {sr}"),
            sample_rate: sr.to_string(),
            spec: format!("{ARCH_RVC_V2_HIFIGAN}-{sr}"),
            g_path: dir.join(format!("f0G{sr}.pth")),
            d_path: dir.join(format!("f0D{sr}.pth")),
            mirafuwa_work_id: None,
            g_sha256: None,
            official: true,
        });
    }
    let id = requested.unwrap();
    if !valid_base_id(id) {
        return Err(format!("无效的底模标识：{id}"));
    }
    let found = list_manifests(root)
        .into_iter()
        .find(|(m, _, _, _)| m.id == id)
        .ok_or_else(|| format!("找不到已安装的训练底模：{id}"))?;
    let (m, g_path, d_path, _) = found;
    if m.sample_rate != sr {
        return Err(format!(
            "底模「{}」采样率为 {}，与当前所选采样率 {} 不一致。",
            m.name, m.sample_rate, sr
        ));
    }
    Ok(ResolvedPretrained {
        id: m.id,
        name: m.name,
        sample_rate: m.sample_rate.clone(),
        spec: m
            .compat_spec
            .unwrap_or_else(|| format!("{}-{}", m.arch, m.sample_rate)),
        g_path,
        d_path,
        mirafuwa_work_id: m.mirafuwa_work_id,
        g_sha256: Some(m.g_sha256),
        official: false,
    })
}

fn inspect_pair(root: &Path, g_path: &Path, d_path: &Path) -> Result<InspectOutput, String> {
    let py = paths::runtime_python(root).ok_or_else(|| crate::i18n::t("s.dc92f52f68"))?;
    let script = root.join("tools").join("pretrained_inspect.py");
    if !script.is_file() {
        return Err("缺少底模校验脚本 tools/pretrained_inspect.py。".into());
    }
    let mut cmd = Command::new(&py);
    cmd.arg(&script)
        .arg(g_path)
        .arg(d_path)
        .current_dir(root)
        .envs(crate::worker::env_for_runtime(root))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let output = cmd
        .output()
        .map_err(|e| format!("无法启动底模预检：{e}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let last_json = stdout
        .lines()
        .rev()
        .find(|line| line.trim_start().starts_with('{'))
        .unwrap_or("");
    let parsed: InspectOutput = serde_json::from_str(last_json).map_err(|_| {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr.lines().last().unwrap_or(stdout.trim());
        format!("底模安全预检未能返回有效结果：{detail}")
    })?;
    Ok(parsed)
}

fn default_name_from_g(g_path: &Path, sr: &str) -> String {
    let stem = g_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("pretrained")
        .trim();
    let cleaned = stem
        .strip_prefix("f0G")
        .or_else(|| stem.strip_prefix("G_"))
        .or_else(|| stem.strip_prefix("G-"))
        .unwrap_or(stem)
        .trim_matches(|c: char| c == '_' || c == '-' || c.is_whitespace());
    if cleaned.is_empty() || cleaned.eq_ignore_ascii_case(sr) {
        format!("Custom RVC v2 {sr}")
    } else {
        cleaned.to_string()
    }
}

fn install_checked_pair(
    root: &Path,
    g_src: &Path,
    d_src: &Path,
    meta: ImportMeta,
) -> Result<PretrainedManifest, String> {
    if !g_src.is_file() {
        return Err(format!("找不到 G 权重文件：{}", g_src.display()));
    }
    if !d_src.is_file() {
        return Err(format!("找不到 D 权重文件：{}", d_src.display()));
    }
    let mut g_path = g_src;
    let mut d_path = d_src;
    let mut report = inspect_pair(root, g_path, d_path)?;
    if !report.ok && report.error_code.as_deref() == Some("gd_swapped") {
        std::mem::swap(&mut g_path, &mut d_path);
        report = inspect_pair(root, g_path, d_path)?;
    }
    if !report.ok {
        return Err(report
            .error
            .unwrap_or_else(|| "底模与标准 RVC v2 训练流程不兼容。".into()));
    }
    let sr = report
        .sample_rate
        .filter(|s| crate::train::SAMPLE_RATES.contains(&s.as_str()))
        .ok_or_else(|| "底模采样率不在支持范围内（仅支持 32k / 40k / 48k）。".to_string())?;
    let arch = report.arch.unwrap_or_else(|| ARCH_RVC_V2_HIFIGAN.into());

    let g_sha256 = crate::download::file_sha256(g_path)?;
    let d_sha256 = crate::download::file_sha256(d_path)?;

    // Reuse existing slot if re-importing the same Mirafuwa work ID.
    let existing_id = meta
        .mirafuwa_work_id
        .and_then(|wid| find_by_work_id(root, wid).map(|(m, _)| m.id));

    let name = meta
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or_else(|| default_name_from_g(g_path, &sr));

    let id = existing_id.unwrap_or_else(|| {
        let seed = meta
            .mirafuwa_work_id
            .map(|w| format!("mirafuwa-{w}"))
            .unwrap_or_else(|| name.clone());
        unique_base_id(root, &seed, &g_sha256)
    });

    let g_file = safe_filename(
        g_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("G.pth"),
    )?;
    let mut d_file = safe_filename(
        d_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("D.pth"),
    )?;
    if d_file.eq_ignore_ascii_case(&g_file) {
        d_file = format!("D_{d_file}");
    }

    let base_root = paths::pretrained_dir(root);
    fs::create_dir_all(&base_root).map_err(|e| e.to_string())?;
    let stage = base_root.join(format!(
        ".stage-{}-{}",
        id,
        chrono::Utc::now().timestamp_millis()
    ));
    fs::create_dir_all(&stage).map_err(|e| e.to_string())?;

    let manifest = PretrainedManifest {
        schema_version: SCHEMA_VERSION,
        id: id.clone(),
        name,
        sample_rate: sr.clone(),
        arch: arch.clone(),
        f0: true,
        g_file: g_file.clone(),
        d_file: d_file.clone(),
        g_sha256,
        d_sha256,
        author: meta.author.filter(|s| !s.trim().is_empty()),
        version: meta.version.filter(|s| !s.trim().is_empty()),
        mirafuwa_work_id: meta.mirafuwa_work_id,
        compat_spec: Some(
            meta.compat_spec
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| format!("{arch}-{sr}")),
        ),
        source_url: meta.source_url.filter(|s| !s.trim().is_empty()),
        license: meta.license.filter(|s| !s.trim().is_empty()),
    };

    let write_result = (|| -> Result<(), String> {
        fs::copy(g_path, stage.join(&g_file)).map_err(|e| format!("复制 G 权重失败：{e}"))?;
        fs::copy(d_path, stage.join(&d_file)).map_err(|e| format!("复制 D 权重失败：{e}"))?;
        let text = serde_json::to_string_pretty(&manifest).map_err(|e| e.to_string())?;
        fs::write(stage.join("manifest.json"), text).map_err(|e| e.to_string())?;
        let dest = base_root.join(&id);
        if dest.exists() {
            fs::remove_dir_all(&dest).map_err(|e| e.to_string())?;
        }
        fs::rename(&stage, &dest).map_err(|e| e.to_string())?;
        Ok(())
    })();

    if let Err(err) = write_result {
        let _ = fs::remove_dir_all(&stage);
        return Err(err);
    }

    crate::logging::shell_log!(
        "pretrained imported: id={} name={} sr={}",
        manifest.id,
        manifest.name,
        manifest.sample_rate
    );
    Ok(manifest)
}

pub fn import_files(
    root: &Path,
    g_path: &str,
    d_path: &str,
    name: Option<String>,
) -> Result<PretrainedManifest, String> {
    install_checked_pair(
        root,
        Path::new(g_path.trim()),
        Path::new(d_path.trim()),
        ImportMeta {
            name,
            ..Default::default()
        },
    )
}

fn classify_gd_name(name: &str) -> Option<char> {
    let base = Path::new(name)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(name);
    let stem = base.strip_suffix(".pth").or_else(|| base.strip_suffix(".PTH")).unwrap_or(base);
    let lower = stem.to_ascii_lowercase();
    let is_g = lower.starts_with("f0g")
        || lower.starts_with("g_")
        || lower.starts_with("g-")
        || lower.starts_with("g48")
        || lower.starts_with("g40")
        || lower.starts_with("g32")
        || lower == "g"
        || lower.ends_with("_g")
        || lower.ends_with("-g")
        || lower.contains("generator");
    let is_d = lower.starts_with("f0d")
        || lower.starts_with("d_")
        || lower.starts_with("d-")
        || lower.starts_with("d48")
        || lower.starts_with("d40")
        || lower.starts_with("d32")
        || lower == "d"
        || lower.ends_with("_d")
        || lower.ends_with("-d")
        || lower.contains("discriminator");
    match (is_g, is_d) {
        (true, false) => Some('G'),
        (false, true) => Some('D'),
        _ => None,
    }
}

/// Detect whether a ZIP archive looks like a pretrained base model package (G + D weights).
pub fn is_pretrained_zip(zip_path: &Path) -> bool {
    let Ok(file) = fs::File::open(zip_path) else {
        return false;
    };
    let Ok(mut zip) = zip::ZipArchive::new(file) else {
        return false;
    };
    let mut pth_names = Vec::new();
    let mut has_pretrained_manifest = false;
    for i in 0..zip.len() {
        let Ok(mut entry) = zip.by_index(i) else {
            continue;
        };
        if entry.is_dir() {
            continue;
        }
        let name = entry.name().to_string();
        let lower = name.to_ascii_lowercase();
        if lower.ends_with(".pth") {
            pth_names.push(name);
        } else if lower == "manifest.json" || lower.ends_with("/manifest.json") {
            let mut text = String::new();
            if entry.by_ref().take(65_536).read_to_string(&mut text).is_ok() {
                if let Ok(v) = serde_json::from_str::<Value>(&text) {
                    if v.get("gFile").is_some() && v.get("dFile").is_some() {
                        has_pretrained_manifest = true;
                    }
                }
            }
        }
    }
    if has_pretrained_manifest {
        return true;
    }
    if pth_names.len() == 2 {
        let roles: Vec<Option<char>> = pth_names.iter().map(|n| classify_gd_name(n)).collect();
        if roles.contains(&Some('G')) && roles.contains(&Some('D')) {
            return true;
        }
    }
    false
}

pub fn import_zip(
    root: &Path,
    zip_path: &Path,
    mut meta: ImportMeta,
) -> Result<PretrainedManifest, String> {
    let file = fs::File::open(zip_path).map_err(|e| format!("无法打开底模压缩包：{e}"))?;
    let mut zip = zip::ZipArchive::new(file).map_err(|e| format!("无效的 ZIP 压缩包：{e}"))?;
    let limits = crate::extract::ArchiveLimits::default();
    if zip.len() > limits.entries {
        return Err(crate::i18n::t("s.archiveEntryCountLimit"));
    }

    let mut pth_entries: Vec<(usize, String)> = Vec::new();
    let mut zip_manifest: Option<Value> = None;

    for idx in 0..zip.len() {
        let mut entry = zip.by_index(idx).map_err(|e| e.to_string())?;
        if entry.enclosed_name().is_none() {
            return Err("底模压缩包内包含不安全路径。".into());
        }
        if entry.is_dir() {
            continue;
        }
        let name = entry.name().to_string();
        let lower = name.to_ascii_lowercase();
        if lower.ends_with(".pth") {
            pth_entries.push((idx, name));
        } else if (lower == "manifest.json" || lower.ends_with("/manifest.json"))
            && zip_manifest.is_none()
        {
            let mut text = String::new();
            if entry.by_ref().take(128 * 1024).read_to_string(&mut text).is_ok() {
                zip_manifest = serde_json::from_str::<Value>(&text).ok();
            }
        }
    }

    if pth_entries.len() < 2 {
        return Err("底模压缩包内必须同时包含 G 和 D 两份 .pth 权重文件。".into());
    }

    // Resolve G and D entries: prefer embedded manifest.json, then filename heuristic, then first two.
    let mut g_idx: Option<(usize, String)> = None;
    let mut d_idx: Option<(usize, String)> = None;

    if let Some(ref zm) = zip_manifest {
        if meta.name.is_none() {
            meta.name = zm.get("name").and_then(Value::as_str).map(String::from);
        }
        if meta.author.is_none() {
            meta.author = zm.get("author").and_then(Value::as_str).map(String::from);
        }
        if meta.version.is_none() {
            meta.version = zm.get("version").and_then(Value::as_str).map(String::from);
        }
        if meta.license.is_none() {
            meta.license = zm.get("license").and_then(Value::as_str).map(String::from);
        }
        if let (Some(gf), Some(df)) = (
            zm.get("gFile").and_then(Value::as_str),
            zm.get("dFile").and_then(Value::as_str),
        ) {
            g_idx = pth_entries
                .iter()
                .find(|(_, n)| n.ends_with(gf))
                .cloned();
            d_idx = pth_entries
                .iter()
                .find(|(_, n)| n.ends_with(df))
                .cloned();
        }
    }

    if g_idx.is_none() || d_idx.is_none() {
        for item in &pth_entries {
            match classify_gd_name(&item.1) {
                Some('G') if g_idx.is_none() => g_idx = Some(item.clone()),
                Some('D') if d_idx.is_none() => d_idx = Some(item.clone()),
                _ => {}
            }
        }
    }
    if g_idx.is_none() || d_idx.is_none() {
        if pth_entries.len() == 2 {
            g_idx = Some(pth_entries[0].clone());
            d_idx = Some(pth_entries[1].clone());
        } else {
            return Err("压缩包中存在多个 .pth 文件且无法自动区分 G/D 权重，请解压后手动选择 G 与 D 文件导入。".into());
        }
    }

    let (g_entry_idx, g_entry_name) = g_idx.unwrap();
    let (d_entry_idx, d_entry_name) = d_idx.unwrap();

    let tmp_dir = paths::update_cache(root).join(format!(
        "pretrained-zip-{}",
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
    ));
    fs::create_dir_all(&tmp_dir).map_err(|e| e.to_string())?;

    let result = (|| -> Result<PretrainedManifest, String> {
        let g_file_name = safe_filename(&g_entry_name)?;
        let mut d_file_name = safe_filename(&d_entry_name)?;
        if d_file_name.eq_ignore_ascii_case(&g_file_name) {
            d_file_name = format!("D_{d_file_name}");
        }
        let g_tmp = tmp_dir.join(&g_file_name);
        let d_tmp = tmp_dir.join(&d_file_name);
        {
            let mut src = zip.by_index(g_entry_idx).map_err(|e| e.to_string())?;
            let mut dst = fs::File::create(&g_tmp).map_err(|e| e.to_string())?;
            std::io::copy(&mut src, &mut dst).map_err(|e| e.to_string())?;
        }
        {
            let mut src = zip.by_index(d_entry_idx).map_err(|e| e.to_string())?;
            let mut dst = fs::File::create(&d_tmp).map_err(|e| e.to_string())?;
            std::io::copy(&mut src, &mut dst).map_err(|e| e.to_string())?;
        }
        if meta.name.is_none() {
            if let Some(stem) = zip_path.file_stem().and_then(|s| s.to_str()) {
                if !stem.trim().is_empty() {
                    meta.name = Some(stem.trim().to_string());
                }
            }
        }
        install_checked_pair(root, &g_tmp, &d_tmp, meta)
    })();

    let _ = fs::remove_dir_all(&tmp_dir);
    result
}

pub fn remove(root: &Path, id: &str) -> Result<u64, String> {
    if crate::train::busy() {
        return Err("正在训练中，无法移除训练底模。".into());
    }
    let id = id.trim();
    if !valid_base_id(id) || is_official_id(id) {
        return Err(format!("无法移除该底模：{id}"));
    }
    let target = paths::pretrained_dir(root).join(id);
    if !target.is_dir() {
        return Err(format!("底模不存在：{id}"));
    }
    let freed = dir_size(&target);
    fs::remove_dir_all(&target).map_err(|e| format!("移除底模失败：{e}"))?;
    crate::logging::shell_log!("pretrained removed: id={} freed={} bytes", id, freed);
    Ok(freed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_custom_manifest_and_rejects_sr_mismatch() {
        let root = crate::testutil::scratch("pretrained-resolve");
        let _ = fs::remove_dir_all(&root);
        let dir = paths::pretrained_dir(&root).join("ov2-super");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("f0Ov2Super40kG.pth"), b"g-bytes").unwrap();
        fs::write(dir.join("f0Ov2Super40kD.pth"), b"d-bytes").unwrap();
        let manifest = PretrainedManifest {
            schema_version: 1,
            id: "ov2-super".into(),
            name: "Ov2 Super 40k".into(),
            sample_rate: "40k".into(),
            arch: ARCH_RVC_V2_HIFIGAN.into(),
            f0: true,
            g_file: "f0Ov2Super40kG.pth".into(),
            d_file: "f0Ov2Super40kD.pth".into(),
            g_sha256: "a".repeat(64),
            d_sha256: "b".repeat(64),
            author: Some("tester".into()),
            version: Some("1.0".into()),
            mirafuwa_work_id: Some(42),
            compat_spec: Some("rvc-v2-hifigan-40k".into()),
            source_url: None,
            license: None,
        };
        fs::write(
            dir.join("manifest.json"),
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();

        let ok = resolve(&root, "40k", Some("ov2-super")).unwrap();
        assert_eq!(ok.id, "ov2-super");
        assert_eq!(ok.mirafuwa_work_id, Some(42));
        assert!(ok.g_path.ends_with("f0Ov2Super40kG.pth"));
        assert!(resolve(&root, "48k", Some("ov2-super")).is_err());

        let listed = list_json(&root);
        assert_eq!(listed["items"].as_array().unwrap().len(), 1);
        assert!(find_by_work_id(&root, 42).is_some());

        let freed = remove(&root, "ov2-super").unwrap();
        assert!(freed > 0);
        assert!(list_manifests(&root).is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn classifies_common_gd_names() {
        assert_eq!(classify_gd_name("f0G48k.pth"), Some('G'));
        assert_eq!(classify_gd_name("f0D48k.pth"), Some('D'));
        assert_eq!(classify_gd_name("Ov2Super_G.pth"), Some('G'));
        assert_eq!(classify_gd_name("Ov2Super_D.pth"), Some('D'));
        assert_eq!(classify_gd_name("my_voice.pth"), None);
    }
}
