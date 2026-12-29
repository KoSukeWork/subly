use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use rand::RngExt;
use sha2::{Digest, Sha256};

use super::{load_oauth_tokens, now_ts, save_oauth_tokens, token_key, OAuthTokens, SyncConfig, SyncProviderType};
use super::config::{dropbox_app_key, gdrive_oauth_client_id, gdrive_oauth_client_secret, onedrive_client_id};
use super::state::sync_runtime;

fn enc_query(s: &str) -> String {
    utf8_percent_encode(s, NON_ALPHANUMERIC).to_string()
}

fn random_pkce_verifier() -> String {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
    let mut bytes = [0u8; 32];
    rand::rng().fill(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

fn pkce_challenge_s256(verifier: &str) -> String {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
    let digest = Sha256::digest(verifier.as_bytes());
    URL_SAFE_NO_PAD.encode(digest)
}

const GDRIVE_SCOPE: &str = "https://www.googleapis.com/auth/drive.appdata";
const ONEDRIVE_SCOPE: &str = "Files.ReadWrite.AppFolder offline_access";

/// OAuth endpoints of one provider. Real ones in the app; tests point them at a local fake.
pub(crate) struct OAuthEndpoints {
    pub authorize: &'static str,
    pub token: String,
}

pub(crate) fn endpoints(provider: &SyncProviderType) -> Option<OAuthEndpoints> {
    let (authorize, token) = match provider {
        SyncProviderType::Gdrive => ("https://accounts.google.com/o/oauth2/v2/auth", "https://oauth2.googleapis.com/token"),
        SyncProviderType::Dropbox => ("https://www.dropbox.com/oauth2/authorize", "https://api.dropbox.com/oauth2/token"),
        SyncProviderType::Onedrive => (
            "https://login.microsoftonline.com/common/oauth2/v2.0/authorize",
            "https://login.microsoftonline.com/common/oauth2/v2.0/token",
        ),
        _ => return None,
    };
    Some(OAuthEndpoints { authorize, token: token.to_string() })
}

/// Client id the app signs in with: Google's per-platform client, or the user's own Dropbox /
/// Microsoft app when entered, else Subly's built-in one.
fn client_id(provider: &SyncProviderType, cfg: &SyncConfig) -> String {
    match provider {
        SyncProviderType::Gdrive => gdrive_oauth_client_id().to_string(),
        SyncProviderType::Dropbox => dropbox_app_key(cfg),
        SyncProviderType::Onedrive => onedrive_client_id(cfg),
        _ => String::new(),
    }
}

/// Authorization URL: authorization code + PKCE (S256) for every provider, so no app secret is
/// needed (Google's desktop client is the one exception, see `gdrive_oauth_client_secret`).
fn authorize_url(provider: &SyncProviderType, cfg: &SyncConfig, redirect_uri: &str, challenge: &str) -> Option<String> {
    let ep = endpoints(provider)?;
    let extra = match provider {
        SyncProviderType::Gdrive => format!("&scope={}&access_type=offline&prompt=consent", enc_query(GDRIVE_SCOPE)),
        SyncProviderType::Dropbox => "&token_access_type=offline".to_string(),
        SyncProviderType::Onedrive => format!("&scope={}", enc_query(ONEDRIVE_SCOPE)),
        _ => return None,
    };
    let state = serde_json::to_value(provider).ok()?.as_str()?.to_string();
    Some(format!(
        "{}?client_id={}&redirect_uri={}&response_type=code&state={}&code_challenge={}&code_challenge_method=S256{}",
        ep.authorize,
        enc_query(&client_id(provider, cfg)),
        enc_query(redirect_uri),
        state,
        enc_query(challenge),
        extra,
    ))
}

/// Starts a sign-in: remembers the PKCE verifier and the redirect for the code exchange and
/// returns the URL to open in the browser.
pub(crate) fn begin_authorize(
    provider: &SyncProviderType,
    cfg: &SyncConfig,
    redirect_uri: String,
) -> Result<Option<String>, crate::errors::AppError> {
    let verifier = random_pkce_verifier();
    let Some(url) = authorize_url(provider, cfg, &redirect_uri, &pkce_challenge_s256(&verifier)) else {
        return Ok(None);
    };
    let mut rt = sync_runtime()
        .lock()
        .map_err(|_| crate::errors::AppError::SyncRuntimeLockPoisoned)?;
    rt.oauth_pkce_verifier = Some(verifier);
    rt.oauth_redirect_uri = Some(redirect_uri);
    Ok(Some(url))
}

#[derive(Debug, serde::Deserialize)]
struct OAuthTokenResponse {
    #[serde(default)]
    access_token: String,
    #[serde(default)]
    refresh_token: String,
    #[serde(default = "default_expires_in")]
    expires_in: i64,
}

fn default_expires_in() -> i64 {
    3600
}

/// Form fields every token request carries besides the grant itself.
fn client_fields(provider: &SyncProviderType, cfg: &SyncConfig) -> Vec<(&'static str, String)> {
    let mut body = vec![("client_id", client_id(provider, cfg))];
    if *provider == SyncProviderType::Gdrive {
        if let Some(secret) = gdrive_oauth_client_secret() {
            body.push(("client_secret", secret.to_string()));
        }
    }
    if *provider == SyncProviderType::Onedrive {
        body.push(("scope", ONEDRIVE_SCOPE.to_string()));
    }
    body
}

async fn post_token_form(
    token_url: &str,
    body: &[(&str, String)],
    previous_refresh_token: &str,
    context: &str,
) -> Result<OAuthTokens, crate::errors::AppError> {
    let resp = super::providers::http_client()
        .post(token_url)
        .form(body)
        .send()
        .await
        .map_err(|e| crate::errors::AppError::Message(e.to_string()))?;
    let status = resp.status();
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| crate::errors::AppError::Message(e.to_string()))?;
    if !status.is_success() {
        let text = String::from_utf8_lossy(&bytes);
        // RFC 6749 `invalid_grant`: the refresh token was revoked or expired (Google: 7 days for an
        // app in "Testing", 6 months unused). Only a new sign-in helps.
        if text.contains("invalid_grant") {
            return Err(crate::errors::AppError::from(format!("oauth sign-in expired ({context}): {status}")));
        }
        return Err(crate::errors::AppError::from(format!("{context} failed: {status} {text}")));
    }
    let data: OAuthTokenResponse = serde_json::from_slice(&bytes)?;
    Ok(OAuthTokens {
        access_token: data.access_token,
        refresh_token: if data.refresh_token.is_empty() {
            previous_refresh_token.to_string()
        } else {
            data.refresh_token
        },
        expires_at: now_ts() + data.expires_in * 1000,
    })
}

pub async fn exchange_oauth_code(
    provider: &SyncProviderType,
    cfg: &SyncConfig,
    code: &str,
) -> Result<OAuthTokens, crate::errors::AppError> {
    let ep = endpoints(provider).ok_or_else(|| crate::errors::AppError::from("provider does not require oauth"))?;
    let (verifier, redirect_uri) = {
        let mut rt = sync_runtime()
            .lock()
            .map_err(|_| crate::errors::AppError::SyncRuntimeLockPoisoned)?;
        (rt.oauth_pkce_verifier.take(), rt.oauth_redirect_uri.take())
    };
    let (Some(verifier), Some(redirect_uri)) = (verifier, redirect_uri) else {
        return Err(crate::errors::AppError::from(
            "oauth: PKCE verifier missing — open Connect again and complete sign-in in one flow",
        ));
    };
    exchange_code_at(&ep.token, provider, cfg, code, &verifier, &redirect_uri).await
}

pub(crate) async fn exchange_code_at(
    token_url: &str,
    provider: &SyncProviderType,
    cfg: &SyncConfig,
    code: &str,
    verifier: &str,
    redirect_uri: &str,
) -> Result<OAuthTokens, crate::errors::AppError> {
    let mut body = vec![
        ("grant_type", "authorization_code".to_string()),
        ("code", code.to_string()),
        ("code_verifier", verifier.to_string()),
        ("redirect_uri", redirect_uri.to_string()),
    ];
    body.extend(client_fields(provider, cfg));
    post_token_form(token_url, &body, "", "oauth exchange").await
}

pub async fn refresh_oauth_token(
    provider: &SyncProviderType,
    cfg: &SyncConfig,
    tokens: &OAuthTokens,
) -> Result<OAuthTokens, crate::errors::AppError> {
    let ep = endpoints(provider).ok_or_else(|| crate::errors::AppError::from("provider has no oauth refresh"))?;
    refresh_token_at(&ep.token, provider, cfg, tokens).await
}

pub(crate) async fn refresh_token_at(
    token_url: &str,
    provider: &SyncProviderType,
    cfg: &SyncConfig,
    tokens: &OAuthTokens,
) -> Result<OAuthTokens, crate::errors::AppError> {
    let mut body = vec![
        ("grant_type", "refresh_token".to_string()),
        ("refresh_token", tokens.refresh_token.clone()),
    ];
    body.extend(client_fields(provider, cfg));
    post_token_form(token_url, &body, &tokens.refresh_token, "token refresh").await
}

async fn ensure_provider_access_token(provider: &SyncProviderType, cfg: &SyncConfig) -> Result<String, crate::errors::AppError> {
    let key = token_key(provider).ok_or_else(|| {
        crate::errors::AppError::from("provider has no oauth token")
    })?;
    let mut tokens = load_oauth_tokens(key)?.ok_or_else(|| {
        crate::errors::AppError::from("oauth tokens missing")
    })?;
    const REFRESH_MARGIN_MS: i64 = 5 * 60 * 1000;
    if tokens.expires_at <= now_ts() + REFRESH_MARGIN_MS {
        tokens = refresh_oauth_token(provider, cfg, &tokens).await?;
        save_oauth_tokens(key, &tokens)?;
    }
    Ok(tokens.access_token)
}

pub async fn provider_access_token(provider: &SyncProviderType, cfg: &SyncConfig) -> Result<Option<String>, crate::errors::AppError> {
    match provider {
        SyncProviderType::Gdrive | SyncProviderType::Dropbox | SyncProviderType::Onedrive => {
            Ok(Some(ensure_provider_access_token(provider, cfg).await?))
        }
        _ => Ok(None),
    }
}

/// Map OAuth/token errors to stable UI message keys.
pub fn sync_oauth_message_key(err: &crate::errors::AppError) -> Option<&'static str> {
    let msg = err.to_string().to_lowercase();
    if msg.contains("oauth sign-in expired") {
        return Some("sync_oauth_expired");
    }
    if msg.contains("oauth tokens missing") || msg.contains("provider has no oauth token") {
        return Some("sync_oauth_required");
    }
    if msg.contains("pkce verifier missing") {
        return Some("sync_oauth_pkce_missing");
    }
    if msg.contains("oauth exchange failed") || msg.contains("token refresh failed") {
        return Some("sync_oauth_required");
    }
    None
}

#[cfg(test)]
mod tests {
    /// Asks Google whether it accepts our client + redirect: an accepted request goes to the
    /// sign-in page, a rejected one to `/signin/oauth/error`. Network, so not in the default run:
    /// `cargo test --lib google_accepts -- --ignored`.
    fn google_accepts(auth_url: &str) -> bool {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .max_redirects(0)
            .http_status_as_error(false)
            .build()
            .into();
        let res = agent.get(auth_url).call().expect("google reachable");
        let location = res.headers().get("location").and_then(|v| v.to_str().ok()).unwrap_or_default();
        assert!(!location.is_empty(), "no redirect from Google: {}", res.status());
        !location.contains("/oauth/error")
    }

    fn test_url(provider: super::SyncProviderType, redirect: &str) -> url::Url {
        let cfg = super::SyncConfig::default();
        let challenge = super::pkce_challenge_s256("verifier-verifier-verifier-verifier-verifier");
        url::Url::parse(&super::authorize_url(&provider, &cfg, redirect, &challenge).unwrap()).unwrap()
    }

    /// Every provider: code flow with PKCE S256, state names the provider, offline access asked.
    #[test]
    fn authorize_urls_use_pkce_and_name_the_provider() {
        use super::SyncProviderType::*;
        for (provider, state, offline) in [
            (Gdrive, "gdrive", ("access_type", "offline")),
            (Dropbox, "dropbox", ("token_access_type", "offline")),
            (Onedrive, "onedrive", ("scope", super::ONEDRIVE_SCOPE)),
        ] {
            let u = test_url(provider, "subly://oauth/callback");
            let q: std::collections::HashMap<_, _> = u.query_pairs().into_owned().collect();
            assert_eq!(q["response_type"], "code");
            assert_eq!(q["code_challenge_method"], "S256");
            assert_eq!(q["state"], state);
            assert_eq!(q["redirect_uri"], "subly://oauth/callback");
            assert_eq!(q[offline.0], offline.1);
            assert!(!q.contains_key("client_secret"));
        }
    }

    #[test]
    #[ignore = "network: asks accounts.google.com"]
    fn google_accepts_the_desktop_client_and_loopback_redirect() {
        let u = test_url(super::SyncProviderType::Gdrive, "http://127.0.0.1:49152/");
        assert!(google_accepts(u.as_str()), "Google rejected {u}");
    }

    /// The iOS and Android clients accept the bundle-id scheme, not `subly://`.
    #[test]
    #[ignore = "network: asks accounts.google.com"]
    fn google_accepts_the_mobile_clients_redirect() {
        let url = |client: &str, redirect: &str| {
            format!(
                "https://accounts.google.com/o/oauth2/v2/auth?client_id={client}&redirect_uri={}&response_type=code&scope=https%3A%2F%2Fwww.googleapis.com%2Fauth%2Fdrive.appdata&code_challenge={}&code_challenge_method=S256",
                super::enc_query(redirect),
                super::pkce_challenge_s256("verifier-verifier-verifier-verifier-verifier"),
            )
        };
        for client in [
            "199851164787-m29tfbngup6auo0995fdon359go6qhpv.apps.googleusercontent.com", // iOS
            "199851164787-r1v2p4get26eei3lfd5bt872fl4tm46m.apps.googleusercontent.com", // Android
        ] {
            let ok = url(client, super::super::config::GDRIVE_MOBILE_REDIRECT_URI);
            assert!(google_accepts(&ok), "Google rejected {ok}");
            assert!(!google_accepts(&url(client, "subly://oauth/callback")), "{client} accepted subly://");
        }
    }

    fn tokens(refresh: &str) -> super::OAuthTokens {
        super::OAuthTokens { access_token: "old".into(), refresh_token: refresh.into(), expires_at: 0 }
    }

    /// Code exchange sends the PKCE verifier and redirect, no Dropbox secret; refresh keeps the
    /// old refresh token when the provider does not rotate it.
    #[tokio::test(flavor = "multi_thread")]
    async fn token_endpoint_exchange_and_refresh() {
        use wiremock::matchers::{body_string_contains, method};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(body_string_contains("grant_type=authorization_code"))
            .and(body_string_contains("code_verifier=v123"))
            .and(body_string_contains("redirect_uri=subly%3A%2F%2Foauth%2Fcallback"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "a1", "refresh_token": "r1", "expires_in": 14400
            })))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(body_string_contains("grant_type=refresh_token"))
            .and(body_string_contains("refresh_token=r1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "a2", "expires_in": 14400
            })))
            .mount(&server)
            .await;
        let cfg = super::SyncConfig { dropbox_app_key: "key123".into(), ..Default::default() };
        let dropbox = super::SyncProviderType::Dropbox;
        let t = super::exchange_code_at(&server.uri(), &dropbox, &cfg, "c1", "v123", "subly://oauth/callback")
            .await
            .unwrap();
        assert_eq!((t.access_token.as_str(), t.refresh_token.as_str()), ("a1", "r1"));
        let t = super::refresh_token_at(&server.uri(), &dropbox, &cfg, &t).await.unwrap();
        assert_eq!((t.access_token.as_str(), t.refresh_token.as_str()), ("a2", "r1"));
        for req in server.received_requests().await.unwrap() {
            let body = String::from_utf8_lossy(&req.body).to_string();
            assert!(body.contains("client_id=key123") && !body.contains("client_secret"), "{body}");
        }
    }

    /// A revoked/expired refresh token surfaces as "sign in again", not a generic sync error.
    #[tokio::test(flavor = "multi_thread")]
    async fn revoked_refresh_token_asks_to_sign_in_again() {
        use wiremock::{matchers::method, Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(400).set_body_json(serde_json::json!({
                "error": "invalid_grant", "error_description": "Token has been expired or revoked."
            })))
            .mount(&server)
            .await;
        let cfg = super::SyncConfig::default();
        let err = super::refresh_token_at(&server.uri(), &super::SyncProviderType::Gdrive, &cfg, &tokens("r0"))
            .await
            .unwrap_err();
        assert_eq!(super::sync_oauth_message_key(&err), Some("sync_oauth_expired"));
    }
}
