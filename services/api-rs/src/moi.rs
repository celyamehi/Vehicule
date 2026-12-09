//! Routes `/moi` (mon compte) : profil, documents d'identité, notifications.
//! Même contrat que `moi.controller.ts`.

use axum::{Json, Router, extract::State, http::StatusCode, routing::get};
use chrono::{DateTime, NaiveDate, Utc};
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::{Postgres, QueryBuilder};
use uuid::Uuid;

use crate::auth::{garde::Connecte, service};
use crate::erreurs::{Code, ErreurApi};
use crate::etat::{Etat, serialiser_date, serialiser_date_opt};
use crate::stockage::{LECTURE_COURTE, cle_appartient};
use crate::validation::{Champs, Corps, Maj, Valider};

pub fn routes() -> Router<Etat> {
    Router::new()
        .route("/moi", get(profil).patch(modifier))
        .route("/moi/documents", get(documents).post(ajouter_document))
        .route("/moi/notifications", get(notifications))
}

async fn profil(
    State(etat): State<Etat>,
    Connecte(u): Connecte,
) -> Result<Json<service::Profil>, ErreurApi> {
    Ok(Json(service::profil(&etat, u.id).await?))
}

/// Schéma `profilModifier`. L'e-mail ne se modifie pas ici : il ne vient que d'une connexion
/// vérifiée (code ou Google), sinon on pourrait s'attribuer l'adresse de quelqu'un d'autre. Le
/// téléphone saisi ici est un simple numéro de contact, non vérifié. Les champs inconnus sont
/// ignorés (comme Zod).
struct ProfilModifier {
    nom: Option<String>,
    prenom: Option<String>,
    telephone_contact: Maj<String>,
    date_naissance: Option<NaiveDate>,
    langue: Option<String>,
    consentement: bool,
}

impl Valider for ProfilModifier {
    fn valider(c: &mut Champs) -> Option<Self> {
        let nom = c.texte_net_optionnel("nom", 1, 100);
        let prenom = c.texte_net_optionnel("prenom", 1, 100);
        let telephone_contact = c.telephone_maj("telephoneContact");
        let date_naissance = c.date_optionnelle("dateNaissance");
        let langue = c.choix_optionnel("langue", &["fr", "ar", "kab"]);
        let consentement = c.vrai_optionnel("consentement");
        Some(ProfilModifier {
            nom: nom?,
            prenom: prenom?,
            telephone_contact: telephone_contact?,
            date_naissance: date_naissance?,
            langue: langue?,
            consentement: consentement?,
        })
    }
}

async fn modifier(
    State(etat): State<Etat>,
    Connecte(u): Connecte,
    Corps(c): Corps<ProfilModifier>,
) -> Result<Json<service::Profil>, ErreurApi> {
    let mut q: QueryBuilder<Postgres> =
        QueryBuilder::new("UPDATE utilisateurs SET updated_at = now()");
    if let Some(v) = c.nom {
        q.push(", nom = ").push_bind(v);
    }
    if let Some(v) = c.prenom {
        q.push(", prenom = ").push_bind(v);
    }
    if let Some(v) = c.telephone_contact.present() {
        q.push(", telephone_contact = ").push_bind(v);
    }
    if let Some(v) = c.date_naissance {
        q.push(", date_naissance = ").push_bind(v);
    }
    if let Some(v) = c.langue {
        q.push(", langue = ").push_bind(v).push("::langue");
    }
    if c.consentement {
        q.push(", consentement_le = now()");
    }
    q.push(" WHERE id = ").push_bind(u.id);
    q.build().execute(&etat.db).await?;
    Ok(Json(service::profil(&etat, u.id).await?))
}

// ---- Documents d'identité --------------------------------------------------------------------

#[derive(Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct Document {
    id: Uuid,
    utilisateur_id: Uuid,
    r#type: String,
    numero: Option<String>,
    date_delivrance: Option<NaiveDate>,
    date_expiration: Option<NaiveDate>,
    fichiers: Value,
    statut_verification: String,
    verifie_par: Option<Uuid>,
    #[serde(serialize_with = "serialiser_date_opt")]
    verifie_le: Option<DateTime<Utc>>,
    #[serde(serialize_with = "serialiser_date")]
    created_at: DateTime<Utc>,
    #[serde(serialize_with = "serialiser_date")]
    updated_at: DateTime<Utc>,
}

const COLONNES_DOCUMENT: &str = "id, utilisateur_id, type::text AS type, numero, date_delivrance, \
    date_expiration, fichiers, statut_verification::text AS statut_verification, verifie_par, \
    verifie_le, created_at, updated_at";

#[derive(Serialize)]
struct DocumentAvecUrls {
    #[serde(flatten)]
    document: Document,
    urls: Value,
}

/// Mes documents, avec des URL de lecture signées à durée courte.
async fn documents(
    State(etat): State<Etat>,
    Connecte(u): Connecte,
) -> Result<Json<Vec<DocumentAvecUrls>>, ErreurApi> {
    let docs: Vec<Document> = sqlx::query_as(&format!(
        "SELECT {COLONNES_DOCUMENT} FROM documents_identite
         WHERE utilisateur_id = $1 ORDER BY created_at DESC"
    ))
    .bind(u.id)
    .fetch_all(&etat.db)
    .await?;
    let url = |face: &str, d: &Document| {
        d.fichiers
            .get(face)
            .and_then(Value::as_str)
            .filter(|c| !c.is_empty())
            .map(|cle| etat.stockage.url_lecture(cle, LECTURE_COURTE))
    };
    Ok(Json(
        docs.into_iter()
            .map(|d| {
                let urls = json!({ "recto": url("recto", &d), "verso": url("verso", &d) });
                DocumentAvecUrls { document: d, urls }
            })
            .collect(),
    ))
}

/// Schéma `documentIdentite`.
struct NouveauDocument {
    r#type: String,
    numero: String,
    date_delivrance: NaiveDate,
    date_expiration: Option<NaiveDate>,
    recto: Option<String>,
    verso: Option<String>,
}

impl Valider for NouveauDocument {
    fn valider(c: &mut Champs) -> Option<Self> {
        let r#type = c.choix("type", &["permis", "cni", "passeport"]);
        let numero = c.texte_net("numero", 3, 50);
        let date_delivrance = c.date("dateDelivrance");
        let date_expiration = c.date_maj("dateExpiration");
        let fichiers = c.objet("fichiers", |f| {
            let recto = f.texte_optionnel("recto", usize::MAX);
            let verso = f.texte_optionnel("verso", usize::MAX);
            let (recto, verso) = (recto?, verso?);
            for (champ, v) in [("recto", &recto), ("verso", &verso)] {
                if v.as_deref() == Some("") {
                    f.erreur(champ, "Too small: expected string to have >=1 characters");
                }
            }
            Some((recto, verso))
        });
        let (recto, verso) = fichiers?;
        Some(NouveauDocument {
            r#type: r#type?,
            numero: numero?,
            date_delivrance: date_delivrance?,
            date_expiration: date_expiration?.present().flatten(),
            recto,
            verso,
        })
    }
}

async fn ajouter_document(
    State(etat): State<Etat>,
    Connecte(u): Connecte,
    Corps(c): Corps<NouveauDocument>,
) -> Result<(StatusCode, Json<Document>), ErreurApi> {
    // Un client ne peut référencer que ses propres fichiers.
    let mut fichiers = serde_json::Map::new();
    for (face, cle) in [("recto", c.recto), ("verso", c.verso)] {
        if let Some(cle) = cle {
            if !cle_appartient(&cle, &["document_identite"], u.id) {
                return Err(Code::FichierInvalide.into());
            }
            fichiers.insert(face.into(), Value::String(cle));
        }
    }
    let d: Document = sqlx::query_as(&format!(
        "INSERT INTO documents_identite
           (utilisateur_id, type, numero, date_delivrance, date_expiration, fichiers)
         VALUES ($1, $2::type_document, $3, $4, $5, $6)
         RETURNING {COLONNES_DOCUMENT}"
    ))
    .bind(u.id)
    .bind(&c.r#type)
    .bind(&c.numero)
    .bind(c.date_delivrance)
    .bind(c.date_expiration)
    .bind(Value::Object(fichiers))
    .fetch_one(&etat.db)
    .await?;
    Ok((StatusCode::CREATED, Json(d)))
}

// ---- Notifications ---------------------------------------------------------------------------

#[derive(Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
struct Notification {
    id: Uuid,
    utilisateur_id: Uuid,
    r#type: String,
    donnees: Value,
    canal: String,
    #[serde(serialize_with = "serialiser_date_opt")]
    lue_le: Option<DateTime<Utc>>,
    #[serde(serialize_with = "serialiser_date_opt")]
    envoyee_le: Option<DateTime<Utc>>,
    #[serde(serialize_with = "serialiser_date")]
    created_at: DateTime<Utc>,
    #[serde(serialize_with = "serialiser_date")]
    updated_at: DateTime<Utc>,
}

/// Mes 50 dernières notifications.
async fn notifications(
    State(etat): State<Etat>,
    Connecte(u): Connecte,
) -> Result<Json<Vec<Notification>>, ErreurApi> {
    let l = sqlx::query_as(
        "SELECT id, utilisateur_id, type, donnees, canal, lue_le, envoyee_le, created_at, updated_at
         FROM notifications WHERE utilisateur_id = $1 ORDER BY created_at DESC LIMIT 50",
    )
    .bind(u.id)
    .fetch_all(&etat.db)
    .await?;
    Ok(Json(l))
}
