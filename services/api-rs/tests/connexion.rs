//! Tests de contrat de la connexion : mêmes scénarios que `packages/api/test/connexion.test.ts`,
//! joués contre le serveur Rust, sur une vraie base PostgreSQL (DATABASE_URL_TEST, migrée par
//! `pnpm --filter @lvb/db db:migrer`).
//!
//! Sans base joignable, les tests sont sautés en local, mais échouent en CI (variable `CI`).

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
struct GoogleFaux(Mutex<Option<IdentiteGoogle>>);

#[async_trait]
impl VerificateurGoogle for GoogleFaux {
    async fn verifier(&self, _: &str) -> Result<IdentiteGoogle, ErreurApi> {
        self.0.lock().unwrap().clone().ok_or(ErreurApi::new(Code::JetonInvalide))
    }
}

struct Contexte {
    url: String,
    http: reqwest::Client,
    email: Arc<EmailConsole>,
    sms: Arc<SmsConsole>,
    google: Arc<GoogleFaux>,
}

/// Démarre un serveur Rust sur un port libre, avec des variables propres au test.
async fn demarrer(surcharges: &[(&str, &str)]) -> Option<Contexte> {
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
    let etat = Etat {
        db,
        config: Arc::new(config),
        sms: sms.clone(),
        email: email.clone(),
        google: google.clone(),
    };
    let ecoute = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let adresse = ecoute.local_addr().unwrap();
    let app = lvb_api::application(etat);
    tokio::spawn(async move {
        axum::serve(ecoute, app.into_make_service_with_connect_info::<SocketAddr>()).await.unwrap();
    });
    Some(Contexte {
        url: format!("http://{adresse}/api/v1"),
        http: reqwest::Client::new(),
        email,
        sms,
        google,
    })
}

fn sauter<T>(raison: &str) -> Option<T> {
    if std::env::var_os("CI").is_some() {
        panic!("{raison}");
    }
    eprintln!("test sauté : {raison}");
    None
}

macro_rules! contexte {
    ($($k:expr => $v:expr),* $(,)?) => {
        match demarrer(&[$(($k, $v)),*]).await {
            Some(c) => c,
            None => return,
        }
    };
}

struct Reponse {
    statut: StatusCode,
    corps: Value,
}

impl Contexte {
    async fn envoyer(&self, r: reqwest::RequestBuilder) -> Reponse {
        let r = r.send().await.unwrap();
        let statut = r.status();
        let texte = r.text().await.unwrap();
        let corps =
            if texte.is_empty() { Value::Null } else { serde_json::from_str(&texte).unwrap() };
        Reponse { statut, corps }
    }

    async fn get(&self, chemin: &str, jeton: Option<&str>) -> Reponse {
        let mut r = self.http.get(format!("{}{chemin}", self.url));
        if let Some(j) = jeton {
            r = r.bearer_auth(j);
        }
        self.envoyer(r).await
    }

    async fn post(&self, chemin: &str, corps: Value) -> Reponse {
        self.envoyer(self.http.post(format!("{}{chemin}", self.url)).json(&corps)).await
    }

    fn code_email(&self, email: &str) -> String {
        let texte = self.email.dernier_pour(email).expect("e-mail reçu").texte;
        extraire_code(&texte)
    }

    /// Connexion complète par e-mail (le code est lu dans la boîte de test).
    async fn connecter_par_email(&self, email: &str) -> Value {
        assert_eq!(self.post("/auth/email/envoyer", json!({ "email": email })).await.statut, 200);
        let code = self.code_email(email);
        let r = self.post("/auth/email/verifier", json!({ "email": email, "code": code })).await;
        assert_eq!(r.statut, 200, "{}", r.corps);
        r.corps
    }
}

fn extraire_code(texte: &str) -> String {
    let i = texte
        .as_bytes()
        .windows(6)
        .position(|w| w.iter().all(u8::is_ascii_digit))
        .expect("code à 6 chiffres");
    texte[i..i + 6].to_string()
}

fn nouvel_email() -> String {
    format!("test-{}@exemple.dz", &uuid::Uuid::new_v4().to_string()[..8])
}

fn nouveau_telephone() -> String {
    format!("+2135{:08}", rand_u32() % 100_000_000)
}

fn rand_u32() -> u32 {
    uuid::Uuid::new_v4().as_u128() as u32
}

// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn systeme_et_format_des_erreurs() {
    let ctx = contexte!();
    let r = ctx.get("/sante", None).await;
    assert_eq!(r.statut, 200);
    assert_eq!(r.corps["statut"], "ok");
    assert!(r.corps["heure"].as_str().unwrap().ends_with('Z'));

    let r = ctx.get("/categories", None).await;
    assert_eq!(r.statut, 200);
    assert!(r.corps.is_array());

    // Route inconnue et mauvaise méthode : 404 au format unique.
    let r = ctx.get("/n-existe-pas", None).await;
    assert_eq!((r.statut.as_u16(), r.corps["code"].as_str()), (404, Some("INTROUVABLE")));
    let r = ctx.get("/auth/google", None).await;
    assert_eq!(r.statut, 404);

    // Message traduit selon Accept-Language.
    let r =
        ctx.envoyer(ctx.http.get(format!("{}/moi", ctx.url)).header("Accept-Language", "ar")).await;
    assert_eq!(r.statut, 401);
    assert_eq!(r.corps["code"], "NON_AUTHENTIFIE");
    assert!(
        r.corps["message"].as_str().unwrap().chars().any(|c| ('\u{600}'..='\u{6ff}').contains(&c))
    );

    let r = ctx.get("/moi", Some("jeton.faux.signature")).await;
    assert_eq!(r.corps["code"], "JETON_INVALIDE");
}

#[tokio::test]
async fn validation_des_corps() {
    let ctx = contexte!();
    let r =
        ctx.post("/auth/email/verifier", json!({ "email": "pas-un-email", "code": "12" })).await;
    assert_eq!(r.statut, 400);
    assert_eq!(r.corps["code"], "REQUETE_INVALIDE");
    assert_eq!(
        r.corps["details"],
        json!([
            { "champ": "email", "message": "validation.email" },
            { "champ": "code", "message": "validation.code_otp" },
        ])
    );
    let r = ctx
        .envoyer(
            ctx.http
                .post(format!("{}/auth/email/envoyer", ctx.url))
                .header("content-type", "application/json")
                .body("{pas du json"),
        )
        .await;
    assert_eq!(r.statut, 400);
}

#[tokio::test]
async fn annonce_les_moyens_de_connexion() {
    let ctx = contexte!("GOOGLE_CLIENT_ID" => "client-test.apps.googleusercontent.com");
    let r = ctx.get("/auth/methodes", None).await;
    assert_eq!(
        r.corps,
        json!({ "email": true, "sms": true, "googleClientId": "client-test.apps.googleusercontent.com" })
    );
}

#[tokio::test]
async fn cree_le_compte_puis_le_retrouve_casse_ignoree() {
    let ctx = contexte!();
    let email = nouvel_email();
    let premier = ctx.connecter_par_email(&email).await;
    assert_eq!(premier["utilisateur"]["email"], json!(email));
    assert_eq!(premier["utilisateur"]["telephone"], Value::Null);
    assert_eq!(premier["utilisateur"]["google"], false);
    assert_eq!(premier["utilisateur"]["agences"], json!([]));
    let sujet = ctx.email.dernier_pour(&email).unwrap().sujet;
    assert_eq!(extraire_code(&sujet).len(), 6);

    let second = ctx.connecter_par_email(&email.to_uppercase()).await;
    assert_eq!(second["utilisateur"]["id"], premier["utilisateur"]["id"]);
    let r = ctx.get("/moi", second["jetonAcces"].as_str()).await;
    assert_eq!(r.statut, 200);
    assert_eq!(r.corps["id"], premier["utilisateur"]["id"]);
}

#[tokio::test]
async fn mauvais_code_blocage_et_usage_unique() {
    let ctx = contexte!();
    let email = nouvel_email();
    ctx.post("/auth/email/envoyer", json!({ "email": email })).await;
    let bon = ctx.code_email(&email);
    let faux = if bon == "000000" { "111111" } else { "000000" };
    for _ in 0..5 {
        let r = ctx.post("/auth/email/verifier", json!({ "email": email, "code": faux })).await;
        assert_eq!((r.statut.as_u16(), r.corps["code"].as_str()), (401, Some("OTP_INVALIDE")));
    }
    let r = ctx.post("/auth/email/verifier", json!({ "email": email, "code": bon })).await;
    assert_eq!((r.statut.as_u16(), r.corps["code"].as_str()), (429, Some("TROP_DE_TENTATIVES")));

    let autre = nouvel_email();
    ctx.post("/auth/email/envoyer", json!({ "email": autre })).await;
    let code = ctx.code_email(&autre);
    let corps = json!({ "email": autre, "code": code });
    assert_eq!(ctx.post("/auth/email/verifier", corps.clone()).await.statut, 200);
    assert_eq!(ctx.post("/auth/email/verifier", corps).await.statut, 401);
}

#[tokio::test]
async fn connexion_par_sms_numero_normalise() {
    let ctx = contexte!();
    let telephone = nouveau_telephone();
    let local = format!("0{}", &telephone[4..]);
    let r = ctx.post("/auth/otp/envoyer", json!({ "telephone": local })).await;
    assert_eq!(r.statut, 200);
    assert_eq!(r.corps, json!({ "envoye": true, "expireDansSecondes": 300 }));
    let code = extraire_code(&ctx.sms.dernier_pour(&telephone).expect("SMS reçu"));
    let r = ctx
        .post(
            "/auth/otp/verifier",
            json!({ "telephone": telephone, "code": code, "appareil": "essai" }),
        )
        .await;
    assert_eq!(r.statut, 200, "{}", r.corps);
    assert_eq!(r.corps["utilisateur"]["telephone"], json!(telephone));
}

#[tokio::test]
async fn rafraichissement_avec_rotation_et_deconnexion() {
    let ctx = contexte!();
    let s = ctx.connecter_par_email(&nouvel_email()).await;
    let ancien = s["jetonRafraichissement"].as_str().unwrap().to_string();

    let r = ctx.post("/auth/rafraichir", json!({ "jetonRafraichissement": ancien })).await;
    assert_eq!(r.statut, 200);
    assert_eq!(r.corps["utilisateur"]["id"], s["utilisateur"]["id"]);
    let nouveau = r.corps["jetonRafraichissement"].as_str().unwrap().to_string();
    assert_ne!(nouveau, ancien);
    assert_eq!(ctx.get("/moi", r.corps["jetonAcces"].as_str()).await.statut, 200);

    // L'ancien jeton est révoqué.
    let r = ctx.post("/auth/rafraichir", json!({ "jetonRafraichissement": ancien })).await;
    assert_eq!((r.statut.as_u16(), r.corps["code"].as_str()), (401, Some("JETON_INVALIDE")));

    let r = ctx.post("/auth/deconnexion", json!({ "jetonRafraichissement": nouveau })).await;
    assert_eq!(r.statut, 204);
    let r = ctx.post("/auth/rafraichir", json!({ "jetonRafraichissement": nouveau })).await;
    assert_eq!(r.statut, 401);
}

#[tokio::test]
async fn google_cree_puis_retrouve_le_compte() {
    let ctx = contexte!("GOOGLE_CLIENT_ID" => "client-test.apps.googleusercontent.com");
    let email = nouvel_email();
    *ctx.google.0.lock().unwrap() = Some(IdentiteGoogle {
        sub: uuid::Uuid::new_v4().to_string(),
        email: Some(email.clone()),
        email_verifie: true,
        prenom: Some("Amel".into()),
        nom: Some("Haddad".into()),
    });
    let credential = json!({ "credential": "x".repeat(40) });
    let r1 = ctx.post("/auth/google", credential.clone()).await;
    assert_eq!(r1.statut, 200, "{}", r1.corps);
    let u = &r1.corps["utilisateur"];
    assert_eq!(
        (&u["email"], &u["prenom"], &u["google"]),
        (&json!(email), &json!("Amel"), &json!(true))
    );
    let r2 = ctx.post("/auth/google", credential).await;
    assert_eq!(r2.corps["utilisateur"]["id"], u["id"]);
}

#[tokio::test]
async fn google_relie_le_compte_du_meme_email_verifie_seulement() {
    let ctx = contexte!("GOOGLE_CLIENT_ID" => "client-test.apps.googleusercontent.com");
    let credential = json!({ "credential": "x".repeat(40) });
    let identite = |email: &str, verifie: bool| IdentiteGoogle {
        sub: uuid::Uuid::new_v4().to_string(),
        email: Some(email.into()),
        email_verifie: verifie,
        prenom: None,
        nom: None,
    };

    let email = nouvel_email();
    let par_email = ctx.connecter_par_email(&email).await;
    *ctx.google.0.lock().unwrap() = Some(identite(&email, true));
    let r = ctx.post("/auth/google", credential.clone()).await;
    assert_eq!(r.corps["utilisateur"]["id"], par_email["utilisateur"]["id"]);
    assert_eq!(r.corps["utilisateur"]["google"], true);

    let email = nouvel_email();
    let par_email = ctx.connecter_par_email(&email).await;
    *ctx.google.0.lock().unwrap() = Some(identite(&email, false));
    let r = ctx.post("/auth/google", credential.clone()).await;
    assert_ne!(r.corps["utilisateur"]["id"], par_email["utilisateur"]["id"]);
    assert_eq!(r.corps["utilisateur"]["email"], Value::Null);

    *ctx.google.0.lock().unwrap() = None;
    let r = ctx.post("/auth/google", credential).await;
    assert_eq!((r.statut.as_u16(), r.corps["code"].as_str()), (401, Some("JETON_INVALIDE")));
}

#[tokio::test]
async fn sans_google_ni_sms_seul_l_email_est_propose() {
    let ctx = contexte!("CONNEXION_SMS" => "false");
    let r = ctx.get("/auth/methodes", None).await;
    assert_eq!(r.corps, json!({ "email": true, "sms": false, "googleClientId": null }));
    let r = ctx.post("/auth/otp/envoyer", json!({ "telephone": nouveau_telephone() })).await;
    assert_eq!((r.statut.as_u16(), r.corps["code"].as_str()), (404, Some("METHODE_INDISPONIBLE")));
    let r = ctx.post("/auth/google", json!({ "credential": "x".repeat(40) })).await;
    assert_eq!(r.statut, 404);
}

#[tokio::test]
async fn limite_les_codes_par_adresse_ip_derriere_un_proxy() {
    let ctx = contexte!("TRUST_PROXY" => "1", "OTP_MAX_ENVOIS_PAR_IP_HEURE" => "3");
    let ip = format!("203.0.113.{}", rand_u32() % 250 + 1);
    let envoyer = |chemin: &'static str, corps: Value, depuis: String| {
        let r = ctx
            .http
            .post(format!("{}{chemin}", ctx.url))
            .header("X-Forwarded-For", depuis)
            .json(&corps);
        ctx.envoyer(r)
    };
    // Chaque demande vise une adresse différente : seule la limite par IP peut bloquer.
    for _ in 0..3 {
        let r =
            envoyer("/auth/email/envoyer", json!({ "email": nouvel_email() }), ip.clone()).await;
        assert_eq!(r.statut, 200);
    }
    let r = envoyer("/auth/email/envoyer", json!({ "email": nouvel_email() }), ip.clone()).await;
    assert_eq!((r.statut.as_u16(), r.corps["code"].as_str()), (429, Some("TROP_DE_TENTATIVES")));
    let r = envoyer("/auth/otp/envoyer", json!({ "telephone": nouveau_telephone() }), ip).await;
    assert_eq!(r.statut, 429);
    // Une autre adresse IP n'est pas concernée.
    let r =
        envoyer("/auth/email/envoyer", json!({ "email": nouvel_email() }), "198.51.100.7".into())
            .await;
    assert_eq!(r.statut, 200);
}
