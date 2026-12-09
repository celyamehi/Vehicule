//! Contrôle d'accès, toujours côté serveur (section 9). Équivalent de `garde.ts` :
//! - [`Connecte`] : route qui exige un jeton d'accès valide ;
//! - [`ConnecteOptionnel`] : route publique qui identifie l'utilisateur s'il est connecté ;
//! - [`Admin`] : administrateur de la plateforme ;
//! - [`Agence`] : membre actif de l'agence désignée par l'en-tête X-Agence-Id.

use axum::{extract::FromRequestParts, http::request::Parts};
use serde_json::Value;
use std::convert::Infallible;
use uuid::Uuid;

use crate::auth::jetons;
use crate::erreurs::{Code, ErreurApi};
use crate::etat::Etat;

#[derive(Clone, Debug)]
pub struct UtilisateurConnecte {
    pub id: Uuid,
    /// Absent pour un compte ouvert par e-mail ou Google.
    pub telephone: Option<String>,
    pub langue: String,
    pub admin: bool,
}

fn jeton_porteur(p: &Parts) -> Option<&str> {
    p.headers.get("authorization")?.to_str().ok()?.strip_prefix("Bearer ")
}

/// Vérifie un jeton d'accès et renvoie l'utilisateur actif correspondant.
pub async fn utilisateur_depuis_jeton(
    etat: &Etat,
    jeton: &str,
) -> Result<UtilisateurConnecte, ErreurApi> {
    let id = jetons::verifier(&etat.config.jwt_access_secret, jeton)
        .ok_or(ErreurApi::new(Code::JetonInvalide))?;
    let ligne: Option<(Option<String>, String, String, String)> = sqlx::query_as(
        "SELECT telephone, langue::text, statut::text, role_plateforme::text
         FROM utilisateurs WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(&etat.db)
    .await?;
    match ligne {
        Some((telephone, langue, statut, role)) if statut == "actif" => Ok(UtilisateurConnecte {
            id,
            telephone,
            langue: if langue == "en" { "fr".into() } else { langue },
            admin: role == "admin",
        }),
        _ => Err(Code::JetonInvalide.into()),
    }
}

pub struct Connecte(pub UtilisateurConnecte);

impl FromRequestParts<Etat> for Connecte {
    type Rejection = ErreurApi;

    async fn from_request_parts(p: &mut Parts, etat: &Etat) -> Result<Self, Self::Rejection> {
        if let Some(u) = p.extensions.get::<UtilisateurConnecte>() {
            return Ok(Connecte(u.clone()));
        }
        let jeton = jeton_porteur(p).ok_or(ErreurApi::new(Code::NonAuthentifie))?.to_string();
        let u = utilisateur_depuis_jeton(etat, &jeton).await?;
        p.extensions.insert(u.clone());
        Ok(Connecte(u))
    }
}

pub struct ConnecteOptionnel(pub Option<UtilisateurConnecte>);

impl FromRequestParts<Etat> for ConnecteOptionnel {
    type Rejection = Infallible;

    async fn from_request_parts(p: &mut Parts, etat: &Etat) -> Result<Self, Self::Rejection> {
        Ok(ConnecteOptionnel(Connecte::from_request_parts(p, etat).await.ok().map(|c| c.0)))
    }
}

pub struct Admin(pub UtilisateurConnecte);

impl FromRequestParts<Etat> for Admin {
    type Rejection = ErreurApi;

    async fn from_request_parts(p: &mut Parts, etat: &Etat) -> Result<Self, Self::Rejection> {
        let Connecte(u) = Connecte::from_request_parts(p, etat).await?;
        if !u.admin {
            return Err(Code::AccesRefuse.into());
        }
        Ok(Admin(u))
    }
}

#[derive(Clone, Debug)]
pub struct ContexteAgence {
    pub agence_id: Uuid,
    pub role: String,
    pub permissions: Vec<String>,
    pub statut_agence: String,
}

impl ContexteAgence {
    /// Permission requise pour un employé (le gérant a tous les droits).
    pub fn exiger(&self, permission: &str) -> Result<(), ErreurApi> {
        if self.role == "gerant" {
            return Ok(());
        }
        if permission == "gerant" || !self.permissions.iter().any(|p| p == permission) {
            return Err(Code::AccesRefuse.into());
        }
        Ok(())
    }
}

/// Membre actif de l'agence. Sans en-tête X-Agence-Id, l'agence est déduite seulement si
/// l'utilisateur n'en a qu'une.
pub struct Agence(pub UtilisateurConnecte, pub ContexteAgence);

impl FromRequestParts<Etat> for Agence {
    type Rejection = ErreurApi;

    async fn from_request_parts(p: &mut Parts, etat: &Etat) -> Result<Self, Self::Rejection> {
        let Connecte(u) = Connecte::from_request_parts(p, etat).await?;
        let demandee = p
            .headers
            .get("x-agence-id")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| Uuid::parse_str(v).ok());
        let adhesions: Vec<(Uuid, String, Value, String)> = sqlx::query_as(
            "SELECT m.agence_id, m.role::text, m.permissions, a.statut::text
             FROM membres_agence m JOIN agences a ON a.id = m.agence_id
             WHERE m.utilisateur_id = $1 AND m.actif AND ($2::uuid IS NULL OR m.agence_id = $2)",
        )
        .bind(u.id)
        .bind(demandee)
        .fetch_all(&etat.db)
        .await?;
        let [(agence_id, role, permissions, statut_agence)] =
            <[_; 1]>::try_from(adhesions).map_err(|_| ErreurApi::new(Code::AccesRefuse))?;
        if statut_agence == "suspendue" {
            return Err(Code::AgenceSuspendue.into());
        }
        let permissions = serde_json::from_value(permissions).unwrap_or_default();
        Ok(Agence(u, ContexteAgence { agence_id, role, permissions, statut_agence }))
    }
}
