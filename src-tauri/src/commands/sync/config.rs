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

/// Google OAuth client ID for the running platform (PKCE public client; no client secret in the app).
pub fn gdrive_oauth_client_id() -> &'static str {
    #[cfg(target_os = "ios")]
    {
        "237019351467-v1fu0a108r23g2kff6qllnl2p828d7hq.apps.googleusercontent.com"
    }
    #[cfg(target_os = "android")]
    {
        "237019351467-ankaki2h3esl0ml5pqodgvqtdgqcfrhp.apps.googleusercontent.com"
    }
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    {
        "237019351467-ankaki2h3esl0ml5pqodgvqtdgqcfrhp.apps.googleusercontent.com"
    }
}

/// Google rejects custom schemes such as `subly://` ("doesn't comply with Google's OAuth 2.0 policy").
/// The iOS client accepts its bundle id scheme; the desktop client (also used on Android) accepts only
/// a loopback address, served by `oauth_loopback`.
pub(super) const GDRIVE_IOS_REDIRECT_URI: &str = "com.s00d.subly:/oauthredirect";
pub(crate) const GDRIVE_LOOPBACK_PORT: u16 = 53682;

pub(super) fn gdrive_oauth_redirect_uri() -> String {
    if cfg!(target_os = "ios") {
        GDRIVE_IOS_REDIRECT_URI.to_string()
    } else {
        format!("http://127.0.0.1:{GDRIVE_LOOPBACK_PORT}/")
    }
}

/// Google's desktop ("installed app") client needs its client secret at the token endpoint even with
/// PKCE; Google does not treat it as confidential. Supplied at build time, never committed.
/// The iOS client has no secret.
pub(super) fn gdrive_oauth_client_secret() -> Option<&'static str> {
    if cfg!(target_os = "ios") {
        return None;
    }
    option_env!("SUBLY_GDRIVE_CLIENT_SECRET").filter(|s| !s.is_empty())
}

/// Whether this build can sign in to Google Drive at all.
pub(crate) fn gdrive_oauth_configured() -> bool {
    cfg!(target_os = "ios") || gdrive_oauth_client_secret().is_some()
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

pub(crate) fn dropbox_app_secret() -> Result<String, crate::errors::AppError> {
    Ok(
        crate::keyring_store::get_for_background(KR_SYNC_DROPBOX_APP_SECRET)?
            .unwrap_or_default(),
    )
}

pub(crate) fn set_dropbox_app_secret(secret: &str) -> Result<(), crate::errors::AppError> {
    if secret.trim().is_empty() {
        crate::keyring_store::delete(KR_SYNC_DROPBOX_APP_SECRET)
    } else {
        crate::keyring_store::set(KR_SYNC_DROPBOX_APP_SECRET, secret)
    }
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
    use super::{gdrive_oauth_redirect_uri, GDRIVE_IOS_REDIRECT_URI};

    #[test]
    fn google_oauth_redirect_is_loopback_outside_ios() {
        #[cfg(not(target_os = "ios"))]
        assert_eq!(gdrive_oauth_redirect_uri(), "http://127.0.0.1:53682/");
    }

    /// The iOS callback scheme must be registered as a deep link, or iOS never hands it back to the app.
    #[test]
    fn google_ios_redirect_scheme_is_a_registered_deep_link() {
        let callback = url::Url::parse(GDRIVE_IOS_REDIRECT_URI).unwrap();
        let ios_config: serde_json::Value =
            serde_json::from_str(include_str!("../../../tauri.ios.conf.json")).unwrap();
        let is_registered = ios_config["plugins"]["deep-link"]["mobile"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|link| link["scheme"].as_array())
            .flatten()
            .any(|scheme| scheme.as_str() == Some(callback.scheme()));
        let plist = include_str!("../../../gen/apple/subly_iOS/Info.plist");
        assert!(is_registered);
        assert!(plist.contains(&format!("<string>{}</string>", callback.scheme())));
        assert_eq!(callback.path(), "/oauthredirect");
        #[cfg(target_os = "ios")]
        assert_eq!(gdrive_oauth_redirect_uri(), GDRIVE_IOS_REDIRECT_URI);
    }
}
