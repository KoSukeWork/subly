use super::{SyncAuthKind, SyncConfig, SyncPayload, SyncProviderType};
use crate::keyring_store;
use serde::{Deserialize, Serialize};
mod gdrive;
mod dropbox;
mod onedrive;
mod webdav;
pub(crate) mod icloud;
#[cfg(any(target_os = "macos", target_os = "ios"))]
pub(crate) mod icloud_native;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderInfo {
    pub r#type: SyncProviderType,
    pub name: String,
    pub icon: String,
    pub fields: Vec<ProviderField>,
    pub auth_kind: SyncAuthKind,
    pub requires_save_before_connect: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderField {
    pub key: String,
    pub label: String,
    pub required: bool,
    pub secret: bool,
    pub placeholder: Option<String>,
    pub input_type: Option<String>,
    pub help_text: Option<String>,
    pub validation: Option<ProviderFieldValidation>,
    /// `Some(true)` ⇔ the corresponding secret is already stored in the OS
    /// keyring. The field name itself never carries the value; this flag is
    /// only meant to drive UI affordances (mask, "Save" button enablement).
    /// `None` for non-secret fields.
    pub has_saved_value: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderFieldValidation {
    pub min_length: Option<usize>,
    pub pattern: Option<String>,
}

/// Maps a `ProviderField.key` (the camelCase identifier shipped to the UI) to
/// the keyring account name under which we persist its secret. The lookup is
/// deliberately exhaustive and falls back to `None` for fields we do *not*
/// store in the keyring — those should always render with an empty input.
fn keyring_account_for_field(field_key: &str) -> Option<&'static str> {
    match field_key {
        "webdavPassword" => Some(super::config::KR_SYNC_WEBDAV_PASSWORD),
        _ => None,
    }
}

/// Fills `has_saved_value` for every secret field by probing the keyring.
/// Errors from the keyring (e.g. locked iOS data-protection class) collapse
/// to `Some(false)` — the UI then prompts the user to type a fresh value,
/// which is the correct fallback for an unreachable secret.
fn annotate_saved_secrets(mut info: ProviderInfo) -> ProviderInfo {
    for field in info.fields.iter_mut() {
        if !field.secret {
            field.has_saved_value = None;
            continue;
        }
        let saved = keyring_account_for_field(&field.key)
            .map(|account| keyring_store::exists_for_background(account).unwrap_or(false))
            .unwrap_or(false);
        field.has_saved_value = Some(saved);
    }
    info
}

pub fn providers_list() -> Vec<ProviderInfo> {
    vec![
        icloud::descriptor(),
        gdrive::descriptor(),
        dropbox::descriptor(),
        onedrive::descriptor(),
        webdav::descriptor(),
    ]
    .into_iter()
    .map(annotate_saved_secrets)
    .collect()
}

pub async fn provider_download(
    app: &tauri::AppHandle,
    provider: &SyncProviderType,
    cfg: &SyncConfig,
    access_token: Option<&str>,
) -> Result<Option<SyncPayload>, crate::errors::AppError> {
    match provider {
        SyncProviderType::Gdrive => gdrive::download(cfg, access_token.ok_or("missing access token")?).await,
        SyncProviderType::Dropbox => dropbox::download(cfg, access_token.ok_or("missing access token")?).await,
        SyncProviderType::Onedrive => onedrive::download(cfg, access_token.ok_or("missing access token")?).await,
        SyncProviderType::Webdav => webdav::download(cfg).await,
        SyncProviderType::Icloud => icloud::download(app, cfg).await,
    }
}

pub async fn provider_upload(
    app: &tauri::AppHandle,
    provider: &SyncProviderType,
    cfg: &SyncConfig,
    payload: &SyncPayload,
    access_token: Option<&str>,
) -> Result<(), crate::errors::AppError> {
    match provider {
        SyncProviderType::Gdrive => gdrive::upload(cfg, payload, access_token.ok_or("missing access token")?).await,
        SyncProviderType::Dropbox => dropbox::upload(cfg, payload, access_token.ok_or("missing access token")?).await,
        SyncProviderType::Onedrive => onedrive::upload(cfg, payload, access_token.ok_or("missing access token")?).await,
        SyncProviderType::Webdav => webdav::upload(cfg, payload).await,
        SyncProviderType::Icloud => icloud::upload(app, cfg, payload).await,
    }
}

/// HTTP client for sync and OAuth. reqwest has no timeout by default, and every sync request runs
/// under `GLOBAL_SYNC_LOCK`: one stalled connection used to block all later syncs and app exit.
pub(crate) fn http_client() -> tauri_plugin_http::reqwest::Client {
    http_client_builder().build().unwrap_or_default()
}

/// Same, without following redirects. For WebDAV a 301/302 silently turns PUT/MOVE/DELETE into GET
/// (reporting "uploaded" while nothing was written), so a redirect must surface as an error.
pub(crate) fn http_client_no_redirect() -> tauri_plugin_http::reqwest::Client {
    http_client_builder()
        .redirect(tauri_plugin_http::reqwest::redirect::Policy::none())
        .build()
        .unwrap_or_default()
}

fn http_client_builder() -> tauri_plugin_http::reqwest::ClientBuilder {
    tauri_plugin_http::reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(10))
        .timeout(std::time::Duration::from_secs(60))
}

/// Only "the sync file does not exist" may turn into `Ok(None)` from a download: the orchestrator
/// reads `None` as "no remote copy" and pushes the local snapshot over the cloud file without
/// merging, so a 429/5xx/403 mapped to `None` silently wipes other devices' data.
pub(crate) fn download_status_means_missing(status: u16) -> bool {
    status == 404 || status == 410
}

pub(crate) fn provider_io_message_key(err: &crate::errors::AppError) -> Option<&'static str> {
    icloud::icloud_sync_message_key(err)
        .or_else(|| gdrive::gdrive_sync_message_key(err))
        .or_else(|| dropbox::dropbox_sync_message_key(err))
        .or_else(|| onedrive::onedrive_sync_message_key(err))
        .or_else(|| webdav::webdav_sync_message_key(err))
}

pub async fn webdav_test_connection(cfg: &SyncConfig) -> Result<super::SyncOkDto, crate::errors::AppError> {
    webdav::test_connection(cfg).await
}

/// Shared pieces for provider tests: a sample payload, the round trip every provider must pass,
/// and in-memory fakes of the Drive / Dropbox / Graph endpoints Subly uses (wiremock).
#[cfg(test)]
pub(crate) mod testkit {
    use std::sync::{Arc, Mutex};
    use wiremock::{Request, Respond, ResponseTemplate};

    pub(crate) fn sample_payload(revision: &str) -> crate::commands::sync::SyncPayload {
        use crate::commands::sync::types::{SyncMeta, SyncPayload};
        SyncPayload {
            data: crate::commands::seed::seed_get_default_data().unwrap(),
            app_config: crate::models::AppConfigDoc::default(),
            meta: SyncMeta {
                last_synced_at: 1,
                updated_at: 2,
                device_id: "device-a".into(),
                revision: Some(revision.into()),
                schema_version: Some(2),
            },
            tombstones: vec![],
        }
    }

    /// Empty remote reads as `None`; upload r1 then r2 (overwrite); a fresh download (as a
    /// second device would do) returns the latest each time.
    macro_rules! assert_round_trip {
        (|$p:ident| $upload:expr, $download:expr) => {{
            assert!($download.await.unwrap().is_none(), "empty remote must read as None");
            for rev in ["r1", "r2"] {
                let $p = &$crate::commands::sync::providers::testkit::sample_payload(rev);
                $upload.await.unwrap();
                let got = $download.await.unwrap().expect("uploaded file reads back");
                assert_eq!(got.meta.revision.as_deref(), Some(rev));
            }
        }};
    }
    pub(crate) use assert_round_trip;

    /// One stored file plus a log of the write methods the client used.
    #[derive(Clone, Default)]
    pub(crate) struct Remote {
        pub file: Arc<Mutex<Option<Vec<u8>>>>,
        pub writes: Arc<Mutex<Vec<String>>>,
    }

    /// Fake of one cloud API: `route` gets the request and the remote and answers it.
    pub(crate) struct Fake {
        pub remote: Remote,
        pub route: fn(&Request, &Remote) -> ResponseTemplate,
    }

    impl Respond for Fake {
        fn respond(&self, req: &Request) -> ResponseTemplate {
            let authorized = req
                .headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v == "Bearer tok");
            if !authorized {
                return ResponseTemplate::new(401);
            }
            (self.route)(req, &self.remote)
        }
    }

    pub(crate) async fn serve(route: fn(&Request, &Remote) -> ResponseTemplate) -> (wiremock::MockServer, Remote) {
        let server = wiremock::MockServer::start().await;
        let remote = Remote::default();
        wiremock::Mock::given(wiremock::matchers::any())
            .respond_with(Fake { remote: remote.clone(), route })
            .mount(&server)
            .await;
        (server, remote)
    }

    fn store(remote: &Remote, method: &str, bytes: Vec<u8>) {
        *remote.file.lock().unwrap() = Some(bytes);
        remote.writes.lock().unwrap().push(method.to_string());
    }

    fn stored(remote: &Remote) -> Option<Vec<u8>> {
        remote.file.lock().unwrap().clone()
    }

    /// Drive v3 in `appDataFolder`: files.list by name, multipart create (POST) / update (PATCH),
    /// `alt=media` download. The single file has id `f1`.
    pub(crate) fn gdrive(req: &Request, remote: &Remote) -> ResponseTemplate {
        let path = req.url.path();
        let query = req.url.query().unwrap_or_default().to_string();
        match (req.method.as_str(), path) {
            ("GET", "/drive/v3/files") => {
                assert!(query.contains("spaces=appDataFolder") && query.contains("trashed%3Dfalse"), "{query}");
                let files = if stored(remote).is_some() { serde_json::json!([{ "id": "f1" }]) } else { serde_json::json!([]) };
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "files": files }))
            }
            ("GET", "/drive/v3/files/f1") => match stored(remote) {
                Some(bytes) => ResponseTemplate::new(200).set_body_bytes(bytes),
                None => ResponseTemplate::new(404),
            },
            ("POST", "/upload/drive/v3/files") | ("PATCH", "/upload/drive/v3/files/f1") => {
                let body = &req.body;
                let marker = b"Content-Type: application/zstd\r\n\r\n";
                let start = body.windows(marker.len()).position(|w| w == marker).expect("zstd part") + marker.len();
                let end = body.windows(4).rposition(|w| w == b"\r\n--").expect("closing boundary");
                store(remote, req.method.as_str(), body[start..end].to_vec());
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "id": "f1" }))
            }
            _ => ResponseTemplate::new(404),
        }
    }

    /// Dropbox content API: `files/upload` (overwrite) and `files/download` (409 path/not_found).
    pub(crate) fn dropbox(req: &Request, remote: &Remote) -> ResponseTemplate {
        let arg: serde_json::Value = req
            .headers
            .get("dropbox-api-arg")
            .and_then(|v| serde_json::from_slice(v.as_bytes()).ok())
            .unwrap_or_default();
        assert!(arg["path"].as_str().unwrap_or_default().ends_with(crate::commands::sync::SYNC_FILENAME));
        match req.url.path() {
            "/2/files/upload" => {
                assert_eq!(arg["mode"], "overwrite");
                store(remote, "upload", req.body.clone());
                ResponseTemplate::new(200).set_body_json(serde_json::json!({}))
            }
            "/2/files/download" => match stored(remote) {
                Some(bytes) => ResponseTemplate::new(200).set_body_bytes(bytes),
                None => ResponseTemplate::new(409)
                    .set_body_json(serde_json::json!({ "error_summary": "path/not_found/..", "error": {} })),
            },
            _ => ResponseTemplate::new(404),
        }
    }

    /// Graph app folder: PUT / GET `special/approot:/<file>:/content`.
    pub(crate) fn onedrive(req: &Request, remote: &Remote) -> ResponseTemplate {
        let expected = format!("/v1.0/me/drive/special/approot:/{}:/content", crate::commands::sync::SYNC_FILENAME);
        if req.url.path() != expected {
            return ResponseTemplate::new(404);
        }
        match req.method.as_str() {
            "PUT" => {
                store(remote, "PUT", req.body.clone());
                ResponseTemplate::new(201).set_body_json(serde_json::json!({ "id": "f1" }))
            }
            "GET" => match stored(remote) {
                Some(bytes) => ResponseTemplate::new(200).set_body_bytes(bytes),
                None => ResponseTemplate::new(404),
            },
            _ => ResponseTemplate::new(405),
        }
    }
}

#[cfg(test)]
mod tests {
    /// The settings form sends `{ field.key: value }` and reads `config[field.key]` back.
    /// Every key the UI gets must survive both ways, or Save silently drops it (issue #2).
    #[test]
    fn every_form_field_key_round_trips_through_backend_types() {
        use crate::commands::sync::{SyncConfig, SyncCredentialsDto};
        let config_keys = serde_json::to_value(SyncConfig::default()).unwrap();
        for provider in [
            super::icloud::descriptor(),
            super::gdrive::descriptor(),
            super::dropbox::descriptor(),
            super::onedrive::descriptor(),
            super::webdav::descriptor(),
        ] {
            for field in provider.fields {
                let marker = format!("value-of-{}", field.key);
                let creds: SyncCredentialsDto =
                    serde_json::from_value(serde_json::json!({ field.key.clone(): marker })).unwrap();
                let back = serde_json::to_string(&creds).unwrap();
                assert!(back.contains(&marker), "{:?}: form key {} dropped on save", provider.r#type, field.key);
                if !field.secret {
                    assert!(
                        config_keys.get(&field.key).is_some(),
                        "{:?}: config has no {} for the form to read back",
                        provider.r#type,
                        field.key
                    );
                }
            }
        }
    }

    /// Throttling / server / permission errors must surface as errors, never as "no remote file".
    #[test]
    fn auth_errors_map_to_their_own_provider() {
        let key = |m: &str| super::provider_io_message_key(&crate::errors::AppError::from(m.to_string()));
        assert_eq!(key("gdrive download failed: 401 Unauthorized"), Some("sync_gdrive_unauthorized"));
        assert_eq!(key("onedrive download failed: 401 Unauthorized"), Some("sync_oauth_required"));
        assert_eq!(key("dropbox download failed: 401 Unauthorized"), Some("sync_oauth_required"));
        assert_eq!(key("webdav download failed: 401 Unauthorized"), Some("sync_webdav_auth_failed"));
        assert_eq!(key("webdav download failed: 503 Service Unavailable"), Some("sync_webdav_unreachable"));
    }

    #[test]
    fn only_not_found_means_missing_remote() {
        assert!(super::download_status_means_missing(404));
        for s in [401, 403, 409, 429, 500, 503] {
            assert!(!super::download_status_means_missing(s), "{s}");
        }
    }

    use super::testkit::{assert_round_trip, serve};

    #[tokio::test(flavor = "multi_thread")]
    async fn gdrive_round_trip_updates_one_file() {
        use super::gdrive::{download_at, upload_at};
        let (server, remote) = serve(super::testkit::gdrive).await;
        let base = server.uri();
        assert_round_trip!(|p| upload_at(&base, p, "tok"), download_at(&base, "tok"));
        // First push creates, later pushes update the same file: no duplicates in appDataFolder.
        assert_eq!(*remote.writes.lock().unwrap(), ["POST", "PATCH"]);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn dropbox_round_trip() {
        use super::dropbox::{download_at, upload_at};
        let (server, _) = serve(super::testkit::dropbox).await;
        let base = server.uri();
        assert_round_trip!(|p| upload_at(&base, p, "tok"), download_at(&base, "tok"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn onedrive_round_trip() {
        use super::onedrive::{download_at, upload_at};
        let (server, _) = serve(super::testkit::onedrive).await;
        let base = server.uri();
        assert_round_trip!(|p| upload_at(&base, p, "tok"), download_at(&base, "tok"));
    }

    /// A rejected token is an auth error the UI can name, never "no remote file".
    #[tokio::test(flavor = "multi_thread")]
    async fn expired_access_token_is_an_auth_error() {
        let (g, _) = serve(super::testkit::gdrive).await;
        let (d, _) = serve(super::testkit::dropbox).await;
        let (o, _) = serve(super::testkit::onedrive).await;
        let errs = [
            (super::gdrive::download_at(&g.uri(), "bad").await.unwrap_err(), "sync_gdrive_unauthorized"),
            (super::dropbox::download_at(&d.uri(), "bad").await.unwrap_err(), "sync_oauth_required"),
            (super::onedrive::download_at(&o.uri(), "bad").await.unwrap_err(), "sync_oauth_required"),
        ];
        for (err, key) in errs {
            assert_eq!(super::provider_io_message_key(&err), Some(key), "{err}");
        }
    }

    /// 5xx / 429 must fail the sync: reading them as "no remote file" would push the local copy
    /// over other devices' data.
    #[tokio::test(flavor = "multi_thread")]
    async fn server_errors_never_read_as_missing_file() {
        use wiremock::{matchers::any, Mock, MockServer, ResponseTemplate};
        for status in [429, 500, 503] {
            let server = MockServer::start().await;
            Mock::given(any()).respond_with(ResponseTemplate::new(status)).mount(&server).await;
            let base = server.uri();
            assert!(super::gdrive::download_at(&base, "tok").await.is_err());
            assert!(super::dropbox::download_at(&base, "tok").await.is_err());
            assert!(super::onedrive::download_at(&base, "tok").await.is_err());
            let p = super::testkit::sample_payload("r1");
            assert!(super::gdrive::upload_at(&base, &p, "tok").await.is_err());
            assert!(super::dropbox::upload_at(&base, &p, "tok").await.is_err());
            assert!(super::onedrive::upload_at(&base, &p, "tok").await.is_err());
        }
    }
}
