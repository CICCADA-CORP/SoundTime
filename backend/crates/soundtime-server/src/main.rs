use axum::{
    extract::DefaultBodyLimit,
    http::{
        header::{ACCEPT, AUTHORIZATION, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_TYPE},
        HeaderValue,
    },
    middleware as axum_middleware,
    routing::{get, post},
    Extension, Json, Router,
};
use serde::Serialize;
use soundtime_db::AppState;
use std::net::SocketAddr;
use std::sync::Arc;
use tower_governor::{governor::GovernorConfigBuilder, GovernorLayer};
use tower_http::{
    cors::{AllowOrigin, CorsLayer},
    set_header::SetResponseHeaderLayer,
    trace::TraceLayer,
};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

mod api;
mod auth;
mod cluster;
#[allow(dead_code)] // Public API for future recommendation endpoints (Phase 4.5+)
mod embeddings;
mod legacy_singles;
mod listing_worker;
pub mod metadata_lookup;
mod p2p_logs;
mod publications;
mod storage_catalog;
mod storage_worker;
mod trending;

#[derive(Serialize)]
struct ApiStatus {
    status: &'static str,
    version: &'static str,
}

fn valid_signing_secret(secret: &str) -> bool {
    secret.trim().len() >= 32
        && !matches!(
            secret.trim(),
            "dev-secret-change-me-in-production"
                | "dev-secret-change-in-production"
                | "change-me-to-a-secure-random-string"
                | "change-me-to-a-secure-random-string-min-32-chars"
                | "generate_a_long_random_string_here"
                | "<generate with: openssl rand -base64 32>"
        )
}

#[test]
fn production_signing_secret_rejects_empty_and_documented_values() {
    assert!(!valid_signing_secret(""));
    assert!(!valid_signing_secret(
        "change-me-to-a-secure-random-string-min-32-chars"
    ));
    assert!(valid_signing_secret(
        &uuid::Uuid::new_v4().simple().to_string()
    ));
}

/// Resolve the P2P boot configuration after migrations have made settings available.
async fn load_p2p_config(db: &impl sea_orm::ConnectionTrait) -> soundtime_p2p::P2pConfig {
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
    use soundtime_db::entities::instance_setting;

    let stored = instance_setting::Entity::find()
        .filter(instance_setting::Column::Key.eq("p2p_explicit_catalog"))
        .one(db)
        .await
        .map_err(|error| {
            tracing::warn!(%error, "failed to read P2P catalogue setting; using environment")
        })
        .ok()
        .flatten()
        .map(|setting| setting.value);
    soundtime_p2p::P2pConfig::from_env_with_catalog_setting(stored.as_deref())
}

#[tokio::main]
async fn main() {
    dotenvy::dotenv().ok();

    tracing_subscriber::registry()
        .with(tracing_subscriber::fmt::layer())
        .with(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
                // Default: show info for our crates, reduce iroh relay/net noise
                tracing_subscriber::EnvFilter::new(
                    "info,iroh_relay=warn,iroh_net_report=warn,iroh=warn,netwatch=warn,portmapper=warn",
                )
            }),
        )
        .with(p2p_logs::P2pLogLayer::new())
        .init();

    // Database connection
    let role = cluster::Role::configured();
    let db_config = soundtime_db::DatabaseConfig::from_env();
    tracing::info!("connecting to database...");
    let db = match role {
        cluster::Role::Worker => {
            // Migration, lease acquisition and subsequent renewals are sequential.
            // Keep one dedicated session available while the serving pool is busy.
            let control = soundtime_db::DatabaseConfig {
                min_connections: 1,
                max_connections: 1,
                ..db_config.clone()
            };
            soundtime_db::connect_named(&control, Some("soundtime/worker-lease".into())).await
        }
        cluster::Role::Catalogue => {
            soundtime_db::connect_named(&db_config, Some("soundtime/catalog-http".into())).await
        }
        cluster::Role::Standalone => soundtime_db::connect(&db_config).await,
    }
    .expect("failed to connect to database");

    // Run migrations
    tracing::info!("running database migrations...");
    soundtime_migration::Migrator::up_locked(&db)
        .await
        .expect("failed to run migrations");
    tracing::info!("migrations complete");
    // Build application state
    let jwt_secret = std::env::var("JWT_SECRET")
        .unwrap_or_else(|_| "dev-secret-change-me-in-production".to_string());

    if !valid_signing_secret(&jwt_secret) {
        if std::env::var("SOUNDTIME_ENV").as_deref() == Ok("production") {
            panic!("Set JWT_SECRET to a random secret of at least 32 bytes before starting in production");
        }
        tracing::warn!("JWT_SECRET is short or uses a documented placeholder");
    }
    let domain = std::env::var("SOUNDTIME_DOMAIN").unwrap_or_else(|_| "localhost:8080".to_string());
    if role == cluster::Role::Catalogue {
        cluster::serve_catalogue(db, domain, jwt_secret).await;
        return;
    }
    // Returning to the standalone profile takes over the existing generation too.
    let fenced = role == cluster::Role::Worker || cluster::has_lease(&db).await;
    let db = if fenced {
        let active = cluster::claim(db, &db_config).await;
        tokio::spawn(soundtime_db::media_access::watch_policy(active.clone()));
        active
    } else {
        db
    };
    let search_db = db.clone();
    tokio::spawn(async move {
        loop {
            match soundtime_db::federation::refresh_search_batch(&search_db, 256).await {
                Ok(processed) if processed > 0 => tokio::task::yield_now().await,
                Ok(_) => tokio::time::sleep(std::time::Duration::from_secs(2)).await,
                Err(error) => {
                    tracing::warn!(%error, "retrying the catalogue search index refresh");
                    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                }
            }
        }
    });
    let projection_db = db.clone();
    tokio::spawn(async move {
        loop {
            match soundtime_db::federation::backfill_batch(&projection_db, 256).await {
                Ok(0) => break,
                Ok(_) => tokio::task::yield_now().await,
                Err(error) => {
                    tracing::warn!(%error, "retrying the publication backfill");
                    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                }
            }
        }
        // Historical original files now have a publication on standalone instances too.
        match embeddings::backfill_embeddings(&projection_db).await {
            Ok(count) if count > 0 => {
                tracing::info!(count, "Local track embedding backfill complete")
            }
            Err(error) => tracing::warn!(%error, "Local track embedding backfill failed"),
            _ => {}
        }
    });

    tracing::info!("instance domain: {}", domain);

    // Last.fm integration validation
    if std::env::var("LASTFM_API_KEY").is_ok() && std::env::var("LASTFM_API_SECRET").is_err() {
        tracing::error!("LASTFM_API_KEY is set but LASTFM_API_SECRET is missing.");
    }
    if std::env::var("LASTFM_API_KEY").is_ok() {
        tracing::info!("Last.fm scrobbling enabled");
    }

    // Initialize storage backend (S3 or local)
    let storage: Arc<dyn soundtime_audio::StorageBackend> = match std::env::var("STORAGE_BACKEND")
        .unwrap_or_default()
        .as_str()
    {
        "s3" => {
            tracing::info!("initializing S3 storage backend");
            let endpoint = std::env::var("S3_ENDPOINT").ok();
            let region = std::env::var("S3_REGION").unwrap_or_else(|_| "us-east-1".to_string());
            let access_key = std::env::var("S3_ACCESS_KEY")
                .expect("S3_ACCESS_KEY is required when STORAGE_BACKEND=s3");
            let secret_key = std::env::var("S3_SECRET_KEY")
                .expect("S3_SECRET_KEY is required when STORAGE_BACKEND=s3");
            let bucket =
                std::env::var("S3_BUCKET").expect("S3_BUCKET is required when STORAGE_BACKEND=s3");
            let prefix = std::env::var("S3_PREFIX").unwrap_or_default();

            Arc::new(
                soundtime_audio::S3Storage::from_config(
                    endpoint.as_deref(),
                    &region,
                    &access_key,
                    &secret_key,
                    &bucket,
                    &prefix,
                )
                .await
                .expect("failed to initialize S3 storage"),
            )
        }
        _ => {
            tracing::info!("using local filesystem storage backend");
            Arc::new(soundtime_audio::AudioStorage::from_env())
        }
    };

    // Optionally start the P2P node
    let p2p: Option<Arc<dyn std::any::Any + Send + Sync>> = {
        let p2p_enabled = std::env::var("P2P_ENABLED")
            .unwrap_or_default()
            .eq_ignore_ascii_case("true");
        if p2p_enabled {
            tracing::info!("starting P2P node (iroh)...");
            let p2p_config = load_p2p_config(&db).await;
            match soundtime_p2p::P2pNode::start_with_storage(
                p2p_config,
                db.clone(),
                storage.clone(),
            )
            .await
            {
                Ok(node) => {
                    tracing::info!(node_id = %node.node_id(), "P2P node started");
                    Some(node as Arc<dyn std::any::Any + Send + Sync>)
                }
                Err(e) => {
                    if fenced {
                        panic!("cannot start federation owner: {e}");
                    }
                    tracing::error!("failed to start P2P node: {e}");
                    tracing::warn!("continuing without P2P support");
                    None
                }
            }
        } else {
            None
        }
    };

    // ─── Plugin system (opt-in) ──────────────────────────────────────
    let plugins: Option<Arc<dyn std::any::Any + Send + Sync>> = {
        let plugin_enabled = std::env::var("PLUGIN_ENABLED")
            .unwrap_or_default()
            .eq_ignore_ascii_case("true");
        if plugin_enabled {
            tracing::info!("initializing plugin system...");
            match soundtime_plugin::PluginRegistry::new(
                &db,
                &domain,
                soundtime_p2p::build_version(),
            )
            .await
            {
                Ok(registry) => {
                    let registry = Arc::new(registry);
                    registry.load_enabled_plugins().await;
                    tracing::info!(
                        loaded = registry.loaded_count().await,
                        "plugin system ready"
                    );
                    Some(registry as Arc<dyn std::any::Any + Send + Sync>)
                }
                Err(e) => {
                    tracing::error!("failed to initialize plugin system: {e}");
                    tracing::warn!("continuing without plugin support");
                    None
                }
            }
        } else {
            tracing::info!("plugin system disabled (set PLUGIN_ENABLED=true to enable)");
            None
        }
    };

    // Determine whether plugin UI iframes should be allowed.
    // Plugins require a server restart to toggle, so this is safe at startup.
    let has_plugin_ui = plugins.is_some();

    // ─── Redis (optional) ────────────────────────────────────────────
    #[cfg(feature = "redis")]
    let redis_pool = {
        match std::env::var("REDIS_URL") {
            Ok(url) => {
                match deadpool_redis::Config::from_url(&url)
                    .create_pool(Some(deadpool_redis::Runtime::Tokio1))
                {
                    Ok(pool) => {
                        tracing::info!("Redis connection pool created");
                        Some(pool)
                    }
                    Err(e) => {
                        tracing::warn!(
                            "Failed to create Redis pool: {e}, falling back to PostgreSQL"
                        );
                        None
                    }
                }
            }
            Err(_) => {
                tracing::info!("REDIS_URL not set, Redis features disabled");
                None
            }
        }
    };

    let state = Arc::new(AppState {
        db,
        jwt_secret,
        domain,
        storage,
        p2p,
        plugins,
        #[cfg(feature = "redis")]
        redis: redis_pool,
    });

    // Spawn the editorial playlist auto-regeneration scheduler
    api::editorial::spawn_editorial_scheduler(state.clone());

    // Spawn the storage integrity / sync worker (runs daily)
    let storage_task_tracker = storage_worker::new_tracker();
    storage_worker::spawn(state.clone(), storage_task_tracker.clone());
    publications::spawn_cleanup(state.clone());
    api::cache_pins::spawn(state.clone());

    // Spawn the listing heartbeat worker (announces to public directory)
    listing_worker::spawn(state.clone());

    // Task tracker for async storage operations (sync, integrity check)
    let sync_task_tracker = soundtime_p2p::new_sync_tracker();
    // Shared tracker for the background metadata enrichment task.
    // Installed as an Axum Extension on the /admin/metadata routes so
    // the spawned tokio task and HTTP handlers share the same state.
    let metadata_task_tracker = metadata_lookup::new_metadata_tracker();

    // Rate limiter for auth endpoints: 10 requests per 60 seconds per IP
    let auth_governor_conf = Arc::new(
        GovernorConfigBuilder::default()
            .per_second(6)
            .burst_size(10)
            .finish()
            .expect("failed to build rate limiter config"),
    );

    // Rate limiter for plugin installs: 5 requests per 60 seconds per IP
    let plugin_install_governor_conf = Arc::new(
        GovernorConfigBuilder::default()
            .per_second(12)
            .burst_size(5)
            .finish()
            .expect("failed to build plugin install rate limiter config"),
    );

    // Rate limiter for theme installs: 5 requests per 60 seconds per IP
    let theme_install_governor_conf = Arc::new(
        GovernorConfigBuilder::default()
            .per_second(12)
            .burst_size(5)
            .finish()
            .expect("failed to build theme install rate limiter config"),
    );

    // Auth routes (public, rate-limited)
    let auth_public = Router::new()
        .route("/register", post(auth::routes::register))
        .route("/login", post(auth::routes::login))
        .route("/refresh", post(auth::routes::refresh))
        .layer(GovernorLayer::new(auth_governor_conf));

    let media_logout =
        Router::new().route("/media-session", axum::routing::delete(auth::media::clear));

    // Auth routes (protected)
    let auth_protected = Router::new()
        .route("/media-session", post(auth::media::establish))
        .route("/me", get(auth::routes::me))
        .route("/email", axum::routing::put(auth::routes::change_email))
        .route(
            "/password",
            axum::routing::put(auth::routes::change_password),
        )
        .route(
            "/account",
            axum::routing::delete(auth::routes::delete_account),
        )
        .layer(axum_middleware::from_fn_with_state(
            state.clone(),
            auth::middleware::require_auth,
        ));

    // Public API routes (no auth required, but gated if instance is private)
    let directory =
        Arc::new(api::webradios::Directory::new().expect("build Radio Browser HTTP client"));
    let public_api = Router::new()
        .merge(api::webradios::routes(directory.clone()))
        .route("/tos", get(api::reports::get_tos))
        .route("/tracks", get(api::tracks::list_tracks))
        .route("/tracks/popular", get(api::tracks::list_popular_tracks))
        .route("/tracks/trending", get(api::tracks::list_trending_tracks))
        .route("/tracks/random", get(api::tracks::list_random_tracks))
        .route(
            "/tracks/recently-added",
            get(api::tracks::list_recently_added_tracks),
        )
        .route("/tracks/{id}", get(api::tracks::get_track))
        .route("/tracks/{id}/credits", get(api::tracks::get_track_credits))
        .route("/tracks/{id}/lyrics", get(api::lyrics::get_track_lyrics))
        .route("/albums", get(api::albums::list_albums))
        .route("/albums/recent", get(api::albums::list_recent_albums))
        .route("/albums/{id}", get(api::albums::get_album))
        .route("/artists", get(api::artists::list_artists))
        .route("/artists/top", get(api::artists::list_top_artists))
        .route("/artists/random", get(api::artists::list_random_artists))
        .route("/artists/{id}", get(api::artists::get_artist))
        .route("/playlists", get(api::playlists::list_playlists))
        .route("/playlists/{id}", get(api::playlists::get_playlist))
        .route("/libraries", get(api::libraries::list_libraries))
        .route("/libraries/{id}", get(api::libraries::get_library))
        .route("/users/{id}", get(api::users::get_user_profile))
        .route("/search", get(api::search::search))
        .route("/p2p/search", get(api::p2p::network_search))
        .route("/p2p/status", get(api::p2p::p2p_status))
        .route("/p2p/network-graph", get(api::p2p::network_graph))
        .route("/genres", get(api::tracks::list_genres))
        .route(
            "/genres/{genre}/tracks",
            get(api::tracks::list_genre_tracks),
        )
        .route("/stats/overview", get(api::stats::stats_overview))
        .route(
            "/editorial-playlists",
            get(api::editorial::list_editorial_playlists),
        )
        .layer(axum_middleware::from_fn_with_state(
            state.clone(),
            auth::middleware::require_auth_if_private,
        ));

    // Only native, read-only media handlers accept the restricted media cookie.
    let stream_budget = auth::stream_budget::StreamBudget::configured();
    let media_api = Router::new()
        .route(
            "/webradios/stations/{id}/stream",
            get(api::webradios::stream_station)
                .layer(Extension(directory))
                .layer(axum_middleware::from_fn_with_state(
                    (state.clone(), stream_budget.clone()),
                    auth::middleware::require_stream_if_private,
                )),
        )
        .route(
            "/tracks/{id}/stream",
            get(api::audio::stream_track).layer(axum_middleware::from_fn_with_state(
                (state.clone(), stream_budget.clone()),
                auth::middleware::require_stream_if_private,
            )),
        )
        .route(
            "/media/{*path}",
            get(api::audio::serve_media).layer(axum_middleware::from_fn_with_state(
                state.clone(),
                auth::middleware::require_media_if_private,
            )),
        );

    // Always-public routes (setup, auth) — never gated by private mode
    let always_public_api = Router::new()
        .route("/setup/status", get(api::setup::setup_status))
        .route("/setup/admin", post(api::setup::setup_admin));

    // Protected API routes (auth required)
    let protected_api = Router::new()
        .merge(
            Router::new()
                .route("/upload", post(api::audio::upload_track))
                .route("/upload/batch", post(api::audio::upload_tracks_batch))
                .route("/albums/{id}/cover", post(api::audio::upload_album_cover))
                .layer(DefaultBodyLimit::max(500 * 1024 * 1024)), // 500 MB for audio uploads
        )
        .route("/tracks/my-uploads", get(api::tracks::my_uploads))
        .route("/me/playlists", get(api::playlists::my_playlists))
        .route("/playlists", post(api::playlists::create_playlist))
        .route(
            "/playlists/{id}",
            axum::routing::put(api::playlists::update_playlist)
                .delete(api::playlists::delete_playlist),
        )
        .route(
            "/playlists/{id}/tracks",
            post(api::playlists::add_track_to_playlist),
        )
        .route(
            "/playlists/{id}/tracks/{track_id}",
            axum::routing::delete(api::playlists::remove_track_from_playlist),
        )
        .route(
            "/tracks/{id}",
            axum::routing::put(api::tracks::update_track).delete(api::tracks::delete_track),
        )
        .route("/setup/instance", post(api::setup::setup_instance))
        .route("/setup/complete", post(api::setup::setup_complete))
        .route("/favorites", get(api::favorites::list_favorites))
        .route("/favorites/check", get(api::favorites::check_favorites))
        .route(
            "/favorites/{track_id}",
            post(api::favorites::add_favorite).delete(api::favorites::remove_favorite),
        )
        .route(
            "/history",
            get(api::history::list_history).post(api::history::log_listen),
        )
        .route("/history/recent", get(api::history::list_recent_history))
        .route("/tracks/{id}/report", post(api::reports::report_track))
        .route("/lastfm/status", get(api::lastfm::lastfm_status))
        .route("/lastfm/connect", get(api::lastfm::lastfm_connect))
        .route("/lastfm/callback", post(api::lastfm::lastfm_callback))
        .route("/lastfm/toggle", post(api::lastfm::lastfm_toggle))
        .route(
            "/lastfm/disconnect",
            axum::routing::delete(api::lastfm::lastfm_disconnect),
        )
        .route("/lastfm/now-playing", post(api::lastfm::lastfm_now_playing))
        .route(
            "/webradios/preference",
            axum::routing::put(api::webradios::preference),
        )
        .route("/radio/next", post(api::radio::radio_next))
        .layer(axum_middleware::from_fn_with_state(
            state.clone(),
            auth::middleware::require_auth,
        ));

    let api_routes = Router::new()
        .nest(
            "/auth",
            auth_public.merge(auth_protected).merge(media_logout),
        )
        .merge(media_api)
        .merge(always_public_api)
        .merge(public_api)
        .merge(protected_api)
        // Public node info endpoint (for listing server)
        .route("/nodeinfo", get(api::admin::nodeinfo))
        // Public theme routes
        .route("/themes/active", get(api::themes::get_active_theme))
        .route("/themes/active.css", get(api::themes::serve_active_css))
        .route(
            "/themes/assets/{*path}",
            get(api::themes::serve_theme_asset),
        )
        .nest(
            "/admin",
            Router::new()
                .route("/stats", get(api::admin::get_stats))
                .route("/p2p/network-graph", get(api::p2p::admin_network_graph))
                .route("/settings", get(api::admin::get_settings))
                .route(
                    "/settings/{key}",
                    axum::routing::put(api::admin::update_setting),
                )
                .route(
                    "/blocked-domains",
                    get(api::admin::list_blocked_domains).post(api::admin::block_domain),
                )
                .route(
                    "/blocked-domains/export",
                    get(api::admin::export_blocked_domains),
                )
                .route(
                    "/blocked-domains/import",
                    post(api::admin::import_blocked_domains),
                )
                .route(
                    "/blocked-domains/{id}",
                    axum::routing::delete(api::admin::unblock_domain),
                )
                .route("/instances", get(api::admin::list_instances))
                .route(
                    "/instances/health-check",
                    post(api::admin::check_instances_health),
                )
                .route("/listing/trigger", post(listing_worker::trigger_heartbeat))
                .route("/listing/status", get(listing_worker::listing_status))
                .route("/listing/delist", post(listing_worker::delist))
                .route("/metadata/status", get(api::admin::metadata_status))
                .route(
                    "/metadata/enrich/{track_id}",
                    post(api::admin::enrich_track_metadata),
                )
                .route(
                    "/metadata/enrich-all",
                    post(api::admin::enrich_all_metadata),
                )
                .route(
                    "/metadata/task-status",
                    get(api::admin::metadata_task_status),
                )
                .route(
                    "/metadata/task-dismiss",
                    post(api::admin::metadata_task_dismiss),
                )
                // Extension: metadata task tracker shared between enrich-all, task-status, and task-dismiss
                .layer(Extension(metadata_task_tracker))
                .route("/remote-tracks", get(api::admin::list_remote_tracks))
                .route("/users", get(api::admin::list_users))
                .route(
                    "/users/{id}/role",
                    axum::routing::put(api::admin::update_user_role),
                )
                .route(
                    "/users/{id}/ban",
                    axum::routing::put(api::admin::ban_user).delete(api::admin::unban_user),
                )
                .route("/editorial/status", get(api::editorial::editorial_status))
                .route(
                    "/editorial/generate",
                    post(api::editorial::generate_editorial_playlists),
                )
                .route("/reports", get(api::reports::list_reports))
                .route("/reports/stats", get(api::reports::report_stats))
                .route(
                    "/reports/{id}",
                    axum::routing::put(api::reports::resolve_report),
                )
                .route("/tracks/browse", get(api::reports::browse_tracks))
                .route(
                    "/tracks/{id}/moderate",
                    axum::routing::delete(api::reports::moderate_track),
                )
                .route(
                    "/tos",
                    axum::routing::put(api::reports::update_tos).delete(api::reports::reset_tos),
                )
                .route(
                    "/cache/{scope}/{id}/pin",
                    get(api::cache_pins::status)
                        .put(api::cache_pins::pin)
                        .delete(api::cache_pins::unpin),
                )
                .route(
                    "/storage/cache",
                    axum::routing::put(api::cache_pins::set_quota),
                )
                .route("/storage/status", get(api::admin::storage_status))
                .route(
                    "/storage/integrity-check",
                    post(api::admin::run_integrity_check),
                )
                .route("/storage/sync", post(api::admin::run_storage_sync))
                .route("/storage/task-status", get(api::admin::storage_task_status))
                .layer(Extension(storage_task_tracker))
                // P2P admin routes
                .route("/p2p/transport", get(api::p2p::transport_stats))
                .route("/p2p/tracks/{id}/mirrors", get(api::p2p::track_mirrors))
                .route(
                    "/p2p/peers",
                    get(api::p2p::list_peers).post(api::p2p::add_peer),
                )
                .route("/p2p/peer-requests", get(api::p2p::list_peer_requests))
                .route(
                    "/p2p/peer-requests/{node_id}/approve",
                    post(api::p2p::approve_peer_request),
                )
                .route(
                    "/p2p/peer-requests/{node_id}/reject",
                    post(api::p2p::reject_peer_request),
                )
                .route(
                    "/p2p/peers/{node_id}",
                    axum::routing::delete(api::p2p::remove_peer),
                )
                .route("/p2p/peers/{node_id}/ping", post(api::p2p::ping_peer))
                .route(
                    "/p2p/peers/{node_id}/subscription",
                    axum::routing::put(api::p2p::update_subscription),
                )
                // P2P library sync routes
                .route("/p2p/library-sync", get(api::p2p::library_sync_overview))
                .route(
                    "/p2p/library-sync/task-status",
                    get(api::p2p::library_sync_task_status),
                )
                .route(
                    "/p2p/library-sync/task-dismiss",
                    post(api::p2p::library_sync_task_dismiss),
                )
                .route(
                    "/p2p/library-sync/{node_id}",
                    post(api::p2p::trigger_library_resync),
                )
                .layer(Extension(sync_task_tracker))
                // P2P remote track admin routes
                .route(
                    "/p2p/tracks/{id}/dereference",
                    axum::routing::patch(api::p2p::dereference_remote_track),
                )
                .route(
                    "/p2p/tracks/{id}/rereference",
                    axum::routing::patch(api::p2p::rereference_remote_track),
                )
                // Scoped API token admin routes
                .route(
                    "/api-tokens",
                    get(api::api_tokens::list_tokens).post(api::api_tokens::mint_token),
                )
                .route(
                    "/api-tokens/{id}",
                    axum::routing::delete(api::api_tokens::revoke_token),
                )
                // Plugin admin routes
                .route("/plugins", get(api::plugins::list_plugins))
                .merge(
                    Router::new()
                        .route("/plugins/install", post(api::plugins::install_plugin))
                        .layer(GovernorLayer::new(plugin_install_governor_conf)),
                )
                .route("/plugins/{id}/enable", post(api::plugins::enable_plugin))
                .route("/plugins/{id}/disable", post(api::plugins::disable_plugin))
                .route(
                    "/plugins/{id}",
                    axum::routing::delete(api::plugins::uninstall_plugin),
                )
                .route("/plugins/{id}/update", post(api::plugins::update_plugin))
                .route(
                    "/plugins/{id}/config",
                    get(api::plugins::get_config).put(api::plugins::update_config),
                )
                .route("/plugins/{id}/logs", get(api::plugins::get_logs))
                .route(
                    "/plugins/{id}/ui/{*path}",
                    get(api::plugins::serve_plugin_ui),
                )
                // Theme admin routes
                .route("/themes", get(api::themes::list_themes))
                .merge(
                    Router::new()
                        .route("/themes/install", post(api::themes::install_theme))
                        .layer(GovernorLayer::new(theme_install_governor_conf)),
                )
                .route("/themes/{id}/enable", post(api::themes::enable_theme))
                .route("/themes/{id}/disable", post(api::themes::disable_theme))
                .route("/themes/{id}/update", post(api::themes::update_theme))
                .route(
                    "/themes/{id}",
                    axum::routing::delete(api::themes::uninstall_theme),
                )
                // P2P log routes
                .route(
                    "/p2p/logs",
                    get(p2p_logs::get_p2p_logs).delete(p2p_logs::clear_p2p_logs),
                )
                .layer(axum_middleware::from_fn_with_state(
                    state.clone(),
                    auth::middleware::require_admin,
                )),
        );

    let api_routes = if std::env::var("P2P_RENDEZVOUS_SERVER")
        .is_ok_and(|value| value.eq_ignore_ascii_case("true"))
    {
        let directory = soundtime_p2p::rendezvous::Rendezvous::default();
        let rendezvous = Router::new()
            .route(
                "/p2p/rendezvous",
                get(api::p2p::sample_rendezvous).post(api::p2p::rendezvous),
            )
            .layer(axum::Extension(Arc::new(tokio::sync::Mutex::new(
                directory,
            ))))
            .layer(DefaultBodyLimit::max(1024));
        api_routes.merge(rendezvous)
    } else {
        api_routes
    };

    // CORS configuration — restrict to configured origins
    let cors = {
        let allowed_origins_str = std::env::var("CORS_ORIGINS").unwrap_or_default();
        if allowed_origins_str.is_empty() {
            // Default: allow same-origin only (no cross-origin)
            tracing::warn!("CORS_ORIGINS not set — defaulting to restrictive CORS. Set CORS_ORIGINS=http://localhost:3000 for dev.");
            let scheme = std::env::var("SOUNDTIME_SCHEME").unwrap_or_else(|_| "https".to_string());
            let origin = format!("{scheme}://{}", state.domain);
            CorsLayer::new()
                .allow_origin(AllowOrigin::exact(
                    HeaderValue::from_str(&origin)
                        .unwrap_or_else(|_| HeaderValue::from_static("https://localhost")),
                ))
                .allow_methods([
                    axum::http::Method::GET,
                    axum::http::Method::POST,
                    axum::http::Method::PUT,
                    axum::http::Method::DELETE,
                    axum::http::Method::OPTIONS,
                ])
                .allow_headers([AUTHORIZATION, CONTENT_TYPE, ACCEPT])
                .expose_headers([CONTENT_DISPOSITION, CONTENT_LENGTH])
        } else {
            let origins: Vec<HeaderValue> = allowed_origins_str
                .split(',')
                .filter_map(|s| HeaderValue::from_str(s.trim()).ok())
                .collect();
            tracing::info!("CORS allowed origins: {:?}", origins);
            CorsLayer::new()
                .allow_origin(origins)
                .allow_methods([
                    axum::http::Method::GET,
                    axum::http::Method::POST,
                    axum::http::Method::PUT,
                    axum::http::Method::DELETE,
                    axum::http::Method::OPTIONS,
                ])
                .allow_headers([AUTHORIZATION, CONTENT_TYPE, ACCEPT])
                .expose_headers([CONTENT_DISPOSITION, CONTENT_LENGTH])
        }
    };

    let app = Router::new()
        .route("/healthz", get(healthz))
        // Well-known nodeinfo alias — used by other instances for health checks
        .route(
            "/.well-known/nodeinfo",
            get(api::admin::nodeinfo),
        )
        .nest("/api", api_routes)
        .layer(TraceLayer::new_for_http())
        .layer(cors)
        // Security headers
        .layer(SetResponseHeaderLayer::overriding(
            axum::http::header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        ))
        // Security headers — X-Frame-Options (relaxed when plugin UI iframes are needed)
        .layer(SetResponseHeaderLayer::overriding(
            axum::http::header::X_FRAME_OPTIONS,
            if has_plugin_ui {
                HeaderValue::from_static("SAMEORIGIN")
            } else {
                HeaderValue::from_static("DENY")
            },
        ))
        .layer(SetResponseHeaderLayer::overriding(
            axum::http::header::STRICT_TRANSPORT_SECURITY,
            HeaderValue::from_static("max-age=63072000; includeSubDomains; preload"),
        ))
        // Content-Security-Policy — relaxed for plugin UI iframes if plugins enabled
        .layer(SetResponseHeaderLayer::overriding(
            axum::http::header::HeaderName::from_static("content-security-policy"),
            if has_plugin_ui {
                HeaderValue::from_static("default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob: https:; media-src 'self' blob:; connect-src 'self'; font-src 'self' https: data:; frame-src 'self'; frame-ancestors 'self'")
            } else {
                HeaderValue::from_static("default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob: https:; media-src 'self' blob:; connect-src 'self'; font-src 'self' https: data:; frame-ancestors 'none'")
            },
        ))
        // Referrer-Policy
        .layer(SetResponseHeaderLayer::overriding(
            axum::http::header::HeaderName::from_static("referrer-policy"),
            HeaderValue::from_static("strict-origin-when-cross-origin"),
        ))
        // Permissions-Policy
        .layer(SetResponseHeaderLayer::overriding(
            axum::http::header::HeaderName::from_static("permissions-policy"),
            HeaderValue::from_static("camera=(), microphone=(), geolocation=(), payment=()"),
        ))
        .with_state(state);

    serve(app).await;
}

async fn serve(app: Router) {
    let port: u16 = std::env::var("PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(8080);
    let host = std::env::var("HOST").unwrap_or_else(|_| "0.0.0.0".into());
    let listener = tokio::net::TcpListener::bind((host.as_str(), port))
        .await
        .expect("could not bind HTTP listener to HOST and PORT");
    tracing::info!(addr = %listener.local_addr().unwrap(), "server started");

    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await
    .unwrap();
}

async fn healthz() -> Json<ApiStatus> {
    Json(ApiStatus {
        status: "ok",
        version: soundtime_p2p::build_version(),
    })
}

#[cfg(test)]
mod p2p_boot_tests {
    use super::*;
    use sea_orm::{ConnectionTrait, Database, TransactionTrait};

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL for PostgreSQL"]
    async fn boot_catalogue_setting_precedes_environment_fallback() -> anyhow::Result<()> {
        let db = Database::connect(std::env::var("TEST_DATABASE_URL")?).await?;
        let txn = db.begin().await?;
        txn.execute_unprepared(
            "CREATE TEMP TABLE instance_settings(
                id uuid PRIMARY KEY,key text UNIQUE,value text,updated_at timestamptz)",
        )
        .await?;
        std::env::set_var("P2P_EXPLICIT_CATALOG", "true");
        assert!(load_p2p_config(&txn).await.explicit_catalog);

        txn.execute_unprepared(
            "INSERT INTO instance_settings VALUES
             ('00000000-0000-0000-0000-000000000001','p2p_explicit_catalog','false',now())",
        )
        .await?;
        assert!(!load_p2p_config(&txn).await.explicit_catalog);
        txn.execute_unprepared(
            "UPDATE instance_settings SET value='true' WHERE key='p2p_explicit_catalog'",
        )
        .await?;
        assert!(load_p2p_config(&txn).await.explicit_catalog);

        std::env::remove_var("P2P_EXPLICIT_CATALOG");
        txn.rollback().await?;
        Ok(())
    }
}
