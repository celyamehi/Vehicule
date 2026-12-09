//! Route `/fichiers/televersement` : URL signée pour téléverser un fichier directement vers le
//! stockage (les images sont compressées côté client, < 300 Ko, avant l'envoi).

use axum::{Json, Router, extract::State, routing::post};
use serde_json::{Value, json};

use crate::auth::garde::Connecte;
use crate::erreurs::ErreurApi;
use crate::etat::Etat;
use crate::stockage::{TYPES_FICHIERS, TYPES_MIME, nouvelle_cle};
use crate::validation::{Champs, Corps, Valider};

pub fn routes() -> Router<Etat> {
    Router::new().route("/fichiers/televersement", post(televersement))
}

/// Schéma `demandeTeleversement`.
struct DemandeTeleversement {
    usage: String,
    type_mime: String,
    taille: u64,
}

impl Valider for DemandeTeleversement {
    fn valider(c: &mut Champs) -> Option<Self> {
        let usage = c.choix("usage", TYPES_FICHIERS);
        let type_mime = c.choix("typeMime", TYPES_MIME);
        let taille = c.entier("taille", 1, 5_000_000);
        Some(DemandeTeleversement { usage: usage?, type_mime: type_mime?, taille: taille? as u64 })
    }
}

async fn televersement(
    State(etat): State<Etat>,
    Connecte(u): Connecte,
    Corps(c): Corps<DemandeTeleversement>,
) -> Result<Json<Value>, ErreurApi> {
    let cle = nouvelle_cle(&c.usage, u.id, &c.type_mime);
    let url = etat.stockage.url_televersement(&cle, &c.type_mime, c.taille);
    Ok(Json(json!({ "cle": cle, "url": url, "methode": "PUT" })))
}
