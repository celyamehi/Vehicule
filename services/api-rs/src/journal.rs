//! Journal des actions sensibles (section 11) : prix, annulations, accès aux documents…

use serde_json::Value;
use uuid::Uuid;

use crate::erreurs::ErreurApi;

pub struct Entree<'a> {
    pub action: &'a str,
    pub entite: &'a str,
    pub entite_id: Option<Uuid>,
    pub agence_id: Option<Uuid>,
    pub utilisateur_id: Option<Uuid>,
    pub details: Value,
}

pub async fn noter(db: &sqlx::PgPool, e: Entree<'_>) -> Result<(), ErreurApi> {
    noter_avec_ip(db, e, None).await
}

/// Comme [`noter`], avec l'adresse IP de l'auteur (signature d'un contrat).
pub async fn noter_avec_ip(
    db: &sqlx::PgPool,
    e: Entree<'_>,
    ip: Option<&str>,
) -> Result<(), ErreurApi> {
    let details = if e.details.is_null() { serde_json::json!({}) } else { e.details };
    sqlx::query(
        "INSERT INTO journal_actions (action, entite, entite_id, agence_id, utilisateur_id, details,
                                      ip)
         VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(e.action)
    .bind(e.entite)
    .bind(e.entite_id)
    .bind(e.agence_id)
    .bind(e.utilisateur_id)
    .bind(details)
    .bind(ip)
    .execute(db)
    .await?;
    Ok(())
}

/// Action d'une réservation, faite par un utilisateur dans une agence.
pub async fn reservation(
    db: &sqlx::PgPool,
    action: &str,
    id: Uuid,
    agence: Uuid,
    auteur: Uuid,
    details: Value,
) -> Result<(), ErreurApi> {
    noter(
        db,
        Entree {
            action,
            entite: "reservation",
            entite_id: Some(id),
            agence_id: Some(agence),
            utilisateur_id: Some(auteur),
            details,
        },
    )
    .await
}
