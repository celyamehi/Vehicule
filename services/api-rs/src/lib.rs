//! API Location Béjaïa en Rust (décision D47) : même contrat HTTP que l'API NestJS
//! (`/api/v1`, JSON identique, erreurs `{ code, message, details }`), même base PostgreSQL.
// Les tuples de lignes SQL sont lisibles tels quels.
#![allow(clippy::type_complexity)]

pub mod admin;
pub mod agence;
pub mod auth;
pub mod avis;
pub mod config;
pub mod documents;
pub mod erreurs;
pub mod etat;
pub mod fichiers;
pub mod i18n;
pub mod journal;
pub mod moi;
pub mod notifications;
pub mod pdf;
pub mod recherche;
pub mod regles;
pub mod regles_entretien;
pub mod regles_reservation;
pub mod reservations;
pub mod schema;
pub mod stockage;
pub mod systeme;
pub mod table;
pub mod temps_reel;
pub mod validation;

use axum::{
    Router,
    extract::DefaultBodyLimit,
    http::{HeaderName, HeaderValue, Method, header},
    middleware,
};
use sqlx::{PgPool, postgres::PgPoolOptions};
use std::{sync::Arc, time::Duration};
use tower_http::{
    cors::{AllowOrigin, CorsLayer},
    set_header::SetResponseHeaderLayer,
    trace::TraceLayer,
};

use auth::{
    fournisseurs::{EmailConsole, EmailSmtp, FournisseurEmail, SmsConsole},
    google::VerificateurGoogleJwks,
};
use config::{Config, ModeEmail};
use erreurs::{Code, ErreurApi};
use etat::Etat;

/// Pool de connexions ; toutes les sessions tournent en Africa/Algiers (comme `creerBase`).
pub async fn connecter_base(url: &str) -> Result<PgPool, sqlx::Error> {
    PgPoolOptions::new()
        .max_connections(10)
        .acquire_timeout(Duration::from_secs(10))
        .after_connect(|conn, _| {
            Box::pin(async move {
                sqlx::query("SET TIME ZONE 'Africa/Algiers'").execute(conn).await?;
                Ok(())
            })
        })
        .connect(url)
        .await
}

/// Stockage S3 décrit par la configuration.
pub fn stockage_s3(s3: &config::ConfigS3) -> stockage::StockageS3 {
    stockage::StockageS3::new(
        stockage::Identifiants {
            region: s3.region.clone(),
            cle_acces: s3.cle_acces.clone(),
            cle_secrete: s3.cle_secrete.clone(),
        },
        s3.bucket.clone(),
        &s3.endpoint,
        s3.url_publique.as_deref(),
    )
}

/// État de production : fournisseurs réels selon la configuration.
pub fn etat(config: Config, db: PgPool) -> Result<Etat, String> {
    let email: Arc<dyn FournisseurEmail> = match &config.email {
        ModeEmail::Console => Arc::new(EmailConsole::default()),
        ModeEmail::Smtp { url } => Arc::new(EmailSmtp::new(url, &config.email_expediteur)?),
    };
    let stockage = Arc::new(stockage_s3(&config.s3));
    // Un stockage lent ne doit jamais bloquer le démarrage de l'API.
    let a_preparer = stockage.clone();
    tokio::spawn(async move {
        if let Err(e) = a_preparer.preparer_bucket().await {
            tracing::warn!("stockage S3 indisponible : {e}");
        }
    });
    Ok(Etat {
        db,
        stockage,
        sms: Arc::new(SmsConsole::default()),
        email,
        google: Arc::new(VerificateurGoogleJwks::new(config.google_client_id.clone())),
        config: Arc::new(config),
        diffusion: Default::default(),
    })
}

/// Application complète, montée sous `/api/v1`.
pub fn application(etat: Etat) -> Router {
    let origines: Vec<HeaderValue> =
        etat.config.web_origins.iter().filter_map(|o| o.parse().ok()).collect();
    let cors = CorsLayer::new()
        .allow_origin(AllowOrigin::list(origines))
        .allow_credentials(true)
        .allow_methods([Method::GET, Method::POST, Method::PATCH, Method::PUT, Method::DELETE])
        .allow_headers([
            header::AUTHORIZATION,
            header::CONTENT_TYPE,
            header::ACCEPT_LANGUAGE,
            HeaderName::from_static("x-agence-id"),
        ]);

    let temps_reel = temps_reel::couche(&etat);
    let api = Router::new()
        .merge(systeme::routes())
        .merge(auth::routes())
        .merge(moi::routes())
        .merge(fichiers::routes())
        .merge(recherche::routes())
        .merge(reservations::routes())
        .merge(agence::routes())
        .merge(documents::routes())
        .merge(avis::routes())
        .merge(admin::routes())
        .fallback(|| async { ErreurApi::new(Code::Introuvable) })
        .with_state(etat);

    // En-têtes de sécurité principaux posés par helmet dans l'API NestJS.
    let entete = |nom: &'static str, valeur: &'static str| {
        SetResponseHeaderLayer::if_not_present(
            HeaderName::from_static(nom),
            HeaderValue::from_static(valeur),
        )
    };
    Router::new()
        .nest("/api/v1", api)
        .fallback(|| async { ErreurApi::new(Code::Introuvable) })
        .layer(middleware::from_fn(erreurs::traduire_erreurs))
        .layer(DefaultBodyLimit::max(2 * 1024 * 1024)) // signatures en data URL
        .layer(temps_reel)
        .layer(entete("x-content-type-options", "nosniff"))
        .layer(entete("x-frame-options", "SAMEORIGIN"))
        .layer(entete("referrer-policy", "no-referrer"))
        .layer(entete("cross-origin-resource-policy", "same-site"))
        .layer(entete("strict-transport-security", "max-age=31536000; includeSubDomains"))
        .layer(cors)
        .layer(TraceLayer::new_for_http())
}
