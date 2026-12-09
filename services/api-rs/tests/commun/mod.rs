//! Outils des tests de contrat : serveur Rust sur une vraie base PostgreSQL (DATABASE_URL_TEST,
//! migrée par `pnpm --filter @lvb/db db:migrer`) et un vrai stockage S3 (SeaweedFS).
//!
//! Sans base joignable, les tests sont sautés en local, mais échouent en CI (variable `CI`).
#![allow(dead_code, unused_imports)]

mod donnees;
pub use donnees::*;

use async_trait::async_trait;
use lvb_api::{
    auth::{
        fournisseurs::{EmailConsole, SmsConsole},
        google::{IdentiteGoogle, VerificateurGoogle},
    },
    config::Config,
    erreurs::{Code, ErreurApi},
    etat::Etat,
};
use reqwest::StatusCode;
use serde_json::{Value, json};
use std::{collections::HashMap, net::SocketAddr, sync::Arc, sync::Mutex};

/// Google simulé : renvoie l'identité réglée par le test, sinon refuse le jeton.
#[derive(Default)]
pub struct GoogleFaux(pub Mutex<Option<IdentiteGoogle>>);

#[async_trait]
impl VerificateurGoogle for GoogleFaux {
    async fn verifier(&self, _: &str) -> Result<IdentiteGoogle, ErreurApi> {
        self.0.lock().unwrap().clone().ok_or(ErreurApi::new(Code::JetonInvalide))
    }
}

pub struct Contexte {
    pub url: String,
    pub http: reqwest::Client,
    pub email: Arc<EmailConsole>,
    pub sms: Arc<SmsConsole>,
    pub google: Arc<GoogleFaux>,
    pub db: sqlx::PgPool,
    pub etat: Etat,
}

/// Démarre un serveur Rust sur un port libre, avec des variables propres au test.
pub async fn demarrer(surcharges: &[(&str, &str)]) -> Option<Contexte> {
    let _ = dotenvy::from_path(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.env"));
    let mut env: HashMap<String, String> = std::env::vars().collect();
    let Some(url_test) = env.get("DATABASE_URL_TEST").cloned() else {
        return sauter("DATABASE_URL_TEST absent");
    };
    env.insert("DATABASE_URL".into(), url_test);
    env.insert("NODE_ENV".into(), "test".into());
    env.insert("OTP_MAX_ENVOIS_PAR_HEURE".into(), "50".into());
    // Tous les tests viennent de 127.0.0.1 : la limite par IP est testée à part.
    env.insert("OTP_MAX_ENVOIS_PAR_IP_HEURE".into(), "100000".into());
    env.insert("EMAIL_PROVIDER".into(), "console".into());
    env.remove("GOOGLE_CLIENT_ID");
    env.remove("CONNEXION_SMS");
    env.remove("TRUST_PROXY");
    for (k, v) in surcharges {
        env.insert(k.to_string(), v.to_string());
    }
    let config = Config::lire(|k| env.get(k).cloned()).expect("configuration de test");
    let db = match lvb_api::connecter_base(&config.database_url).await {
        Ok(db) => db,
        Err(e) => return sauter(&format!("base de test injoignable ({e})")),
    };

    let email = Arc::new(EmailConsole::default());
    let sms = Arc::new(SmsConsole::default());
    let google = Arc::new(GoogleFaux::default());
    let stockage = Arc::new(lvb_api::stockage_s3(&config.s3));
    if let Err(e) = stockage.preparer_bucket().await {
        return sauter(&format!("stockage S3 injoignable ({e})"));
    }
    let etat = Etat {
        db: db.clone(),
        stockage,
        config: Arc::new(config),
        sms: sms.clone(),
        email: email.clone(),
        google: google.clone(),
        diffusion: Default::default(),
    };
    let ecoute = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let adresse = ecoute.local_addr().unwrap();
    let app = lvb_api::application(etat.clone());
    tokio::spawn(async move {
        axum::serve(ecoute, app.into_make_service_with_connect_info::<SocketAddr>()).await.unwrap();
    });
    Some(Contexte {
        url: format!("http://{adresse}/api/v1"),
        http: reqwest::Client::new(),
        email,
        sms,
        google,
        db,
        etat,
    })
}

pub fn sauter<T>(raison: &str) -> Option<T> {
    if std::env::var_os("CI").is_some() {
        panic!("{raison}");
    }
    eprintln!("test sauté : {raison}");
    None
}

#[macro_export]
macro_rules! contexte {
    ($($k:expr => $v:expr),* $(,)?) => {
        match $crate::commun::demarrer(&[$(($k, $v)),*]).await {
            Some(c) => c,
            None => return,
        }
    };
}

pub struct Reponse {
    pub statut: StatusCode,
    pub corps: Value,
}

impl Contexte {
    pub async fn envoyer(&self, r: reqwest::RequestBuilder) -> Reponse {
        let r = r.send().await.unwrap();
        let statut = r.status();
        let texte = r.text().await.unwrap();
        let corps =
            if texte.is_empty() { Value::Null } else { serde_json::from_str(&texte).unwrap() };
        Reponse { statut, corps }
    }

    pub async fn get(&self, chemin: &str, jeton: Option<&str>) -> Reponse {
        let mut r = self.http.get(format!("{}{chemin}", self.url));
        if let Some(j) = jeton {
            r = r.bearer_auth(j);
        }
        self.envoyer(r).await
    }

    pub async fn post(&self, chemin: &str, corps: Value) -> Reponse {
        self.envoyer(self.http.post(format!("{}{chemin}", self.url)).json(&corps)).await
    }

    pub fn code_email(&self, email: &str) -> String {
        let texte = self.email.dernier_pour(email).expect("e-mail reçu").texte;
        extraire_code(&texte)
    }

    /// Connexion complète par e-mail (le code est lu dans la boîte de test).
    pub async fn connecter_par_email(&self, email: &str) -> Value {
        assert_eq!(self.post("/auth/email/envoyer", json!({ "email": email })).await.statut, 200);
        let code = self.code_email(email);
        let r = self.post("/auth/email/verifier", json!({ "email": email, "code": code })).await;
        assert_eq!(r.statut, 200, "{}", r.corps);
        r.corps
    }
}

pub fn extraire_code(texte: &str) -> String {
    let i = texte
        .as_bytes()
        .windows(6)
        .position(|w| w.iter().all(u8::is_ascii_digit))
        .expect("code à 6 chiffres");
    texte[i..i + 6].to_string()
}

pub fn nouvel_email() -> String {
    format!("test-{}@exemple.dz", &uuid::Uuid::new_v4().to_string()[..8])
}

pub fn nouveau_telephone() -> String {
    format!("+2135{:08}", rand_u32() % 100_000_000)
}

pub fn rand_u32() -> u32 {
    uuid::Uuid::new_v4().as_u128() as u32
}
