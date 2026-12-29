use tauri_plugin_http::reqwest::{Method, StatusCode, Url};

use super::super::{
    decode_sync_payload, encode_sync_payload, webdav_credentials_ready, webdav_password, SyncConfig,
    SyncOkDto, SyncPayload, SYNC_FILENAME,
};

fn tmp_filename() -> String {
    format!("{}.tmp", SYNC_FILENAME)
}

pub fn descriptor() -> super::ProviderInfo {
    super::ProviderInfo {
        r#type: super::SyncProviderType::Webdav,
        name: "WebDAV".to_string(),
        icon: "webdav".to_string(),
        fields: vec![
            super::ProviderField {
                key: "webdavUrl".to_string(),
                label: "sync_field_webdav_url".to_string(),
                required: true,
                secret: false,
                placeholder: Some("sync_placeholder_webdav_url".to_string()),
                input_type: Some("url".to_string()),
                help_text: Some("sync_help_webdav_url".to_string()),
                validation: Some(super::ProviderFieldValidation { min_length: Some(8), pattern: Some(r"^https?://".to_string()) }),
                has_saved_value: None,
            },
            super::ProviderField {
                key: "webdavUsername".to_string(),
                label: "sync_field_webdav_username".to_string(),
                required: true,
                secret: false,
                placeholder: Some("sync_placeholder_webdav_username".to_string()),
                input_type: Some("text".to_string()),
                help_text: Some("sync_help_webdav_username".to_string()),
                validation: Some(super::ProviderFieldValidation { min_length: Some(1), pattern: None }),
                has_saved_value: None,
            },
            super::ProviderField {
                key: "webdavPassword".to_string(),
                label: "sync_field_webdav_password".to_string(),
                required: false,
                secret: true,
                placeholder: Some("sync_placeholder_webdav_password".to_string()),
                input_type: Some("password".to_string()),
                help_text: Some("sync_help_webdav_password".to_string()),
                validation: None,
                has_saved_value: None,
            },
        ],
        auth_kind: super::SyncAuthKind::Credentials,
        requires_save_before_connect: true,
    }
}

fn item_url(base: &str, name: &str) -> String {
    format!("{}/{}", base.trim().trim_end_matches('/'), name)
}

pub(crate) fn webdav_sync_message_key(err: &crate::errors::AppError) -> Option<&'static str> {
    let msg = err.to_string().to_lowercase();
    if !msg.contains("webdav") {
        return None;
    }
    if msg.contains("webdav auth") || msg.contains("401") || msg.contains("403") {
        return Some("sync_webdav_auth_failed");
    }
    if msg.contains("webdav") || msg.contains("tls") || msg.contains("certificate") {
        return Some("sync_webdav_unreachable");
    }
    None
}

pub async fn test_connection(cfg: &SyncConfig) -> Result<SyncOkDto, crate::errors::AppError> {
    if !webdav_credentials_ready(cfg) {
        return Ok(SyncOkDto::fail("sync_webdav_credentials_missing"));
    }
    let url = match Url::parse(cfg.webdav_url.trim()) {
        Ok(url) if matches!(url.scheme(), "http" | "https") => url,
        _ => return Ok(SyncOkDto::fail("sync_webdav_invalid_url")),
    };
    probe_folder(url, cfg.webdav_username.trim(), webdav_password()?).await
}

async fn probe_folder(
    url: Url,
    username: &str,
    password: String,
) -> Result<SyncOkDto, crate::errors::AppError> {
    let propfind = Method::from_bytes(b"PROPFIND")
        .map_err(|_| crate::errors::AppError::from("PROPFIND method"))?;
    let response = super::http_client_no_redirect()
        .request(propfind, url)
        .basic_auth(username, Some(password))
        .header("Depth", "0")
        .header("Content-Type", "application/xml; charset=utf-8")
        .body(r#"<propfind xmlns="DAV:"><prop><resourcetype/></prop></propfind>"#)
        .timeout(std::time::Duration::from_secs(15))
        .send()
        .await;
    Ok(match response {
        Ok(response) => connection_result(response.status()),
        Err(_) => SyncOkDto::fail("sync_webdav_unreachable"),
    })
}

fn connection_result(status: StatusCode) -> SyncOkDto {
    let message_key = match status {
        StatusCode::MULTI_STATUS => return SyncOkDto::success(),
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => "sync_webdav_auth_failed",
        StatusCode::NOT_FOUND | StatusCode::GONE => "sync_webdav_folder_not_found",
        StatusCode::OK | StatusCode::METHOD_NOT_ALLOWED | StatusCode::NOT_IMPLEMENTED => {
            "sync_webdav_not_supported"
        }
        status if status.is_redirection() => "sync_webdav_redirect",
        _ => "sync_webdav_unreachable",
    };
    SyncOkDto::fail(message_key)
}

pub async fn download(cfg: &SyncConfig) -> Result<Option<SyncPayload>, crate::errors::AppError> {
    if cfg.webdav_url.is_empty() || cfg.webdav_username.is_empty() {
        return Ok(None);
    }
    download_with(cfg, webdav_password()?).await
}

async fn download_with(cfg: &SyncConfig, pwd: String) -> Result<Option<SyncPayload>, crate::errors::AppError> {
    let url = item_url(&cfg.webdav_url, SYNC_FILENAME);
    let resp = super::http_client_no_redirect()
        .get(url)
        .basic_auth(cfg.webdav_username.trim(), Some(pwd))
        .send()
        .await
        .map_err(|e| crate::errors::AppError::Message(e.to_string()))?;
    if !resp.status().is_success() {
        if super::download_status_means_missing(resp.status().as_u16()) {
            return Ok(None);
        }
        return Err(status_error("download", &resp));
    }
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| crate::errors::AppError::Message(e.to_string()))?;
    Ok(Some(decode_sync_payload(&bytes)?))
}

pub async fn upload(cfg: &SyncConfig, payload: &SyncPayload) -> Result<(), crate::errors::AppError> {
    if cfg.webdav_url.is_empty() || cfg.webdav_username.is_empty() {
        return Err(crate::errors::AppError::from("webdav credentials missing"));
    }
    upload_with(cfg, webdav_password()?, payload).await
}

async fn upload_with(cfg: &SyncConfig, pwd: String, payload: &SyncPayload) -> Result<(), crate::errors::AppError> {
    let tmp_name = tmp_filename();
    let tmp_url = item_url(&cfg.webdav_url, &tmp_name);
    let final_url = item_url(&cfg.webdav_url, SYNC_FILENAME);
    let raw = encode_sync_payload(payload)?;
    let raw_clone = raw.clone();
    let client = super::http_client_no_redirect();
    let username = cfg.webdav_username.trim();

    let put = client
        .put(&tmp_url)
        .basic_auth(username, Some(&pwd))
        .header("Content-Type", "application/octet-stream")
        .body(raw_clone)
        .send()
        .await
        .map_err(|e| crate::errors::AppError::Message(e.to_string()))?;
    if !put.status().is_success() {
        return Err(status_error("upload (.tmp)", &put));
    }

    let move_method =
        Method::from_bytes(b"MOVE").map_err(|_| crate::errors::AppError::from("MOVE method"))?;
    let mov = client
        .request(move_method, &tmp_url)
        .basic_auth(username, Some(&pwd))
        .header("Destination", &final_url)
        .header("Overwrite", "T")
        .send()
        .await
        .map_err(|e| crate::errors::AppError::Message(e.to_string()))?;

    let mov_status = mov.status();
    // 207 Multi-Status on MOVE means (partial) failure, not success.
    if mov_status.is_success() && mov_status.as_u16() != 207 {
        return Ok(());
    }

    // Only "MOVE not supported here" falls back to a direct PUT (which overwrites per RFC 4918).
    // Never DELETE the final file first: if the re-PUT then fails, the cloud copy is gone and the
    // next device pushes over it without merging. Any other MOVE failure leaves the final untouched.
    if !move_unsupported(mov_status.as_u16()) {
        let err = status_error("move .tmp→final", &mov);
        let _ = client.delete(&tmp_url).basic_auth(username, Some(&pwd)).send().await;
        return Err(err);
    }
    let re_put = client
        .put(&final_url)
        .basic_auth(username, Some(&pwd))
        .header("Content-Type", "application/octet-stream")
        .body(raw)
        .send()
        .await
        .map_err(|e| crate::errors::AppError::Message(e.to_string()))?;
    let re_put_err = (!re_put.status().is_success()).then(|| status_error("fallback put final", &re_put));
    let _ = client.delete(&tmp_url).basic_auth(username, Some(&pwd)).send().await;
    match re_put_err {
        Some(err) => Err(err),
        None => Ok(()),
    }
}

/// MOVE rejected as a method (or by a proxy that can't route `Destination`), not as an operation.
fn move_unsupported(status: u16) -> bool {
    matches!(status, 405 | 501 | 502)
}

/// `webdav <context> failed: <status>`; for a redirect also names the target so the user can fix the
/// URL (redirects are not followed: they would turn PUT/MOVE into GET and fake a successful upload).
fn status_error(context: &str, resp: &tauri_plugin_http::reqwest::Response) -> crate::errors::AppError {
    let status = resp.status();
    if status.is_redirection() {
        let location = resp
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("?");
        return crate::errors::AppError::from(format!(
            "webdav {context} failed: {status} redirect to {location} (use that URL)"
        ));
    }
    crate::errors::AppError::from(format!("webdav {context} failed: {status}"))
}

#[cfg(test)]
mod tests {
    use super::{connection_result, descriptor, probe_folder, test_connection, StatusCode, Url};
    use crate::commands::sync::{SyncConfig, SyncCredentialsDto};
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::time::Duration;

    #[test]
    fn webdav_settings_accept_provider_form_field_names() {
        let url = "https://example.com/dav/Subly/";
        let form = descriptor()
            .fields
            .into_iter()
            .zip([url, "account", "app-password"])
            .map(|(field, value)| (field.key, value.into()))
            .collect();
        let credentials: SyncCredentialsDto =
            serde_json::from_value(serde_json::Value::Object(form)).unwrap();
        assert_eq!(credentials.server_url.as_deref(), Some(url));
        assert_eq!(credentials.username.as_deref(), Some("account"));
        assert_eq!(credentials.password.as_deref(), Some("app-password"));
    }

    #[test]
    fn test_connection_requires_url_and_username() {
        for (url, username) in [("", "user"), ("https://example.com/dav/Subly/", "  ")] {
            let cfg = SyncConfig {
                webdav_url: url.to_owned(),
                webdav_username: username.to_owned(),
                ..Default::default()
            };
            let result = tauri::async_runtime::block_on(test_connection(&cfg)).unwrap();
            assert!(!result.ok);
            assert_eq!(result.message_key.as_deref(), Some("sync_webdav_credentials_missing"));
        }
    }

    #[test]
    fn test_connection_rejects_invalid_and_non_http_urls() {
        for url in ["example.com/dav/Subly/", "ftp://example.com/dav/Subly/"] {
            let cfg = SyncConfig {
                webdav_url: url.to_owned(),
                webdav_username: "user".to_owned(),
                ..Default::default()
            };
            let result = tauri::async_runtime::block_on(test_connection(&cfg)).unwrap();
            assert!(!result.ok);
            assert_eq!(result.message_key.as_deref(), Some("sync_webdav_invalid_url"));
        }
    }

    #[test]
    fn probe_uses_authenticated_propfind_at_the_configured_folder_url() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let url = Url::parse(&format!("http://{address}/dav/Subly/")).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let lines: Vec<_> = BufReader::new(&stream)
                .lines()
                .map(Result::unwrap)
                .take_while(|line| !line.is_empty())
                .collect();
            assert!(lines[0].starts_with("PROPFIND /dav/Subly/ "));
            assert!(lines.iter().any(|line| line.eq_ignore_ascii_case("depth: 0")));
            assert!(lines.iter().any(|line| {
                line.split_once(':').is_some_and(|(name, value)| {
                    name.eq_ignore_ascii_case("authorization") && value.trim() == "Basic dXNlcjpwYXNz"
                })
            }));
            stream
                .write_all(b"HTTP/1.1 207 Multi-Status\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .unwrap();
        });
        let result = tauri::async_runtime::block_on(probe_folder(url, "user", "pass".to_owned()));
        assert!(result.unwrap().ok);
        server.join().unwrap();
    }

    #[test]
    fn probe_maps_http_failures_to_message_keys() {
        for (status, key) in [
            (StatusCode::UNAUTHORIZED, "sync_webdav_auth_failed"),
            (StatusCode::FORBIDDEN, "sync_webdav_auth_failed"),
            (StatusCode::NOT_FOUND, "sync_webdav_folder_not_found"),
            (StatusCode::MOVED_PERMANENTLY, "sync_webdav_redirect"),
            (StatusCode::OK, "sync_webdav_not_supported"),
            (StatusCode::METHOD_NOT_ALLOWED, "sync_webdav_not_supported"),
            (StatusCode::NOT_IMPLEMENTED, "sync_webdav_not_supported"),
            (StatusCode::INTERNAL_SERVER_ERROR, "sync_webdav_unreachable"),
            (StatusCode::SERVICE_UNAVAILABLE, "sync_webdav_unreachable"),
        ] {
            let result = connection_result(status);
            assert!(!result.ok);
            assert_eq!(result.message_key.as_deref(), Some(key));
        }
    }

    /// Starts a real WebDAV server (dav-server, in memory) on a random port that accepts only
    /// `user:pass` (Basic), with a `/dav/Subly/` folder. Returns the folder URL.
    fn spawn_webdav_server() -> String {
        use dav_server::{body::Body, memfs::MemFs, memls::MemLs, DavHandler};
        use hyper::{server::conn::http1, service::service_fn};
        use hyper_util::rt::TokioIo;

        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
            rt.block_on(async move {
                let dav = DavHandler::builder()
                    .filesystem(MemFs::new())
                    .locksystem(MemLs::new())
                    .build_handler();
                let mkcol = hyper::Request::builder()
                    .method("MKCOL")
                    .uri("/dav/")
                    .body(Body::empty())
                    .unwrap();
                assert!(dav.handle(mkcol).await.status().is_success());
                let mkcol = hyper::Request::builder()
                    .method("MKCOL")
                    .uri("/dav/Subly/")
                    .body(Body::empty())
                    .unwrap();
                assert!(dav.handle(mkcol).await.status().is_success());

                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                tx.send(listener.local_addr().unwrap()).unwrap();
                loop {
                    let (stream, _) = listener.accept().await.unwrap();
                    let dav = dav.clone();
                    tokio::spawn(async move {
                        let service = service_fn(move |req: hyper::Request<hyper::body::Incoming>| {
                            let dav = dav.clone();
                            async move {
                                let authorized = req
                                    .headers()
                                    .get("authorization")
                                    .is_some_and(|v| v == "Basic dXNlcjpwYXNz");
                                if !authorized {
                                    let mut res = hyper::Response::new(Body::empty());
                                    *res.status_mut() = hyper::StatusCode::UNAUTHORIZED;
                                    return Ok::<_, std::convert::Infallible>(res);
                                }
                                Ok(dav.handle(req).await)
                            }
                        });
                        let _ = http1::Builder::new().serve_connection(TokioIo::new(stream), service).await;
                    });
                }
            });
        });
        let addr = rx.recv().unwrap();
        format!("http://{addr}/dav/Subly/")
    }

    /// Full provider round trip against a real WebDAV server: probe, empty download, upload
    /// (PUT .tmp + MOVE), download, overwrite, and a wrong password.
    #[test]
    fn webdav_round_trip_against_a_real_server() {
        round_trip(&spawn_webdav_server(), "user", "pass");
    }

    /// Same round trip against a server from the environment: CI runs it against Nextcloud
    /// (`/remote.php/dav/files/<user>/Subly/`), which differs from dav-server in paths, MOVE and
    /// auth. `SUBLY_TEST_WEBDAV_URL=… SUBLY_TEST_WEBDAV_USER=… SUBLY_TEST_WEBDAV_PASS=…
    /// cargo test --lib webdav_round_trip_against_env -- --ignored`
    #[test]
    #[ignore = "needs SUBLY_TEST_WEBDAV_URL / _USER / _PASS"]
    fn webdav_round_trip_against_env_server() {
        let var = |k: &str| std::env::var(k).unwrap_or_else(|_| panic!("{k} not set"));
        round_trip(&var("SUBLY_TEST_WEBDAV_URL"), &var("SUBLY_TEST_WEBDAV_USER"), &var("SUBLY_TEST_WEBDAV_PASS"));
    }

    fn round_trip(url: &str, user: &str, password: &str) {
        use super::{download_with, upload_with};
        use crate::commands::sync::providers::testkit::sample_payload;
        let cfg = SyncConfig {
            webdav_url: url.to_owned(),
            webdav_username: user.to_owned(),
            ..Default::default()
        };
        let pass = || password.to_owned();
        tauri::async_runtime::block_on(async {
            let probe = probe_folder(Url::parse(url).unwrap(), user, pass()).await.unwrap();
            assert!(probe.ok, "probe: {:?}", probe.message_key);

            assert!(download_with(&cfg, pass()).await.unwrap().is_none());

            upload_with(&cfg, pass(), &sample_payload("r1")).await.unwrap();
            let got = download_with(&cfg, pass()).await.unwrap().unwrap();
            assert_eq!(got.meta.revision.as_deref(), Some("r1"));
            assert_eq!(got.meta.device_id, "device-a");

            upload_with(&cfg, pass(), &sample_payload("r2")).await.unwrap();
            let got = download_with(&cfg, pass()).await.unwrap().unwrap();
            assert_eq!(got.meta.revision.as_deref(), Some("r2"));

            let bad = probe_folder(Url::parse(url).unwrap(), user, "wrong".to_owned()).await.unwrap();
            assert_eq!(bad.message_key.as_deref(), Some("sync_webdav_auth_failed"));
            let missing = probe_folder(Url::parse(&format!("{url}nope/")).unwrap(), user, pass()).await.unwrap();
            assert_eq!(missing.message_key.as_deref(), Some("sync_webdav_folder_not_found"));
            assert!(upload_with(&cfg, "wrong".to_owned(), &sample_payload("r3")).await.is_err());
        });
    }

    /// Auth, lock, quota and server errors must not trigger the direct-PUT fallback.
    #[test]
    fn move_fallback_only_when_method_unsupported() {
        for s in [405, 501, 502] {
            assert!(super::move_unsupported(s), "{s}");
        }
        for s in [401, 403, 409, 412, 423, 500, 503, 507] {
            assert!(!super::move_unsupported(s), "{s}");
        }
    }
}
