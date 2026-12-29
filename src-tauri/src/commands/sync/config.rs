use super::{generate_device_id, OAuthTokens, SyncConfig, SyncProviderType};

pub const SYNC_CONFIG_KEY: &str = "sync_config";
pub const GDRIVE_TOKEN_KEY: &str = "gdrive_tokens";
pub const DROPBOX_TOKEN_KEY: &str = "dropbox_tokens";
pub const ONEDRIVE_TOKEN_KEY: &str = "onedrive_tokens";

pub(crate) const KR_SYNC_DROPBOX_APP_SECRET: &str = "subly.sync.dropbox_app_secret";
pub(crate) const KR_SYNC_WEBDAV_PASSWORD: &str = "subly.sync.webdav_password";

/// iCloud ubiquity container id (entitlements + App Store Connect).
#[cfg(any(target_os = "macos", target_os = "ios"))]
pub const APP_ICLOUD_CONTAINER_ID: &str = "iCloud.com.s00d.subly";
/// Подпапка внутри ubiquity `Documents/` (iOS/macOS).
#[cfg(any(target_os = "macos", target_os = "ios"))]
pub const SYNC_ICLOUD_FOLDER: &str = "Subly-v1";
/// Legacy user-visible iCloud Drive path segment (macOS migration only).
#[cfg(target_os = "macos")]
pub const SYNC_LEGACY_CLOUDDOCS_SEGMENT: &str = "com~apple~CloudDocs";
/// Имя файла синка (все провайдеры). Dropbox по-прежнему: `/Apps/Subly/<файл>`.
pub const SYNC_FILENAME: &str = "subly-sync-v2.sublysync";
/// Старое имя из UI/ранних сборок; iCloud может ещё содержать этот файл.
#[cfg_attr(not(any(target_os = "macos", target_os = "ios")), allow(dead_code))]
pub const SYNC_FILENAME_LEGACY_JSON: &str = "subly-sync-v1.json";
pub const MAX_SYNC_PAYLOAD_BYTES: usize = 2_500_000;
/// Единый redirect для OAuth (Google / Dropbox / OneDrive). Должен совпадать с deep link в приложении.
pub const OAUTH_REDIRECT_URI: &str = "subly://oauth/callback";

/// Google OAuth client per platform (Google requires one client per platform type).
/// iOS and Android: native clients with the bundle-id scheme redirect, PKCE, no secret.
/// Desktop: "Desktop app" client with a loopback redirect on a random port (`oauth_loopback`).
/// An empty id means this build has no client for the platform: Connect answers
/// `sync_gdrive_not_configured`.
pub fn gdrive_oauth_client_id() -> &'static str {
    if cfg!(target_os = "ios") {
        "199851164787-m29tfbngup6auo0995fdon359go6qhpv.apps.googleusercontent.com"
    } else if cfg!(target_os = "android") {
        // Android client (package com.s00d.subly + Play signing SHA-1, "Enable custom URI scheme").
        "199851164787-r1v2p4get26eei3lfd5bt872fl4tm46m.apps.googleusercontent.com"
    } else {
        "199851164787-udnndt7m7vb8qafd0sa4ncdf9vpa363h.apps.googleusercontent.com"
    }
}

/// Google rejects custom schemes such as `subly://` ("doesn't comply with Google's OAuth 2.0 policy");
/// its native iOS/Android clients accept the bundle-id scheme (registered as a deep link).
pub(super) const GDRIVE_MOBILE_REDIRECT_URI: &str = "com.s00d.subly:/oauthredirect";

/// The desktop client needs its secret at the token endpoint even with PKCE; Google does not treat
/// it as confidential. Supplied at build time (CI secret), never committed. Mobile clients have none.
pub(super) fn gdrive_oauth_client_secret() -> Option<&'static str> {
    if cfg!(any(target_os = "ios", target_os = "android")) {
        return None;
    }
    option_env!("SUBLY_GDRIVE_CLIENT_SECRET").filter(|s| !s.is_empty())
}

/// Whether this build can sign in to Google Drive at all.
pub(crate) fn gdrive_oauth_configured() -> bool {
    !gdrive_oauth_client_id().is_empty()
        && (cfg!(any(target_os = "ios", target_os = "android")) || gdrive_oauth_client_secret().is_some())
}

/// Subly's own Dropbox app (App folder, PKCE, redirect `subly://oauth/callback`). Not secret.
/// Empty until registered: users then enter their own app key.
pub(super) const DROPBOX_APP_KEY: &str = "";
/// Subly's own Microsoft app ("Mobile and desktop applications", personal + work accounts,
/// redirect `subly://oauth/callback`). Not secret. Empty until registered.
pub(super) const ONEDRIVE_CLIENT_ID: &str = "";

/// The user's own app key when entered, else Subly's built-in one.
pub(crate) fn dropbox_app_key(cfg: &SyncConfig) -> String {
    let own = cfg.dropbox_app_key.trim();
    if own.is_empty() { DROPBOX_APP_KEY.to_string() } else { own.to_string() }
}

pub(crate) fn onedrive_client_id(cfg: &SyncConfig) -> String {
    let own = cfg.onedrive_client_id.trim();
    if own.is_empty() { ONEDRIVE_CLIENT_ID.to_string() } else { own.to_string() }
}

fn parse_json_or_err<T: serde::de::DeserializeOwned>(key: &str, raw: &str) -> Result<T, crate::errors::AppError> {
    serde_json::from_str::<T>(raw).map_err(|e| {
        crate::errors::AppError::from(format!("invalid {} payload: {}", key, e))
    })
}

pub fn load_sync_config() -> Result<SyncConfig, crate::errors::AppError> {
    let raw = crate::redb_get_internal(SYNC_CONFIG_KEY.to_string())?;
    let mut cfg = match raw {
        Some(ref s) => parse_json_or_err(SYNC_CONFIG_KEY, s)?,
        None => SyncConfig::default(),
    };
    if cfg.device_id.is_empty() {
        cfg.device_id = generate_device_id();
        save_sync_config(&cfg)?;
    }
    Ok(cfg)
}

pub fn save_sync_config(cfg: &SyncConfig) -> Result<(), crate::errors::AppError> {
    let raw = serde_json::to_string(cfg)?;
    crate::redb_set_internal(SYNC_CONFIG_KEY.to_string(), raw)
}

pub(crate) fn webdav_password() -> Result<String, crate::errors::AppError> {
    Ok(
        crate::keyring_store::get_for_background(KR_SYNC_WEBDAV_PASSWORD)?
            .unwrap_or_default(),
    )
}

pub(crate) fn set_webdav_password(password: &str) -> Result<(), crate::errors::AppError> {
    if password.trim().is_empty() {
        crate::keyring_store::delete(KR_SYNC_WEBDAV_PASSWORD)
    } else {
        crate::keyring_store::set(KR_SYNC_WEBDAV_PASSWORD, password)
    }
}

pub fn load_oauth_tokens(key: &str) -> Result<Option<OAuthTokens>, crate::errors::AppError> {
    let raw = crate::keyring_store::get_for_background(key)?;
    match raw {
        Some(ref s) => Ok(Some(parse_json_or_err(key, s)?)),
        None => Ok(None),
    }
}

pub fn save_oauth_tokens(key: &str, tokens: &OAuthTokens) -> Result<(), crate::errors::AppError> {
    let raw = serde_json::to_string(tokens).map_err(|e| e.to_string())?;
    crate::keyring_store::set(key, &raw)
}

pub fn clear_oauth_tokens(key: &str) -> Result<(), crate::errors::AppError> {
    crate::keyring_store::delete(key)
}

pub fn token_key(provider: &SyncProviderType) -> Option<&'static str> {
    match provider {
        SyncProviderType::Gdrive => Some(GDRIVE_TOKEN_KEY),
        SyncProviderType::Dropbox => Some(DROPBOX_TOKEN_KEY),
        SyncProviderType::Onedrive => Some(ONEDRIVE_TOKEN_KEY),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::GDRIVE_MOBILE_REDIRECT_URI;

    /// The mobile callback scheme must be registered as a deep link on iOS and Android, or the
    /// system never hands Google's redirect back to the app.
    #[test]
    fn google_mobile_redirect_scheme_is_a_registered_deep_link() {
        let callback = url::Url::parse(GDRIVE_MOBILE_REDIRECT_URI).unwrap();
        let registered = |raw: &str| {
            let cfg: serde_json::Value = serde_json::from_str(raw).unwrap();
            cfg["plugins"]["deep-link"]["mobile"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|link| link["scheme"].as_array())
                .flatten()
                .any(|scheme| scheme.as_str() == Some(callback.scheme()))
        };
        assert!(registered(include_str!("../../../tauri.ios.conf.json")), "iOS deep link");
        assert!(registered(include_str!("../../../tauri.conf.json")), "Android deep link");
        let plist = include_str!("../../../gen/apple/subly_iOS/Info.plist");
        assert!(plist.contains(&format!("<string>{}</string>", callback.scheme())));
        let manifest = include_str!("../../../gen/android/app/src/main/AndroidManifest.xml");
        assert!(manifest.contains(&format!("android:scheme=\"{}\"", callback.scheme())));
        assert_eq!(callback.path(), "/oauthredirect");
    }
}
