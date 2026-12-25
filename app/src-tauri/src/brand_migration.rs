//! Pre-WebView2 data directory migration from `com.turingmirror.rvcfabric.<hash>`
//! to `com.mirafuwa.rvcfabric.<hash>`.
//!
//! Must run in `lib.rs::run()` BEFORE `tauri::Builder::default()` initializes
//! WebView2 so existing UI settings, drafts, and localStorage survive the
//! 1.9.x -> 2.0.0 brand switch seamlessly.

use sha2::{Digest, Sha256};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const LEGACY_PRODUCT_ID: &str = "com.turingmirror.rvcfabric";
pub const NEW_PRODUCT_ID: &str = "com.mirafuwa.rvcfabric";

const RENAME_MAX_ATTEMPTS: usize = 5;
const RENAME_RETRY_DELAY: Duration = Duration::from_millis(150);

fn is_transient_rename_error(err: &io::Error) -> bool {
    err.kind() == io::ErrorKind::PermissionDenied
        || matches!(err.raw_os_error(), Some(5 | 32 | 33))
}

fn rename_with_retry(src: &Path, dst: &Path) -> io::Result<()> {
    for attempt in 0..RENAME_MAX_ATTEMPTS {
        match fs::rename(src, dst) {
            Ok(()) => return Ok(()),
            Err(err)
                if attempt + 1 < RENAME_MAX_ATTEMPTS && is_transient_rename_error(&err) =>
            {
                std::thread::sleep(RENAME_RETRY_DELAY);
            }
            Err(err) => return Err(err),
        }
    }
    unreachable!("RENAME_MAX_ATTEMPTS is non-zero")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MigrationOutcome {
    NoLegacyDir,
    TargetAlreadyPopulated,
    MigratedByRename,
    MigratedByCopy,
    Failed(String),
}

/// Computes the 24-char install hash using the exact same formula as
/// `mirafuwa_app_protocol::discovery::Installation::new`.
pub fn install_id_for(product_id: &str, channel: &str, executable: &Path) -> String {
    let path = executable.to_string_lossy().to_string();
    let normalized = if cfg!(windows) {
        path.to_lowercase()
    } else {
        path
    };
    let identity = format!("{product_id}:{channel}:{normalized}");
    hex::encode(Sha256::digest(identity.as_bytes()))[..24].to_owned()
}

pub fn webview_data_dir_name(product_id: &str, channel: &str, executable: &Path) -> String {
    format!(
        "{product_id}.{}",
        install_id_for(product_id, channel, executable)
    )
}

fn default_webview_base_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
    }
    #[cfg(target_os = "macos")]
    {
        std::env::var_os("HOME")
            .map(|h| PathBuf::from(h).join("Library").join("Application Support"))
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local").join("share"))
            })
    }
}

fn is_empty_dir(path: &Path) -> bool {
    fs::read_dir(path)
        .map(|mut rd| rd.next().is_none())
        .unwrap_or(false)
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        let meta = fs::symlink_metadata(&src_path)?;
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.file_type().is_dir() {
            copy_dir_recursive(&src_path, &dst_path)?;
        } else if meta.file_type().is_file() {
            fs::copy(&src_path, &dst_path)?;
        }
    }
    Ok(())
}

/// Safely migrates the legacy WebView2 data directory under `base_dir` to the
/// new Mirafuwa identifier directory. Never overwrites a populated target.
pub fn migrate_webview_data_dir_in(
    base_dir: &Path,
    channel: &str,
    executable: &Path,
) -> MigrationOutcome {
    let legacy_dir = base_dir.join(webview_data_dir_name(LEGACY_PRODUCT_ID, channel, executable));
    let target_dir = base_dir.join(webview_data_dir_name(NEW_PRODUCT_ID, channel, executable));

    if legacy_dir == target_dir {
        return MigrationOutcome::NoLegacyDir;
    }

    let legacy_meta = match fs::symlink_metadata(&legacy_dir) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return MigrationOutcome::NoLegacyDir,
        Err(err) => return MigrationOutcome::Failed(format!("stat legacy dir: {err}")),
    };
    if legacy_meta.file_type().is_symlink() || !legacy_meta.file_type().is_dir() {
        return MigrationOutcome::NoLegacyDir;
    }

    match fs::symlink_metadata(&target_dir) {
        Ok(target_meta) => {
            if target_meta.file_type().is_dir() && is_empty_dir(&target_dir) {
                if let Err(err) = fs::remove_dir(&target_dir) {
                    return MigrationOutcome::Failed(format!("remove empty target dir: {err}"));
                }
            } else {
                return MigrationOutcome::TargetAlreadyPopulated;
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return MigrationOutcome::Failed(format!("stat target dir: {err}")),
    }

    if rename_with_retry(&legacy_dir, &target_dir).is_ok() {
        return MigrationOutcome::MigratedByRename;
    }

    let staging = base_dir.join(format!(
        ".mirafuwa-webview-migrate-{}-{}",
        std::process::id(),
        install_id_for(NEW_PRODUCT_ID, channel, executable)
    ));
    let _ = fs::remove_dir_all(&staging);
    if let Err(err) = copy_dir_recursive(&legacy_dir, &staging) {
        let _ = fs::remove_dir_all(&staging);
        return MigrationOutcome::Failed(format!("copy legacy dir: {err}"));
    }
    if let Err(err) = fs::rename(&staging, &target_dir) {
        let _ = fs::remove_dir_all(&staging);
        return MigrationOutcome::Failed(format!("commit staged dir: {err}"));
    }
    let _ = fs::remove_dir_all(&legacy_dir);
    MigrationOutcome::MigratedByCopy
}

/// Entry point called during startup before WebView2 initialization.
pub fn migrate_webview_data_dir(channel: &str, executable: &Path) -> MigrationOutcome {
    let Some(base_dir) = default_webview_base_dir() else {
        return MigrationOutcome::NoLegacyDir;
    };
    migrate_webview_data_dir_in(&base_dir, channel, executable)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mirafuwa_app_protocol::discovery::Installation;

    #[test]
    fn install_id_matches_protocol_installation_formula() {
        let exe = PathBuf::from(r"D:\Custom\RVC Fabric\RVC Fabric.exe");
        let manifest = crate::local_api::manifest();
        let installation = Installation::new(
            manifest.clone(),
            exe.clone(),
            PathBuf::from(r"D:\Custom\RVC Fabric"),
            None,
        );
        let new_id = install_id_for(NEW_PRODUCT_ID, &manifest.channel, &exe);
        let legacy_id = install_id_for(LEGACY_PRODUCT_ID, &manifest.channel, &exe);

        assert_eq!(new_id, installation.install_id);
        assert_eq!(legacy_id.len(), 24);
        assert!(legacy_id.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(new_id, legacy_id);

        #[cfg(windows)]
        {
            let upper = PathBuf::from(r"d:\custom\rvc fabric\rvc fabric.exe");
            assert_eq!(
                install_id_for(LEGACY_PRODUCT_ID, &manifest.channel, &upper),
                legacy_id
            );
        }
    }

    #[test]
    fn migrates_legacy_webview_dir_when_target_absent() {
        let base = crate::testutil::scratch("webview-migrate-rename");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();

        let exe = PathBuf::from(r"D:\Custom\RVC Fabric\RVC Fabric.exe");
        let legacy_dir = base.join(webview_data_dir_name(LEGACY_PRODUCT_ID, "neptune", &exe));
        let target_dir = base.join(webview_data_dir_name(NEW_PRODUCT_ID, "neptune", &exe));
        let storage_file = legacy_dir
            .join("EBWebView")
            .join("Default")
            .join("Local Storage")
            .join("000003.log");
        fs::create_dir_all(storage_file.parent().unwrap()).unwrap();
        fs::write(&storage_file, b"saved-ui-state").unwrap();

        let outcome = migrate_webview_data_dir_in(&base, "neptune", &exe);
        assert_eq!(outcome, MigrationOutcome::MigratedByRename);
        assert!(!legacy_dir.exists());
        assert_eq!(
            fs::read(
                target_dir
                    .join("EBWebView")
                    .join("Default")
                    .join("Local Storage")
                    .join("000003.log")
            )
            .unwrap(),
            b"saved-ui-state"
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn skips_non_destructively_when_target_already_exists() {
        let base = crate::testutil::scratch("webview-migrate-skip");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();

        let exe = PathBuf::from(r"D:\Custom\RVC Fabric\RVC Fabric.exe");
        let legacy_dir = base.join(webview_data_dir_name(LEGACY_PRODUCT_ID, "neptune", &exe));
        let target_dir = base.join(webview_data_dir_name(NEW_PRODUCT_ID, "neptune", &exe));
        fs::create_dir_all(&legacy_dir).unwrap();
        fs::create_dir_all(&target_dir).unwrap();
        fs::write(legacy_dir.join("old.dat"), b"old").unwrap();
        fs::write(target_dir.join("new.dat"), b"new").unwrap();

        let outcome = migrate_webview_data_dir_in(&base, "neptune", &exe);
        assert_eq!(outcome, MigrationOutcome::TargetAlreadyPopulated);
        assert_eq!(fs::read(legacy_dir.join("old.dat")).unwrap(), b"old");
        assert_eq!(fs::read(target_dir.join("new.dat")).unwrap(), b"new");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn replaces_empty_target_dir_with_legacy_dir() {
        let base = crate::testutil::scratch("webview-migrate-empty-target");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();

        let exe = PathBuf::from(r"D:\Custom\RVC Fabric\RVC Fabric.exe");
        let legacy_dir = base.join(webview_data_dir_name(LEGACY_PRODUCT_ID, "neptune", &exe));
        let target_dir = base.join(webview_data_dir_name(NEW_PRODUCT_ID, "neptune", &exe));
        fs::create_dir_all(&legacy_dir).unwrap();
        fs::create_dir_all(&target_dir).unwrap();
        fs::write(legacy_dir.join("prefs.json"), b"{\"ok\":true}").unwrap();

        let outcome = migrate_webview_data_dir_in(&base, "neptune", &exe);
        assert_eq!(outcome, MigrationOutcome::MigratedByRename);
        assert!(!legacy_dir.exists());
        assert_eq!(
            fs::read(target_dir.join("prefs.json")).unwrap(),
            b"{\"ok\":true}"
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn noop_when_legacy_dir_is_missing() {
        let base = crate::testutil::scratch("webview-migrate-noop");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();

        let exe = PathBuf::from(r"D:\Custom\RVC Fabric\RVC Fabric.exe");
        let target_dir = base.join(webview_data_dir_name(NEW_PRODUCT_ID, "neptune", &exe));

        let outcome = migrate_webview_data_dir_in(&base, "neptune", &exe);
        assert_eq!(outcome, MigrationOutcome::NoLegacyDir);
        assert!(!target_dir.exists());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn recognizes_windows_sharing_and_permission_errors_as_retryable() {
        assert!(is_transient_rename_error(&io::Error::from(
            io::ErrorKind::PermissionDenied
        )));
        assert!(is_transient_rename_error(&io::Error::from_raw_os_error(5)));
        assert!(is_transient_rename_error(&io::Error::from_raw_os_error(32)));
        assert!(is_transient_rename_error(&io::Error::from_raw_os_error(33)));
        assert!(!is_transient_rename_error(&io::Error::from(
            io::ErrorKind::NotFound
        )));
    }
}
