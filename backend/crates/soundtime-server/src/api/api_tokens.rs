//! Admin API — scoped, long-lived API tokens.
//!
//! Admins mint tokens for non-interactive clients (a media server, a script) and
//! revoke them. The plaintext token is returned exactly once, at mint time.
//! Authentication itself happens in `crate::auth::api_token`.

use axum::{
    extract::{Path, State},
    http::StatusCode,
    Extension, Json,
};
use sea_orm::entity::prelude::DateTimeWithTimeZone;
use sea_orm::{EntityTrait, QueryOrder};
use serde::{Deserialize, Serialize};
use soundtime_db::entities::{api_token as token_entity, user};
use soundtime_db::AppState;
use std::sync::Arc;
use uuid::Uuid;

use crate::auth::api_token::{self, ApiScope};
use crate::auth::middleware::AuthUser;

/// Longest lifetime an admin may request, in days.
const MAX_EXPIRY_DAYS: i64 = 36_500;

fn bad_request(message: &str) -> (StatusCode, Json<serde_json::Value>) {
    (
        StatusCode::BAD_REQUEST,
        Json(serde_json::json!({ "error": message })),
    )
}

fn not_found(message: &str) -> (StatusCode, Json<serde_json::Value>) {
    (
        StatusCode::NOT_FOUND,
        Json(serde_json::json!({ "error": message })),
    )
}

/// Token metadata as listed to admins. Never contains the token or its hash.
#[derive(Debug, Serialize)]
pub struct TokenResponse {
    pub id: Uuid,
    pub user_id: Uuid,
    pub username: Option<String>,
    pub name: String,
    pub scopes: Vec<String>,
    pub created_at: DateTimeWithTimeZone,
    pub last_used_at: Option<DateTimeWithTimeZone>,
    pub expires_at: Option<DateTimeWithTimeZone>,
    pub revoked_at: Option<DateTimeWithTimeZone>,
}

impl TokenResponse {
    fn from_model(model: token_entity::Model, username: Option<String>) -> Self {
        Self {
            id: model.id,
            user_id: model.user_id,
            username,
            name: model.name,
            scopes: api_token::parse_scopes(&model.scopes)
                .into_iter()
                .map(|scope| scope.as_str().to_string())
                .collect(),
            created_at: model.created_at,
            last_used_at: model.last_used_at,
            expires_at: model.expires_at,
            revoked_at: model.revoked_at,
        }
    }
}

/// Response of a mint: metadata plus the plaintext token, once.
#[derive(Debug, Serialize)]
pub struct MintResponse {
    pub token: String,
    #[serde(flatten)]
    pub details: TokenResponse,
}

#[derive(Debug, Serialize)]
pub struct TokenListResponse {
    pub tokens: Vec<TokenResponse>,
}

#[derive(Debug, Deserialize)]
pub struct MintRequest {
    pub name: String,
    /// Subset of `read`, `stream`, `write`.
    pub scopes: Vec<String>,
    /// Owner of the token. Defaults to the admin minting it.
    #[serde(default)]
    pub user_id: Option<Uuid>,
    /// Optional lifetime in days. Unset means the token does not expire.
    #[serde(default)]
    pub expires_in_days: Option<i64>,
}

/// POST /api/admin/api-tokens — mint a token, returning the plaintext once.
pub async fn mint_token(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    Json(body): Json<MintRequest>,
) -> Result<(StatusCode, Json<MintResponse>), (StatusCode, Json<serde_json::Value>)> {
    let name = body.name.trim();
    if name.is_empty() || name.chars().count() > 255 {
        return Err(bad_request("Token name must be 1-255 characters"));
    }

    if body.scopes.is_empty() {
        return Err(bad_request("At least one scope is required"));
    }
    let mut scopes = Vec::new();
    for raw in &body.scopes {
        match ApiScope::parse(raw) {
            Some(scope) if !scopes.contains(&scope) => scopes.push(scope),
            Some(_) => {}
            None => {
                return Err(bad_request(
                    "Scopes must be a subset of 'read', 'stream' and 'write'",
                ))
            }
        }
    }

    if let Some(days) = body.expires_in_days {
        if !(1..=MAX_EXPIRY_DAYS).contains(&days) {
            return Err(bad_request("expires_in_days must be between 1 and 36500"));
        }
    }

    let user_id = body.user_id.unwrap_or(auth.0.sub);
    let owner = user::Entity::find_by_id(user_id)
        .one(&state.db)
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": "Could not look up token owner" })),
            )
        })?
        .ok_or_else(|| not_found("Token owner not found"))?;
    if owner.is_banned {
        return Err(bad_request("Token owner is banned"));
    }

    let (model, plaintext) =
        api_token::issue(&state, user_id, name, &scopes, body.expires_in_days)
            .await
            .map_err(|_| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({ "error": "Could not create API token" })),
                )
            })?;

    let username = Some(owner.username);
    Ok((
        StatusCode::CREATED,
        Json(MintResponse {
            token: plaintext,
            details: TokenResponse::from_model(model, username),
        }),
    ))
}

/// GET /api/admin/api-tokens — list token metadata.
pub async fn list_tokens(
    State(state): State<Arc<AppState>>,
) -> Result<Json<TokenListResponse>, StatusCode> {
    let tokens = token_entity::Entity::find()
        .order_by_desc(token_entity::Column::CreatedAt)
        .all(&state.db)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    let users = user::Entity::find()
        .all(&state.db)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let names: std::collections::HashMap<Uuid, String> = users
        .into_iter()
        .map(|user| (user.id, user.username))
        .collect();

    Ok(Json(TokenListResponse {
        tokens: tokens
            .into_iter()
            .map(|model| {
                let username = names.get(&model.user_id).cloned();
                TokenResponse::from_model(model, username)
            })
            .collect(),
    }))
}

/// DELETE /api/admin/api-tokens/{id} — revoke a token.
pub async fn revoke_token(
    State(state): State<Arc<AppState>>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, (StatusCode, Json<serde_json::Value>)> {
    let known = token_entity::Entity::find_by_id(id)
        .one(&state.db)
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": "Could not look up API token" })),
            )
        })?;
    if known.is_none() {
        return Err(not_found("API token not found"));
    }

    let revoked = api_token::revoke(&state, id).await.map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": "Could not revoke API token" })),
        )
    })?;
    if !revoked {
        return Err((
            StatusCode::CONFLICT,
            Json(serde_json::json!({ "error": "API token is already revoked" })),
        ));
    }
    Ok(StatusCode::NO_CONTENT)
}
