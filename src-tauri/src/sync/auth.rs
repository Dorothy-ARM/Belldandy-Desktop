use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use regex::Regex;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::sync::client::{self, GoogleDriveError};
use crate::sync::gdrive::manager;

const SERVICE: &str = "misaka.dorothy1210.belldandy";
const LEGACY_SERVICE: &str = "moe.dorothy1210.belldandy";
const TOKEN_KEYS: [&str; 4] = ["accessToken", "refreshToken", "clientId", "tokenClientId"];
const CUSTOM_KEYS: [&str; 2] = ["customClientId", "customClientSecret"];
const SCOPE: &str = "https://www.googleapis.com/auth/drive.file";
const BUILTIN_CLIENT_ID: &str = match option_env!("BELLDANDY_GOOGLE_CLIENT_ID") {
    Some(id) if !id.is_empty() => id,
    _ => match option_env!("HOSHI_GOOGLE_CLIENT_ID") {
        Some(id) => id,
        None => "",
    },
};
const BUILTIN_CLIENT_SECRET: &str = match option_env!("BELLDANDY_GOOGLE_CLIENT_SECRET") {
    Some(secret) if !secret.is_empty() => secret,
    _ => match option_env!("HOSHI_GOOGLE_CLIENT_SECRET") {
        Some(secret) => secret,
        None => "",
    },
};

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OAuthConfigInfo {
    pub client_id: String,
    pub has_client_secret: bool,
    pub has_builtin: bool,
    pub is_custom: bool,
}

fn resolved_credentials() -> (String, String) {
    let custom_id = get_token("customClientId").unwrap_or_default().trim().to_string();
    let custom_secret = get_token("customClientSecret").unwrap_or_default().trim().to_string();
    if !custom_id.is_empty() {
        return (custom_id, custom_secret);
    }
    (BUILTIN_CLIENT_ID.trim().to_string(), BUILTIN_CLIENT_SECRET.trim().to_string())
}

pub fn get_oauth_config() -> OAuthConfigInfo {
    let custom_id = get_token("customClientId").unwrap_or_default().trim().to_string();
    let custom_secret = get_token("customClientSecret").unwrap_or_default().trim().to_string();
    let has_builtin = RE_CLIENT_ID.is_match(BUILTIN_CLIENT_ID.trim());
    if !custom_id.is_empty() {
        OAuthConfigInfo {
            client_id: custom_id,
            has_client_secret: !custom_secret.is_empty(),
            has_builtin,
            is_custom: true,
        }
    } else {
        OAuthConfigInfo {
            client_id: BUILTIN_CLIENT_ID.trim().to_string(),
            has_client_secret: !BUILTIN_CLIENT_SECRET.trim().is_empty(),
            has_builtin,
            is_custom: false,
        }
    }
}

pub async fn save_oauth_config(
    client_id: &str,
    client_secret: &str,
) -> Result<OAuthConfigInfo, String> {
    let id = client_id.trim();
    if !RE_CLIENT_ID.is_match(id) {
        return Err("Client ID 格式无效，应为 xxx.apps.googleusercontent.com".to_string());
    }
    let secret = client_secret.trim();
    let (previous_id, previous_secret) = resolved_credentials();
    let builtin_id = BUILTIN_CLIENT_ID.trim();
    let builtin_secret = BUILTIN_CLIENT_SECRET.trim();
    let prev_custom_id = get_token("customClientId");
    let prev_custom_secret = get_token("customClientSecret");
    let had_custom = prev_custom_id
        .as_deref()
        .is_some_and(|v| !v.trim().is_empty());
    let same_client = previous_id == id;
    if secret.is_empty() && (!same_client || previous_secret.is_empty()) {
        return Err("更换 Client ID 时必须同时填写对应的 Client Secret".to_string());
    }
    let client_changed = previous_id != id;

    // Keep built-in mode intact when saving the built-in client ID without a new secret.
    if !had_custom
        && secret.is_empty()
        && !builtin_id.is_empty()
        && id == builtin_id
        && !builtin_secret.is_empty()
    {
        return Ok(get_oauth_config());
    }

    let effective_secret = if !secret.is_empty() {
        secret.to_string()
    } else {
        previous_secret
    };
    if !effective_secret.is_empty() {
        save_token("customClientSecret", &effective_secret)?;
    }
    if let Err(error) = save_token("customClientId", id) {
        match prev_custom_secret {
            Some(old) => {
                let _ = save_token("customClientSecret", &old);
            }
            None => {
                credentials()?.delete(SERVICE, "customClientSecret").ok();
            }
        }
        if let Some(old_id) = prev_custom_id {
            let _ = save_token("customClientId", &old_id);
        }
        return Err(error);
    }
    if client_changed {
        clear_tokens()?;
        manager::reset_for_oauth_client_change()
            .await
            .map_err(|error| error.to_string())?;
    }
    Ok(get_oauth_config())
}

pub async fn clear_oauth_config() -> Result<OAuthConfigInfo, String> {
    let (previous_id, _) = resolved_credentials();
    let prev_custom_id = get_token("customClientId");
    let store = credentials()?;
    store.clear("customClientId")?;
    if let Err(error) = store.clear("customClientSecret") {
        if let Some(old_id) = prev_custom_id {
            let _ = save_token("customClientId", &old_id);
        }
        return Err(error);
    }
    let (next_id, _) = resolved_credentials();
    if previous_id != next_id {
        clear_tokens()?;
        manager::reset_for_oauth_client_change()
            .await
            .map_err(|error| error.to_string())?;
    }
    Ok(get_oauth_config())
}

static RE_CLIENT_ID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[0-9]+-[a-z0-9]+\.apps\.googleusercontent\.com$").unwrap());

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    refresh_token: Option<String>,
}

pub fn init_store() {
    #[cfg(target_os = "macos")]
    keyring_core::set_default_store(apple_native_keyring_store::keychain::Store::new().unwrap());
    #[cfg(windows)]
    keyring_core::set_default_store(windows_native_keyring_store::Store::new().unwrap());
}

// Serialize each read-through copy with writes and logout. Otherwise a pending
// legacy read could put a token back just after both entries were deleted.
static KEYRING_LOCK: Mutex<()> = Mutex::new(());
const CLEARED: &str = "<belldandy:credential-cleared>";

struct Credentials(Arc<keyring_core::CredentialStore>);

fn credentials() -> Result<Credentials, String> {
    keyring_core::get_default_store()
        .map(Credentials)
        .ok_or_else(|| "Credential store unavailable".to_string())
}

impl Credentials {
    fn get(&self, key: &str) -> Option<String> {
        let _guard = KEYRING_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let current = self.0.build(SERVICE, key, None).ok()?;
        match current.get_password() {
            Ok(value) => (value != CLEARED).then_some(value),
            Err(keyring_core::Error::NoEntry)
                if TOKEN_KEYS.contains(&key) || CUSTOM_KEYS.contains(&key) => {
                let legacy = self.0.build(LEGACY_SERVICE, key, None).ok()?;
                let value = legacy.get_password().ok()?;
                let _ = current.set_password(&value);
                Some(value)
            }
            // Never replace a newer secret on a transient access error.
            Err(_) => None,
        }
    }

    fn delete(&self, service: &str, key: &str) -> Result<(), String> {
        match self.0.build(service, key, None).and_then(|e| e.delete_credential()) {
            Ok(()) | Err(keyring_core::Error::NoEntry) => Ok(()),
            Err(error) => Err(format!("Failed to clear {service}/{key}: {error}")),
        }
    }

    fn clear(&self, key: &str) -> Result<(), String> {
        let _guard = KEYRING_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // Remove the fallback first. If the legacy store refuses deletion,
        // block re-import across restarts and report the failure to the caller.
        if let Err(error) = self.delete(LEGACY_SERVICE, key) {
            self.0.build(SERVICE, key, None)
                .and_then(|entry| entry.set_password(CLEARED))
                .map_err(|e| format!("{error}. Failed to disable {key}: {e}"))?;
            return Err(error);
        }
        self.delete(SERVICE, key)
    }

    fn clear_tokens(&self) -> Result<(), String> {
        let mut result = Ok(());
        for key in TOKEN_KEYS {
            // Try every key even if the store rejects one deletion.
            result = result.and(self.clear(key));
        }
        result
    }
}

fn get_token(key: &str) -> Option<String> {
    credentials().ok()?.get(key)
}

fn save_token(key: &str, value: &str) -> Result<(), String> {
    let _guard = KEYRING_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    credentials()?.0.build(SERVICE, key, None)
        .and_then(|entry| entry.set_password(value))
        .map_err(|e| format!("Failed to save {key}\n{e}"))
}

pub fn clear_tokens() -> Result<(), String> {
    credentials()?.clear_tokens()
}

fn not_authenticated() -> String {
    "Not authenticated\nPlease sign in".to_string()
}

pub fn is_authenticated() -> bool {
    if get_token("accessToken").is_none() || get_token("refreshToken").is_none() {
        return false;
    }
    let (current_id, _) = resolved_credentials();
    if current_id.is_empty() {
        return false;
    }
    if let Some(bound_id) = get_token("tokenClientId")
        && bound_id != current_id
    {
        return false;
    }
    true
}

pub fn access_token() -> Result<String, String> {
    get_token("accessToken").ok_or_else(not_authenticated)
}

pub async fn authenticate() -> Result<(), String> {
    let (client_id, _) = resolved_credentials();
    if !RE_CLIENT_ID.is_match(&client_id) {
        return Err("请先在同步设置中填写你的 Google Cloud Desktop OAuth Client ID 与 Secret".to_string());
    }

    manager::stop().await;
    let result = authorize().await;
    manager::start();
    result
}

async fn authorize() -> Result<(), String> {
    let (client_id, client_secret) = resolved_credentials();
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let redirect_uri = format!("http://127.0.0.1:{port}");

    let verifier = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let state = Uuid::new_v4().simple().to_string();

    let auth_url = format!(
        "https://accounts.google.com/o/oauth2/v2/auth?client_id={}&redirect_uri={}&response_type=code&scope={}&access_type=offline&prompt=consent&code_challenge={}&code_challenge_method=S256&state={}",
        urlencoding::encode(&client_id),
        urlencoding::encode(&redirect_uri),
        urlencoding::encode(SCOPE),
        challenge,
        state
    );
    open::that(auth_url).map_err(|e| e.to_string())?;

    let code = tauri::async_runtime::spawn_blocking(move || wait_for_code(listener, &state))
        .await
        .map_err(|e| e.to_string())??;

    let response = post_token_form(
        &[
            ("code", code.as_str()),
            ("client_id", client_id.as_str()),
            ("client_secret", client_secret.as_str()),
            ("redirect_uri", redirect_uri.as_str()),
            ("code_verifier", verifier.as_str()),
            ("grant_type", "authorization_code"),
        ],
        Duration::from_secs(60),
    )
    .await?;
    if !response.status().is_success() {
        return Err(format!(
            "Token exchange failed: {}",
            response.status().as_u16()
        ));
    }
    let tokens: TokenResponse = response.json().await.map_err(|e| e.to_string())?;
    let refresh = tokens
        .refresh_token
        .ok_or("Google did not return a refresh token")?;
    clear_tokens()?;
    if let Err(error) = save_token("accessToken", &tokens.access_token)
        .and_then(|_| save_token("refreshToken", &refresh))
        .and_then(|_| save_token("tokenClientId", &client_id))
    {
        clear_tokens()?;
        return Err(error);
    }
    manager::reset_cursor().map_err(|error| error.to_string())
}

async fn post_token_form(
    params: &[(&str, &str)],
    timeout: Duration,
) -> Result<reqwest::Response, String> {
    reqwest::Client::new()
        .post("https://oauth2.googleapis.com/token")
        .timeout(timeout)
        .form(params)
        .send()
        .await
        .map_err(|e| e.to_string())
}

pub async fn refresh_access_token() -> Result<String, GoogleDriveError> {
    let connection = client::connection_id();

    let Some(refresh_token) = get_token("refreshToken") else {
        return Err(not_authenticated().into());
    };

    let (client_id, client_secret) = resolved_credentials();
    let response = client::cancellable(post_token_form(
        &[
            ("client_id", client_id.as_str()),
            ("client_secret", client_secret.as_str()),
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token.as_str()),
        ],
        Duration::from_secs(10),
    ))
    .await??;

    client::check_connection(connection)?;
    crate::sync::task::check_cancellation()?;

    let status = response.status().as_u16();
    if status != 200 {
        let body = response.text().await.unwrap_or_default();
        let permanent = status == 401
            || (status == 400
                && serde_json::from_str::<serde_json::Value>(&body)
                    .ok()
                    .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(str::to_string))
                    .is_some_and(|err| {
                        matches!(
                            err.as_str(),
                            "invalid_grant" | "invalid_client" | "unauthorized_client"
                        )
                    }));
        if permanent {
            clear_tokens()?;
            return Err("Failed to refresh token\nPlease sign in again"
                .to_string()
                .into());
        }
        return Err(GoogleDriveError::Unavailable(format!(
            "Token refresh temporarily failed (HTTP {status})"
        )));
    }
    let tokens: TokenResponse = response.json().await.map_err(|e| e.to_string())?;
    save_token("accessToken", &tokens.access_token).ok();
    if let Some(rotated_refresh) = tokens.refresh_token.filter(|s| !s.is_empty()) {
        save_token("refreshToken", &rotated_refresh).ok();
    }
    Ok(tokens.access_token)
}

fn wait_for_code(listener: TcpListener, state: &str) -> Result<String, String> {
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let deadline = Instant::now() + Duration::from_secs(300);
    loop {
        match listener.accept() {
            Ok((mut stream, _)) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err("No callback URL received".to_string());
                }
                stream.set_nonblocking(false).ok();
                stream
                    .set_read_timeout(Some(remaining.min(Duration::from_secs(10))))
                    .ok();
                let mut line = String::new();
                let mut limited = std::io::Read::take(&stream, 8192);
                if BufReader::new(&mut limited).read_line(&mut line).is_err() {
                    continue;
                }
                let query = line
                    .split_whitespace()
                    .nth(1)
                    .and_then(|path| path.split_once('?'))
                    .map(|(_, q)| q.to_string());
                let Some(query) = query else {
                    respond(&mut stream, 404, "");
                    continue;
                };
                let params: HashMap<String, String> = query
                    .split('&')
                    .filter_map(|kv| kv.split_once('='))
                    .map(|(k, v)| {
                        let decoded = urlencoding::decode(v)
                            .map(|d| d.into_owned())
                            .unwrap_or_else(|_| v.to_string());
                        (k.to_string(), decoded)
                    })
                    .collect();
                if params.get("state").map(String::as_str) != Some(state) {
                    respond(&mut stream, 404, "");
                    continue;
                }
                if let Some(code) = params.get("code") {
                    respond(
                        &mut stream,
                        200,
                        "<html><meta charset=\"utf-8\"><body>已收到授权响应，请返回 Belldandy 完成登录。</body></html>",
                    );
                    return Ok(code.clone());
                }
                let error = params
                    .get("error")
                    .cloned()
                    .unwrap_or_else(|| "access_denied".to_string());
                respond(
                    &mut stream,
                    200,
                    "<html><body>You can close this window.</body></html>",
                );
                return Err(format!("Authorization failed: {error}"));
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                if Instant::now() >= deadline {
                    return Err("No callback URL received".to_string());
                }
                std::thread::sleep(Duration::from_millis(200));
            }
            Err(e) => return Err(e.to_string()),
        }
    }
}

fn respond(stream: &mut TcpStream, status: u16, body: &str) {
    let reason = if status == 200 { "OK" } else { "Not Found" };
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(response.as_bytes()).ok();
}

#[cfg(test)]
mod tests {
    use super::*;
    use keyring_core::{Entry, Error, mock};

    fn entry(store: &Credentials, service: &str, key: &str) -> Entry {
        store.0.build(service, key, None).unwrap()
    }

    fn fail_once(entry: &Entry) {
        entry.as_any().downcast_ref::<mock::Cred>().unwrap()
            .set_error(Error::Invalid("mock".into(), "unavailable".into()));
    }

    #[test]
    fn imports_only_known_keys_and_prefers_current_credentials() {
        let store = Credentials(mock::Store::new().unwrap());
        for key in TOKEN_KEYS.into_iter().chain(CUSTOM_KEYS) {
            let old = entry(&store, LEGACY_SERVICE, key);
            let new = entry(&store, SERVICE, key);
            old.set_password("legacy").unwrap();
            assert_eq!(store.get(key).as_deref(), Some("legacy"));
            assert_eq!(new.get_password().unwrap(), "legacy");
            new.set_password("new").unwrap();
            fail_once(&new);
            assert_eq!(store.get(key), None);
            assert_eq!(store.get(key).as_deref(), Some("new"));
            assert_eq!(old.get_password().unwrap(), "legacy");
        }
        entry(&store, LEGACY_SERVICE, "unrelated").set_password("old").unwrap();
        assert_eq!(store.get("unrelated"), None);
    }

    #[test]
    fn logout_clears_both_services_and_preserves_custom_client() {
        let store = Credentials(mock::Store::new().unwrap());
        for key in TOKEN_KEYS.into_iter().chain(CUSTOM_KEYS) {
            entry(&store, LEGACY_SERVICE, key).set_password("legacy").unwrap();
        }
        assert!(store.get("accessToken").is_some());
        store.clear_tokens().unwrap();
        store.clear_tokens().unwrap();
        for key in TOKEN_KEYS {
            assert_eq!(store.get(key), None);
            assert!(matches!(entry(&store, LEGACY_SERVICE, key).get_password(), Err(Error::NoEntry)));
        }
        for key in CUSTOM_KEYS {
            assert_eq!(store.get(key).as_deref(), Some("legacy"));
            store.clear(key).unwrap();
            assert_eq!(store.get(key), None);
            assert!(matches!(entry(&store, LEGACY_SERVICE, key).get_password(), Err(Error::NoEntry)));
        }
    }

    #[test]
    fn failed_legacy_delete_blocks_reimport_and_allows_retry() {
        let store = Credentials(mock::Store::new().unwrap());
        let old = entry(&store, LEGACY_SERVICE, "accessToken");
        old.set_password("old").unwrap();
        entry(&store, LEGACY_SERVICE, "refreshToken").set_password("refresh").unwrap();
        fail_once(&old);
        assert!(store.clear_tokens().is_err());
        assert_eq!(old.get_password().unwrap(), "old");
        assert_eq!(store.get("accessToken"), None);
        assert_eq!(store.get("refreshToken"), None);
        store.clear_tokens().unwrap();
        assert!(matches!(old.get_password(), Err(Error::NoEntry)));
        assert_eq!(store.get("accessToken"), None);
    }
}
