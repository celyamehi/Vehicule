//! Erreurs de l'API au format unique `{ code, message, details }` (section 9).
//!
//! Un gestionnaire renvoie une [`ErreurApi`] ; le message n'est traduit qu'à la fin, par le
//! middleware [`traduire_erreurs`], qui connaît la langue de la requête.

use axum::{
    body::Body,
    extract::Request,
    http::{StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};

use crate::i18n::{Langue, traduire};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Code {
    RequeteInvalide,
    NonAuthentifie,
    AccesRefuse,
    Introuvable,
    Conflit,
    ErreurInterne,
    TropDeTentatives,
    OtpInvalide,
    OtpExpire,
    JetonInvalide,
    VehiculeIndisponible,
    AgenceNonValidee,
    AgenceSuspendue,
    DatesInvalides,
    FichierInvalide,
    ImmatriculationExistante,
    NifExistant,
    MethodeIndisponible,
    TelephoneRequis,
    TarifIntrouvable,
    OptionIndisponible,
    ClientListeNoire,
    ConditionsConducteur,
    TransitionInterdite,
    EtatDesLieuxManquant,
    CategorieDifferente,
}

impl Code {
    pub fn texte(self) -> &'static str {
        match self {
            Code::RequeteInvalide => "REQUETE_INVALIDE",
            Code::NonAuthentifie => "NON_AUTHENTIFIE",
            Code::AccesRefuse => "ACCES_REFUSE",
            Code::Introuvable => "INTROUVABLE",
            Code::Conflit => "CONFLIT",
            Code::ErreurInterne => "ERREUR_INTERNE",
            Code::TropDeTentatives => "TROP_DE_TENTATIVES",
            Code::OtpInvalide => "OTP_INVALIDE",
            Code::OtpExpire => "OTP_EXPIRE",
            Code::JetonInvalide => "JETON_INVALIDE",
            Code::VehiculeIndisponible => "VEHICULE_INDISPONIBLE",
            Code::AgenceNonValidee => "AGENCE_NON_VALIDEE",
            Code::AgenceSuspendue => "AGENCE_SUSPENDUE",
            Code::DatesInvalides => "DATES_INVALIDES",
            Code::FichierInvalide => "FICHIER_INVALIDE",
            Code::ImmatriculationExistante => "IMMATRICULATION_EXISTANTE",
            Code::NifExistant => "NIF_EXISTANT",
            Code::MethodeIndisponible => "METHODE_INDISPONIBLE",
            Code::TelephoneRequis => "TELEPHONE_REQUIS",
            Code::TarifIntrouvable => "TARIF_INTROUVABLE",
            Code::OptionIndisponible => "OPTION_INDISPONIBLE",
            Code::ClientListeNoire => "CLIENT_LISTE_NOIRE",
            Code::ConditionsConducteur => "CONDITIONS_CONDUCTEUR",
            Code::TransitionInterdite => "TRANSITION_INTERDITE",
            Code::EtatDesLieuxManquant => "ETAT_DES_LIEUX_MANQUANT",
            Code::CategorieDifferente => "CATEGORIE_DIFFERENTE",
        }
    }

    /// Statut HTTP par défaut (même table que `erreur-api.ts` ; 409 sinon).
    pub fn statut(self) -> StatusCode {
        match self {
            Code::RequeteInvalide | Code::DatesInvalides | Code::FichierInvalide => {
                StatusCode::BAD_REQUEST
            }
            Code::MethodeIndisponible | Code::Introuvable => StatusCode::NOT_FOUND,
            Code::TelephoneRequis => StatusCode::UNPROCESSABLE_ENTITY,
            Code::NonAuthentifie | Code::JetonInvalide | Code::OtpInvalide | Code::OtpExpire => {
                StatusCode::UNAUTHORIZED
            }
            Code::AccesRefuse
            | Code::AgenceNonValidee
            | Code::AgenceSuspendue
            | Code::ClientListeNoire => StatusCode::FORBIDDEN,
            Code::TropDeTentatives => StatusCode::TOO_MANY_REQUESTS,
            Code::ErreurInterne => StatusCode::INTERNAL_SERVER_ERROR,
            _ => StatusCode::CONFLICT,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ErreurApi {
    pub code: Code,
    pub statut: StatusCode,
    pub details: Option<Value>,
}

impl ErreurApi {
    pub fn new(code: Code) -> Self {
        ErreurApi { code, statut: code.statut(), details: None }
    }

    pub fn avec_details(code: Code, details: Value) -> Self {
        ErreurApi { code, statut: code.statut(), details: Some(details) }
    }

    /// Erreur inattendue : journalisée, jamais détaillée au client.
    pub fn interne(cause: impl std::fmt::Display) -> Self {
        tracing::error!("{cause}");
        ErreurApi::new(Code::ErreurInterne)
    }
}

impl From<Code> for ErreurApi {
    fn from(code: Code) -> Self {
        ErreurApi::new(code)
    }
}

impl std::fmt::Display for ErreurApi {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.code.texte())
    }
}

/// Erreurs PostgreSQL traduites en codes métier (comme `filtre-erreurs.ts`).
/// Vrai si PostgreSQL a annulé la requête pour sortir d'un blocage mutuel (40P01). Deux
/// insertions simultanées sur le même créneau peuvent s'attendre dans la contrainte
/// `pas_de_chevauchement` : l'une passe, l'autre reçoit 40P01 au lieu de 23P01. Hors
/// transaction, l'insertion d'une réservation doit alors être réessayée ; dans une transaction,
/// le créneau est pris (`VEHICULE_INDISPONIBLE`).
pub fn est_blocage_mutuel(e: &sqlx::Error) -> bool {
    matches!(e, sqlx::Error::Database(d) if d.code().as_deref() == Some("40P01"))
}

impl From<sqlx::Error> for ErreurApi {
    fn from(e: sqlx::Error) -> Self {
        if let sqlx::Error::Database(db) = &e {
            let contrainte = db.constraint().map(str::to_string);
            match db.code().as_deref() {
                Some("23P01") if contrainte.as_deref() == Some("pas_de_chevauchement") => {
                    return ErreurApi::new(Code::VehiculeIndisponible);
                }
                Some("23505") => {
                    return ErreurApi::new(match contrainte.as_deref() {
                        Some("vehicules_immatriculation_uq") => Code::ImmatriculationExistante,
                        Some("agences_nif_uq") => Code::NifExistant,
                        _ => Code::Conflit,
                    });
                }
                Some("23503" | "23514") => {
                    return ErreurApi::avec_details(
                        Code::RequeteInvalide,
                        json!({ "contrainte": contrainte }),
                    );
                }
                _ => {}
            }
        }
        ErreurApi::interne(e)
    }
}

impl IntoResponse for ErreurApi {
    fn into_response(self) -> Response {
        // Corps provisoire : le middleware le remplace par le message traduit.
        let mut r = (self.statut, self.code.texte()).into_response();
        r.extensions_mut().insert(self);
        r
    }
}

/// Construit le corps `{ code, message, details }` dans la langue demandée.
pub fn corps(erreur: &ErreurApi, langue: Langue) -> Value {
    let code = erreur.code.texte();
    let mut c =
        json!({ "code": code, "message": traduire(langue, &format!("erreurs.{code}"), &[]) });
    if let Some(d) = &erreur.details {
        c["details"] = d.clone();
    }
    c
}

/// Middleware : traduit les erreurs selon Accept-Language, et met au même format les réponses
/// d'erreur produites par le routeur lui-même (route inconnue, méthode non prévue).
pub async fn traduire_erreurs(req: Request, next: Next) -> Response {
    let langue = Langue::depuis_entete(
        req.headers().get(header::ACCEPT_LANGUAGE).and_then(|v| v.to_str().ok()),
    );
    let reponse = next.run(req).await;
    let erreur = match reponse.extensions().get::<ErreurApi>() {
        Some(e) => e.clone(),
        // NestJS répond 404 pour une méthode non prévue sur un chemin connu.
        None if reponse.status() == StatusCode::METHOD_NOT_ALLOWED => {
            ErreurApi::new(Code::Introuvable)
        }
        None => return reponse,
    };
    let (mut parties, _) = reponse.into_parts();
    parties.status = erreur.statut;
    parties
        .headers
        .insert(header::CONTENT_TYPE, "application/json; charset=utf-8".parse().unwrap());
    parties.headers.remove(header::CONTENT_LENGTH);
    Response::from_parts(parties, Body::from(corps(&erreur, langue).to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statuts_identiques_a_nestjs() {
        assert_eq!(Code::OtpInvalide.statut(), StatusCode::UNAUTHORIZED);
        assert_eq!(Code::TropDeTentatives.statut(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(Code::MethodeIndisponible.statut(), StatusCode::NOT_FOUND);
        assert_eq!(Code::TelephoneRequis.statut(), StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(Code::VehiculeIndisponible.statut(), StatusCode::CONFLICT);
    }

    #[test]
    fn corps_traduit() {
        let c = corps(&ErreurApi::new(Code::OtpExpire), Langue::Fr);
        assert_eq!(c["code"], "OTP_EXPIRE");
        assert!(c["message"].as_str().unwrap().len() > 5);
        assert!(c.get("details").is_none());
        let d = corps(&ErreurApi::avec_details(Code::RequeteInvalide, json!([1])), Langue::Ar);
        assert_eq!(d["details"], json!([1]));
    }
}
