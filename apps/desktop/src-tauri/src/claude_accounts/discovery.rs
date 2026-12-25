//! Import the local CLI identity once per startup without selecting or modifying it.
use super::{native, notify_accounts_changed, store, Error, Result};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use tauri::{Manager, Runtime};

pub(crate) fn start<R: Runtime>(app: &tauri::AppHandle<R>) {
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        if let Err(error) = discover(&app) {
            // A missing login is normal. Never log the account, credentials or the failing path.
            if !matches!(error, Error::SignedOut) {
                eprintln!("Claude Code account discovery: {error}");
            }
        }
    });
}

fn discover<R: Runtime>(app: &tauri::AppHandle<R>) -> Result<()> {
    let root = app.path().app_data_dir().map_err(|_| Error::Storage)?;
    if import_if_changed(&root, &native::default_directory()?)? {
        notify_accounts_changed(app)?;
    }
    Ok(())
}

// Deletion keeps the standalone login. Record only an identity digest so a restart respects removal.
fn exclusion(root: &Path, account: &Value) -> Option<PathBuf> {
    let user = account["accountUuid"].as_str()?;
    let org = account["organizationUuid"].as_str()?;
    let digest = Sha256::digest(format!("{user}\0{org}"));
    Some(
        root.join("claude-exclusions")
            .join(format!("{digest:x}.json")),
    )
}

pub(super) fn remember_deletion(root: &Path, account: &Value) -> Result<()> {
    if let Some(path) = exclusion(root, account) {
        native::write_json(&path, &serde_json::json!({}))?;
    }
    Ok(())
}

pub(super) fn import_if_changed(root: &Path, directory: &Path) -> Result<bool> {
    // Avoid prompting for Keychain access on machines without a Claude CLI login.
    let config = native::read_json(&native::config_path(directory)?)?;
    let account = &config["oauthAccount"];
    let Some(excluded) = exclusion(root, account) else {
        return Ok(false);
    };
    #[cfg(all(target_os = "linux", not(test)))]
    super::vault::check_discovery_access()?;
    let _guard = store::MUTATION.lock().map_err(|_| Error::Busy)?;
    let previous = store::matching_profile(root, account)?;
    if previous.is_none() && excluded.try_exists().map_err(|_| Error::Storage)? {
        return Ok(false);
    }
    let (oauth, current) = native::snapshot(directory)?;
    if !native::same_account(account, &current) {
        return Err(Error::Changed);
    }
    if oauth.expires_at <= chrono::Utc::now().timestamp_millis() && oauth.refresh_token.is_none() {
        return Ok(false);
    }
    if let Some(profile) = &previous {
        if !oauth.newer_than(&profile.oauth)
            || profile.config_dir == directory
            || profile.config_dir.parent() != Some(root.join("claude-profiles").as_path())
        {
            return Ok(false);
        }
        // The managed CLI may have rotated its credentials since the last recorded snapshot.
        match native::snapshot(&profile.config_dir) {
            Ok((saved, identity))
                if !native::same_account(account, &identity) || !oauth.newer_than(&saved) =>
            {
                return Ok(false)
            }
            Ok(_) | Err(Error::SignedOut) => {}
            Err(error) => return Err(error),
        }
    }
    let destination = store::LoginDestination {
        previous,
        directory: None,
    };
    store::persist_login(root, oauth, current, destination)?;
    Ok(true)
}
