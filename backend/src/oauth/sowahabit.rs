//! Confidential client and isolated token families for the SowaHabit integration.

use std::collections::{HashMap, HashSet};

use axum::http::StatusCode;
use axum::response::Response;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use chrono::Duration;
use reqwest::Url;
use sha2::{Digest, Sha256};
use sqlx::{Any, Transaction};
use subtle::ConstantTimeEq;

use super::{
    iso_in, lock_code_grant, mark_grant_used, pkce_challenge, token_response, OAuthAccess,
    OAuthError, ACCESS_TOKEN_SECS, REFRESH_TOKEN_DAYS,
};
use crate::auth::{hash_token, now_iso, random_token};
use crate::error::ApiResult;
use crate::models::User;
use crate::AppState;

pub(super) const CLIENT_ID: &str = "sowahabit";
pub(super) const REDIRECT_URI: &str = "https://app.sowahabit.com/api/toodue/oauth/callback";
pub(super) const RESOURCE: &str = "https://app.toodue.com/mcp";
pub const SCOPE: &str = "sowahabit_tasks";
pub(super) const ACCESS_PREFIX: &str = "tdue_at_sh_";
const REFRESH_PREFIX: &str = "tdue_rt_sh_";
pub(super) const REVOCATION_PREFIX: &str = "tdue_rv_sh_";

pub(super) fn is_credential(token: &str) -> bool {
    [ACCESS_PREFIX, REFRESH_PREFIX, REVOCATION_PREFIX]
        .iter()
        .any(|prefix| token.starts_with(prefix))
}

#[derive(Clone)]
pub struct SowahabitSecret([u8; 32]);

impl SowahabitSecret {
    pub fn from_env() -> Option<Self> {
        let value = std::env::var("SOWAHABIT_OAUTH_CLIENT_SECRET").ok()?;
        let secret = Self::from_value(&value);
        if secret.is_none() {
            tracing::warn!(
                "SowaHabit OAuth disabled because its client secret is weak or malformed"
            );
        }
        secret
    }

    pub(super) fn from_value(value: &str) -> Option<Self> {
        // A length and diversity floor rejects empty values, placeholders and repeated characters.
        // Configure a randomly generated secret (see the deployment documentation).
        if value.len() < 32 || !value.bytes().all(|byte| byte.is_ascii_graphic()) {
            return None;
        }
        let distinct = value.bytes().collect::<HashSet<_>>().len();
        (distinct >= 12).then(|| Self(Sha256::digest(value.as_bytes()).into()))
    }

    fn authenticate(st: &AppState, supplied: Option<&str>) -> Result<(), OAuthError> {
        let (Some(configured), Some(supplied)) = (&st.sowahabit_secret, supplied) else {
            return Err(invalid_client());
        };
        let supplied: [u8; 32] = Sha256::digest(supplied.as_bytes()).into();
        if bool::from(configured.0.ct_eq(&supplied)) {
            Ok(())
        } else {
            Err(invalid_client())
        }
    }
}

fn invalid_client() -> OAuthError {
    OAuthError::bad("invalid_client", "client authentication failed")
}

pub(super) fn reserves_scope(scope: &str) -> bool {
    scope.split_whitespace().any(|scope| scope == SCOPE)
}

pub(super) fn reserved_metadata(
    client_id: Option<&str>,
    name: &str,
    redirect_uris: &[String],
) -> bool {
    client_id == Some(CLIENT_ID)
        || name.eq_ignore_ascii_case("SowaHabit")
        || redirect_uris.iter().any(|uri| {
            Url::parse(uri).is_ok_and(|url| {
                url.scheme() == "https"
                    && url.host_str() == Some("app.sowahabit.com")
                    && url.path() == "/api/toodue/oauth/callback"
            })
        })
}

fn valid_verifier(value: &str) -> bool {
    (43..=128).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~".contains(&b))
}

pub(super) fn valid_challenge(value: &str) -> bool {
    value.len() == 43
        && URL_SAFE_NO_PAD
            .decode(value)
            .is_ok_and(|bytes| bytes.len() == 32)
}

pub(super) async fn token(
    st: &AppState,
    form: &HashMap<String, String>,
) -> Result<Response, OAuthError> {
    let get = |key| form.get(key).map(String::as_str);
    SowahabitSecret::authenticate(st, get("client_secret"))?;
    if get("scope").is_some_and(|scope| scope != SCOPE) {
        return Err(OAuthError::bad(
            "invalid_scope",
            "scope must be sowahabit_tasks",
        ));
    }
    if get("resource").is_some_and(|resource| resource != RESOURCE) {
        return Err(OAuthError::bad("invalid_target", "unknown resource"));
    }
    let invalid_code =
        || OAuthError::bad("invalid_grant", "authorization code or binding is invalid");
    let invalid_refresh =
        || OAuthError::bad("invalid_grant", "refresh token is invalid or expired");
    let mut tx = st.db.pool.begin().await?;
    let handle;
    let family_hash;
    let refresh_expires = iso_in(Duration::days(REFRESH_TOKEN_DAYS));
    match get("grant_type") {
        Some("authorization_code") => {
            let code = get("code").ok_or_else(invalid_code)?;
            let verifier = get("code_verifier")
                .filter(|v| valid_verifier(v))
                .ok_or_else(invalid_code)?;
            if get("redirect_uri") != Some(REDIRECT_URI) {
                return Err(invalid_code());
            }
            let code_hash = hash_token(code);
            // Lock the grant before the code. Settings deletes the grant and cascades to its codes.
            let (grant_id, _, _) = lock_code_grant(&mut tx, &code_hash, true)
                .await?
                .ok_or_else(invalid_code)?;
            let consumed = sqlx::query(&*crate::db::sql(
                "DELETE FROM oauth_codes WHERE code_hash = ? AND grant_id = ? AND redirect_uri = ? \
                 AND scope = ? AND code_challenge = ? AND expires_at > ?",
            ))
            .bind(code_hash)
            .bind(grant_id)
            .bind(REDIRECT_URI)
            .bind(SCOPE)
            .bind(pkce_challenge(verifier))
            .bind(now_iso())
            .execute(&mut *tx)
            .await?;
            if consumed.rows_affected() == 0 {
                return Err(invalid_code());
            }
            handle = format!("{REVOCATION_PREFIX}{}", random_token());
            family_hash = hash_token(&handle);
            sqlx::query(&*crate::db::sql(
                "INSERT INTO oauth_sowahabit_families (revocation_hash, grant_id, expires_at) VALUES (?, ?, ?)",
            ))
            .bind(&family_hash)
            .bind(grant_id)
            .bind(&refresh_expires)
            .execute(&mut *tx)
            .await?;
        }
        Some("refresh_token") => {
            let refresh = get("refresh_token").ok_or_else(invalid_refresh)?;
            let (family, _) = refresh
                .strip_prefix(REFRESH_PREFIX)
                .and_then(|value| value.split_once('.'))
                .ok_or_else(invalid_refresh)?;
            handle = family.to_string();
            family_hash = hash_token(&handle);
            // This first write takes the family lock shared with revoke and starts
            // the SQLite write transaction before reading or consuming any token.
            let updated = sqlx::query(&*crate::db::sql(
                "UPDATE oauth_sowahabit_families SET expires_at = ? WHERE revocation_hash = ? AND expires_at > ?",
            ))
            .bind(&refresh_expires)
            .bind(&family_hash)
            .bind(now_iso())
            .execute(&mut *tx)
            .await?;
            if updated.rows_affected() == 0 {
                return Err(invalid_refresh());
            }
            let deleted = sqlx::query(&*crate::db::sql(
                "DELETE FROM oauth_sowahabit_tokens WHERE token_hash = ? AND revocation_hash = ?                  AND kind = 'refresh' AND expires_at > ?",
            ))
            .bind(hash_token(refresh))
            .bind(&family_hash)
            .bind(now_iso())
            .execute(&mut *tx)
            .await?;
            if deleted.rows_affected() == 0 {
                return Err(invalid_refresh());
            }
        }
        _ => {
            return Err(OAuthError::bad(
                "unsupported_grant_type",
                "grant_type must be authorization_code or refresh_token",
            ))
        }
    }
    let response = issue_tokens(&mut tx, &family_hash, handle, refresh_expires).await?;
    tx.commit().await?;
    Ok(response)
}

async fn issue_tokens(
    tx: &mut Transaction<'_, Any>,
    family_hash: &str,
    handle: String,
    refresh_expires: String,
) -> Result<Response, OAuthError> {
    let access = format!("{ACCESS_PREFIX}{}", random_token());
    // The refresh credential carries the stable handle so the server can return it
    // after rotation without persisting any recoverable credential.
    let refresh = format!("{REFRESH_PREFIX}{handle}.{}", random_token());
    for (token, kind, expires) in [
        (
            &access,
            "access",
            iso_in(Duration::seconds(ACCESS_TOKEN_SECS)),
        ),
        (&refresh, "refresh", refresh_expires),
    ] {
        sqlx::query(&*crate::db::sql(
            "INSERT INTO oauth_sowahabit_tokens (token_hash, revocation_hash, kind, expires_at) VALUES (?, ?, ?, ?)",
        ))
        .bind(hash_token(token))
        .bind(family_hash)
        .bind(kind)
        .bind(expires)
        .execute(&mut **tx)
        .await?;
    }
    Ok(token_response(access, refresh, SCOPE, Some(handle)))
}

pub(super) async fn revoke(
    st: &AppState,
    form: &HashMap<String, String>,
) -> Result<StatusCode, OAuthError> {
    if form.get("client_id").map(String::as_str) != Some(CLIENT_ID) {
        return Err(invalid_client());
    }
    SowahabitSecret::authenticate(st, form.get("client_secret").map(String::as_str))?;
    let handle = form
        .get("token")
        .filter(|token| !token.is_empty())
        .ok_or_else(|| OAuthError::bad("invalid_request", "token is required"))?;
    let hash = hash_token(handle);
    sqlx::query(&*crate::db::sql(
        "DELETE FROM oauth_sowahabit_families WHERE revocation_hash = ? OR revocation_hash = \
         (SELECT revocation_hash FROM oauth_sowahabit_tokens WHERE token_hash = ?)",
    ))
    .bind(&hash)
    .bind(&hash)
    .execute(&st.db.pool)
    .await?;
    Ok(StatusCode::OK)
}

pub(super) async fn access_from_token(
    st: &AppState,
    token: &str,
) -> ApiResult<Option<OAuthAccess>> {
    if st.sowahabit_secret.is_none() {
        return Ok(None);
    }
    let now = now_iso();
    let row: Option<(i64, String, String, i64)> = sqlx::query_as(&*crate::db::sql(
        "SELECT u.id, u.email, u.name, g.id FROM oauth_sowahabit_tokens t          JOIN oauth_sowahabit_families f ON f.revocation_hash = t.revocation_hash          JOIN oauth_grants g ON g.id = f.grant_id JOIN users u ON u.id = g.user_id          WHERE t.token_hash = ? AND t.kind = 'access' AND t.expires_at > ? AND f.expires_at > ?          AND g.client_id = ? AND g.scope = ?",
    ))
    .bind(hash_token(token))
    .bind(&now)
    .bind(&now)
    .bind(CLIENT_ID)
    .bind(SCOPE)
    .fetch_optional(&st.db.pool)
    .await?;
    let Some((id, email, name, grant_id)) = row else {
        return Ok(None);
    };
    mark_grant_used(st, grant_id).await?;
    Ok(Some(OAuthAccess {
        user: User { id, email, name },
        scopes: vec![SCOPE],
    }))
}
