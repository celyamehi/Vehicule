//! Routes `/auth/*` : mêmes chemins, mêmes corps et mêmes réponses que `auth.controller.ts`.

pub mod fournisseurs;
pub mod garde;
pub mod google;
pub mod jetons;
pub mod service;

use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    routing::{get, post},
};

use crate::erreurs::ErreurApi;
use crate::etat::{AdresseIp, Etat, LangueRequete};
use crate::validation::{Champs, Corps, Valider};
use service::{CodeEnvoye, Destinataire, Methodes, ReponseConnexion};

pub fn routes() -> Router<Etat> {
    Router::new()
        .route("/auth/methodes", get(methodes))
        .route("/auth/email/envoyer", post(envoyer_email))
        .route("/auth/email/verifier", post(verifier_email))
        .route("/auth/google", post(google))
        .route("/auth/otp/envoyer", post(envoyer_sms))
        .route("/auth/otp/verifier", post(verifier_sms))
        .route("/auth/rafraichir", post(rafraichir))
        .route("/auth/deconnexion", post(deconnexion))
}

// ---- Corps de requête (schémas `emailEnvoyer`, `otpVerifier`… de @lvb/shared) ---------------

struct EmailEnvoyer {
    email: String,
}
impl Valider for EmailEnvoyer {
    fn valider(c: &mut Champs) -> Option<Self> {
        Some(EmailEnvoyer { email: c.email("email")? })
    }
}

struct EmailVerifier {
    email: String,
    code: String,
    appareil: Option<String>,
}
impl Valider for EmailVerifier {
    fn valider(c: &mut Champs) -> Option<Self> {
        let email = c.email("email");
        let code = c.code_otp("code");
        let appareil = c.texte_optionnel("appareil", 200);
        Some(EmailVerifier { email: email?, code: code?, appareil: appareil? })
    }
}

struct OtpEnvoyer {
    telephone: String,
}
impl Valider for OtpEnvoyer {
    fn valider(c: &mut Champs) -> Option<Self> {
        Some(OtpEnvoyer { telephone: c.telephone("telephone")? })
    }
}

struct OtpVerifier {
    telephone: String,
    code: String,
    appareil: Option<String>,
}
impl Valider for OtpVerifier {
    fn valider(c: &mut Champs) -> Option<Self> {
        let telephone = c.telephone("telephone");
        let code = c.code_otp("code");
        let appareil = c.texte_optionnel("appareil", 200);
        Some(OtpVerifier { telephone: telephone?, code: code?, appareil: appareil? })
    }
}

struct ConnexionGoogle {
    credential: String,
    appareil: Option<String>,
}
impl Valider for ConnexionGoogle {
    fn valider(c: &mut Champs) -> Option<Self> {
        let credential = c.texte("credential", 20, 4096);
        let appareil = c.texte_optionnel("appareil", 200);
        Some(ConnexionGoogle { credential: credential?, appareil: appareil? })
    }
}

struct Rafraichir {
    jeton: String,
}
impl Valider for Rafraichir {
    fn valider(c: &mut Champs) -> Option<Self> {
        Some(Rafraichir { jeton: c.texte("jetonRafraichissement", 20, usize::MAX)? })
    }
}

// ---- Gestionnaires -------------------------------------------------------------------------

type Resultat<T> = Result<Json<T>, ErreurApi>;

/// Moyens de connexion disponibles (e-mail, SMS, Google) pour l'écran de connexion.
async fn methodes(State(etat): State<Etat>) -> Json<Methodes> {
    Json(service::methodes(&etat))
}

/// Code envoyé par e-mail (moyen de connexion principal, décision D45).
async fn envoyer_email(
    State(etat): State<Etat>,
    LangueRequete(langue): LangueRequete,
    AdresseIp(ip): AdresseIp,
    Corps(c): Corps<EmailEnvoyer>,
) -> Resultat<CodeEnvoye> {
    let d = Destinataire::Email(c.email);
    Ok(Json(service::envoyer_code(&etat, &d, langue, ip.as_deref()).await?))
}

async fn verifier_email(
    State(etat): State<Etat>,
    LangueRequete(langue): LangueRequete,
    Corps(c): Corps<EmailVerifier>,
) -> Resultat<ReponseConnexion> {
    let d = Destinataire::Email(c.email);
    Ok(Json(service::verifier_code(&etat, &d, &c.code, langue, c.appareil.as_deref()).await?))
}

/// Connexion Google (si GOOGLE_CLIENT_ID est configuré).
async fn google(
    State(etat): State<Etat>,
    LangueRequete(langue): LangueRequete,
    Corps(c): Corps<ConnexionGoogle>,
) -> Resultat<ReponseConnexion> {
    Ok(Json(service::connexion_google(&etat, &c.credential, langue, c.appareil.as_deref()).await?))
}

/// Code par SMS : seulement si CONNEXION_SMS est actif (pas de fournisseur SMS en production).
async fn envoyer_sms(
    State(etat): State<Etat>,
    LangueRequete(langue): LangueRequete,
    AdresseIp(ip): AdresseIp,
    Corps(c): Corps<OtpEnvoyer>,
) -> Resultat<CodeEnvoye> {
    let d = Destinataire::Telephone(c.telephone);
    Ok(Json(service::envoyer_code(&etat, &d, langue, ip.as_deref()).await?))
}

async fn verifier_sms(
    State(etat): State<Etat>,
    LangueRequete(langue): LangueRequete,
    Corps(c): Corps<OtpVerifier>,
) -> Resultat<ReponseConnexion> {
    let d = Destinataire::Telephone(c.telephone);
    Ok(Json(service::verifier_code(&etat, &d, &c.code, langue, c.appareil.as_deref()).await?))
}

async fn rafraichir(
    State(etat): State<Etat>,
    Corps(c): Corps<Rafraichir>,
) -> Resultat<ReponseConnexion> {
    Ok(Json(service::rafraichir(&etat, &c.jeton).await?))
}

async fn deconnexion(
    State(etat): State<Etat>,
    Corps(c): Corps<Rafraichir>,
) -> Result<StatusCode, ErreurApi> {
    service::deconnecter(&etat, &c.jeton).await?;
    Ok(StatusCode::NO_CONTENT)
}
