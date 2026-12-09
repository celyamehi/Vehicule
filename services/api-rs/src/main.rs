use std::net::SocketAddr;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();

    let config = lvb_api::config::Config::depuis_environnement().unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(1);
    });
    let port = config.port;
    let db = lvb_api::connecter_base(&config.database_url).await.unwrap_or_else(|e| {
        eprintln!("Connexion à PostgreSQL impossible : {e}");
        std::process::exit(1);
    });
    let etat = lvb_api::etat(config, db).unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(1);
    });
    if etat.config.jobs_actifs {
        lvb_api::reservations::lancer_expiration(etat.clone());
    }
    let app = lvb_api::application(etat);

    let ecoute = tokio::net::TcpListener::bind(("0.0.0.0", port)).await.unwrap_or_else(|e| {
        eprintln!("Port {port} indisponible : {e}");
        std::process::exit(1);
    });
    tracing::info!("API Rust prête sur http://localhost:{port}/api/v1");
    axum::serve(ecoute, app.into_make_service_with_connect_info::<SocketAddr>())
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await
        .expect("serveur HTTP");
}
