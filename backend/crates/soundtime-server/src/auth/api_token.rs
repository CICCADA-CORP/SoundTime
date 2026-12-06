//! Long-lived, scoped API tokens.
//!
//! Interactive clients log in and carry a 15 minute access token plus a 7 day
//! refresh token. Clients that cannot run that cycle — a media server pulling
//! the library and streaming tracks, for example — use an API token instead:
//! one opaque `st_…` string with a fixed, narrow set of scopes, revocable by an
//! admin and without an expiry unless the admin sets one.
//!
//! Only the SHA-256 digest of a token is stored, so a database leak does not
//! hand out usable credentials. The digest is enough because the token itself
//! carries 256 bits of entropy generated on this server, unlike a user password.

use chrono::{Duration, Utc};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use soundtime_db::entities::api_token as token_entity;
use soundtime_db::entities::user;
use soundtime_db::AppState;

use super::jwt::{Claims, TokenType};

/// Prefix that marks a bearer value as an API token rather than a JWT.
pub const TOKEN_PREFIX: &str = "st_";

/// Entropy of a freshly minted token, in bytes.
const TOKEN_BYTES: usize = 32;

/// A permission an API token may carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiScope {
    /// Read library data and artwork on private instances.
    Read,
    /// Open audio streams (`/tracks/{id}/stream`, `/media/*` audio).
    Stream,
    /// Modify state (non-GET requests), including play reporting.
    Write,
}

impl ApiScope {
    pub const ALL: [ApiScope; 3] = [ApiScope::Read, ApiScope::Stream, ApiScope::Write];

    pub fn as_str(self) -> &'static str {
        match self {
            ApiScope::Read => "read",
            ApiScope::Stream => "stream",
            ApiScope::Write => "write",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        ApiScope::ALL
            .into_iter()
            .find(|scope| scope.as_str() == value.trim())
    }
}

impl std::fmt::Display for ApiScope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// SHA-256 digest of a token, lowercase hex.
pub fn hash_token(token: &str) -> String {
    let digest = Sha256::digest(token.as_bytes());
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// Mint a token. Returns `(plaintext, hash)`; only the hash is persisted.
pub fn generate_token() -> (String, String) {
    use base64::Engine;
    use rand::RngCore;

    let mut raw = [0u8; TOKEN_BYTES];
    rand::rng().fill_bytes(&mut raw);
    let plaintext = format!(
        "{TOKEN_PREFIX}{}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw)
    );
    let hash = hash_token(&plaintext);
    (plaintext, hash)
}

/// Parse the stored scope list.
pub fn parse_scopes(raw: &str) -> Vec<ApiScope> {
    raw.split(',')
        .filter_map(ApiScope::parse)
        .collect::<Vec<_>>()
}

/// Render scopes for storage, preserving the canonical order.
pub fn format_scopes(scopes: &[ApiScope]) -> String {
    ApiScope::ALL
        .into_iter()
        .filter(|scope| scopes.contains(scope))
        .map(ApiScope::as_str)
        .collect::<Vec<_>>()
        .join(",")
}

/// Whether a bearer value is an API token rather than a JWT.
pub fn is_api_token(value: &str) -> bool {
    value.starts_with(TOKEN_PREFIX)
}

/// Whether the claims carry the given scope.
///
/// Claims without a scope list come from an interactive JWT session and keep
/// full user access.
pub fn has_scope(claims: &Claims, scope: ApiScope) -> bool {
    match claims.scopes.as_deref() {
        None => true,
        Some(scopes) => scopes.iter().any(|s| s == scope.as_str()),
    }
}

/// Resolve a plaintext API token to the claims of its owning user.
///
/// Returns `None` for unknown, revoked, expired tokens and for banned users, so
/// callers can treat every failure the same way.
pub async fn authenticate(state: &AppState, token: &str) -> Option<Claims> {
    if !is_api_token(token) {
        return None;
    }
    let hash = hash_token(token);
    let row = token_entity::Entity::find()
        .filter(token_entity::Column::TokenHash.eq(hash))
        .filter(token_entity::Column::RevokedAt.is_null())
        .one(&state.db)
        .await
        .ok()
        .flatten()?;

    let now = Utc::now().fixed_offset();
    if let Some(expires_at) = row.expires_at {
        if expires_at <= now {
            return None;
        }
    }

    let owner = user::Entity::find_by_id(row.user_id)
        .one(&state.db)
        .await
        .ok()
        .flatten()?;
    if owner.is_banned {
        return None;
    }

    // Best effort: a failed touch must not reject an otherwise valid token.
    let mut active: token_entity::ActiveModel = row.clone().into();
    active.last_used_at = Set(Some(now));
    let _ = active.update(&state.db).await;

    Some(Claims {
        sub: owner.id,
        username: owner.username,
        role: owner.role.as_str().to_string(),
        token_type: TokenType::Access,
        iat: row.created_at.timestamp(),
        exp: row
            .expires_at
            .map(|e| e.timestamp())
            .unwrap_or_else(|| (Utc::now() + Duration::days(36500)).timestamp()),
        scopes: Some(
            parse_scopes(&row.scopes)
                .into_iter()
                .map(|s| s.as_str().to_string())
                .collect(),
        ),
    })
}

/// Create a token for `user_id` and return `(model, plaintext)`.
pub async fn issue(
    state: &AppState,
    user_id: Uuid,
    name: &str,
    scopes: &[ApiScope],
    expires_in_days: Option<i64>,
) -> Result<(token_entity::Model, String), sea_orm::DbErr> {
    let (plaintext, hash) = generate_token();
    let now = Utc::now().fixed_offset();
    let active = token_entity::ActiveModel {
        id: Set(Uuid::new_v4()),
        user_id: Set(user_id),
        name: Set(name.to_string()),
        token_hash: Set(hash),
        scopes: Set(format_scopes(scopes)),
        created_at: Set(now),
        last_used_at: Set(None),
        expires_at: Set(expires_in_days.map(|days| now + Duration::days(days))),
        revoked_at: Set(None),
    };
    let model = active.insert(&state.db).await?;
    Ok((model, plaintext))
}

/// Revoke a token. Returns `false` when it does not exist or was already revoked.
pub async fn revoke(state: &AppState, id: Uuid) -> Result<bool, sea_orm::DbErr> {
    let Some(row) = token_entity::Entity::find_by_id(id).one(&state.db).await? else {
        return Ok(false);
    };
    if row.revoked_at.is_some() {
        return Ok(false);
    }
    let mut active: token_entity::ActiveModel = row.into();
    active.revoked_at = Set(Some(Utc::now().fixed_offset()));
    active.update(&state.db).await?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claims_with(scopes: Option<Vec<&str>>) -> Claims {
        Claims {
            sub: Uuid::nil(),
            username: "tester".into(),
            role: "user".into(),
            token_type: TokenType::Access,
            iat: 0,
            exp: i64::MAX,
            scopes: scopes.map(|list| list.into_iter().map(str::to_string).collect()),
        }
    }

    #[test]
    fn token_carries_prefix_and_hashes_consistently() {
        let (plaintext, hash) = generate_token();
        assert!(plaintext.starts_with(TOKEN_PREFIX));
        assert_eq!(hash, hash_token(&plaintext));
        assert_eq!(hash.len(), 64);
        assert!(!plaintext.contains(&hash));
    }

    #[test]
    fn tokens_are_unique() {
        let (a, _) = generate_token();
        let (b, _) = generate_token();
        assert_ne!(a, b);
    }

    #[test]
    fn scope_round_trip_is_canonical() {
        let raw = format_scopes(&[ApiScope::Write, ApiScope::Read]);
        assert_eq!(raw, "read,write");
        assert_eq!(parse_scopes(&raw), vec![ApiScope::Read, ApiScope::Write]);
        assert!(parse_scopes("read,nonsense").contains(&ApiScope::Read));
        assert_eq!(parse_scopes("nonsense"), Vec::<ApiScope>::new());
    }

    #[test]
    fn jwt_claims_keep_full_access() {
        let claims = claims_with(None);
        for scope in ApiScope::ALL {
            assert!(has_scope(&claims, scope));
        }
    }

    #[test]
    fn api_token_scopes_are_enforced() {
        let read_only = claims_with(Some(vec!["read"]));
        assert!(has_scope(&read_only, ApiScope::Read));
        assert!(!has_scope(&read_only, ApiScope::Stream));
        assert!(!has_scope(&read_only, ApiScope::Write));

        let streaming = claims_with(Some(vec!["read", "stream"]));
        assert!(has_scope(&streaming, ApiScope::Stream));
        assert!(!has_scope(&streaming, ApiScope::Write));
    }

    #[test]
    fn api_tokens_are_detected_by_prefix() {
        let (plaintext, _) = generate_token();
        assert!(is_api_token(&plaintext));
        assert!(!is_api_token("eyJhbGciOiJIUzI1NiJ9.payload.signature"));
    }
}
