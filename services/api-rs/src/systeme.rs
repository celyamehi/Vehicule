//! Routes système : santé et référentiel des catégories.

use axum::{Json, Router, extract::State, routing::get};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::erreurs::ErreurApi;
use crate::etat::{Etat, iso, serialiser_date};

pub fn routes() -> Router<Etat> {
    Router::new().route("/sante", get(sante)).route("/categories", get(categories))
}

async fn sante() -> Json<Value> {
    Json(json!({ "statut": "ok", "heure": iso(&Utc::now()) }))
}

#[derive(Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
struct Categorie {
    id: Uuid,
    code: String,
    libelles: Value,
    ordre: i16,
    #[serde(serialize_with = "serialiser_date")]
    created_at: DateTime<Utc>,
    #[serde(serialize_with = "serialiser_date")]
    updated_at: DateTime<Utc>,
}

/// Référentiel des catégories (libellés fr / ar / kab).
async fn categories(State(etat): State<Etat>) -> Result<Json<Vec<Categorie>>, ErreurApi> {
    let l = sqlx::query_as(
        "SELECT id, code, libelles, ordre, created_at, updated_at
         FROM categories_vehicule ORDER BY ordre",
    )
    .fetch_all(&etat.db)
    .await?;
    Ok(Json(l))
}
