//! Notifications dans l'application + e-mail ou SMS (section 3.4, D45), comme
//! `notifications.service.ts`. Les échecs d'envoi ne bloquent jamais l'action.

use serde_json::Value;
use sqlx::types::Json;
use uuid::Uuid;

use crate::etat::Etat;
use crate::i18n::{Langue, traduire};

/// Langue d'un utilisateur (« en » n'est pas traduit : français).
fn langue(code: &str) -> Langue {
    match code {
        "ar" => Langue::Ar,
        "kab" => Langue::Kab,
        _ => Langue::Fr,
    }
}

/// Valeurs de traduction à partir d'un objet JSON (textes et nombres).
fn valeurs(v: &Value) -> Vec<(String, String)> {
    v.as_object()
        .map(|o| {
            o.iter()
                .map(|(k, v)| (k.clone(), v.as_str().map_or_else(|| v.to_string(), String::from)))
                .collect()
        })
        .unwrap_or_default()
}

fn traduire_avec(l: Langue, cle: &str, v: &Value) -> String {
    let paires = valeurs(v);
    let refs: Vec<(&str, &str)> = paires.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    traduire(l, cle, &refs)
}

/// Notifie un utilisateur ; avec `message`, envoie aussi un e-mail (ou un SMS si le compte n'a
/// qu'un numéro vérifié) traduit depuis `sms.<cle>`.
pub async fn notifier(
    etat: &Etat,
    utilisateur: Uuid,
    type_: &str,
    donnees: Value,
    message: Option<(&str, Value)>,
) {
    if let Err(e) = essayer_notifier(etat, utilisateur, type_, donnees, message).await {
        tracing::warn!("Notification non envoyée : {e}");
    }
}

async fn essayer_notifier(
    etat: &Etat,
    utilisateur: Uuid,
    type_: &str,
    donnees: Value,
    message: Option<(&str, Value)>,
) -> Result<(), String> {
    let canal = if message.is_some() { "sms" } else { "app" };
    sqlx::query(
        "INSERT INTO notifications (utilisateur_id, type, donnees, canal) VALUES ($1, $2, $3, $4)",
    )
    .bind(utilisateur)
    .bind(type_)
    .bind(&donnees)
    .bind(canal)
    .execute(&etat.db)
    .await
    .map_err(|e| e.to_string())?;
    let Some((cle, v)) = message else { return Ok(()) };
    let u: Option<(Option<String>, Option<String>, String)> =
        sqlx::query_as("SELECT telephone, email, langue::text FROM utilisateurs WHERE id = $1")
            .bind(utilisateur)
            .fetch_optional(&etat.db)
            .await
            .map_err(|e| e.to_string())?;
    let Some((telephone, email, code_langue)) = u else { return Ok(()) };
    let l = langue(&code_langue);
    let texte = traduire_avec(l, &format!("sms.{cle}"), &v);
    // E-mail en priorité (gratuit, D45) ; SMS si le compte n'a qu'un numéro vérifié.
    if let Some(email) = email {
        etat.email.envoyer(&email, &traduire(l, "email.sujetNotification", &[]), &texte).await?;
    } else if let Some(tel) = telephone {
        etat.sms.envoyer(&tel, &texte).await?;
    }
    Ok(())
}

/// Membre d'agence : (utilisateur, rôle, permissions, langue, e-mail).
type Membre = (Uuid, String, Json<Vec<String>>, String, Option<String>);

/// Prévient l'agence d'une nouvelle demande en ligne (décision D35) : notification aux membres
/// qui peuvent l'accepter, SMS au numéro de l'agence (langue du gérant), e-mail à chacun.
pub async fn notifier_agence(etat: &Etat, agence: Uuid, donnees: Value) {
    if let Err(e) = essayer_notifier_agence(etat, agence, donnees).await {
        tracing::warn!("Notification agence non envoyée : {e}");
    }
}

async fn essayer_notifier_agence(etat: &Etat, agence: Uuid, donnees: Value) -> Result<(), String> {
    let erreur = |e: sqlx::Error| e.to_string();
    let membres: Vec<Membre> = sqlx::query_as(
        "SELECT m.utilisateur_id, m.role::text, m.permissions, u.langue::text, u.email
         FROM membres_agence m JOIN utilisateurs u ON u.id = m.utilisateur_id
         WHERE m.agence_id = $1 AND m.actif",
    )
    .bind(agence)
    .fetch_all(&etat.db)
    .await
    .map_err(erreur)?;
    let destinataires: Vec<_> = membres
        .iter()
        .filter(|m| m.1 == "gerant" || m.2.0.iter().any(|p| p == "reservations.accepter"))
        .collect();
    for m in &destinataires {
        sqlx::query(
            "INSERT INTO notifications (utilisateur_id, type, donnees, canal)
             VALUES ($1, 'reservation_creee', $2, 'app')",
        )
        .bind(m.0)
        .bind(&donnees)
        .execute(&etat.db)
        .await
        .map_err(erreur)?;
    }
    let telephone: Option<String> =
        sqlx::query_scalar("SELECT telephone FROM agences WHERE id = $1")
            .bind(agence)
            .fetch_optional(&etat.db)
            .await
            .map_err(erreur)?;
    let l = membres.iter().find(|m| m.1 == "gerant").map_or(Langue::Fr, |g| langue(&g.3));
    if let Some(tel) = telephone {
        etat.sms.envoyer(&tel, &traduire_avec(l, "sms.nouvelleDemandeAgence", &donnees)).await?;
    }
    for m in destinataires {
        if let Some(email) = &m.4 {
            let l = langue(&m.3);
            let texte = traduire_avec(l, "sms.nouvelleDemandeAgence", &donnees);
            etat.email.envoyer(email, &traduire(l, "email.sujetNotification", &[]), &texte).await?;
        }
    }
    Ok(())
}
