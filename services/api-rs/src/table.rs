//! Lecture et écriture génériques d'une table à partir d'un objet JSON validé (clés en
//! camelCase, comme les schémas Zod). PostgreSQL convertit chaque valeur vers le type de sa
//! colonne avec `jsonb_populate_record` (énumérations, dates, jsonb…). Les lignes sont rendues
//! au format de Drizzle (`etat::ligne_json`).

use serde_json::{Map, Value};
use sqlx::{PgPool, Postgres, QueryBuilder};
use uuid::Uuid;

use crate::erreurs::ErreurApi;
use crate::etat::ligne_json;

/// camelCase → snake_case.
pub fn colonne(cle: &str) -> String {
    let mut s = String::with_capacity(cle.len() + 4);
    for ch in cle.chars() {
        if ch.is_ascii_uppercase() {
            s.push('_');
            s.push(ch.to_ascii_lowercase());
        } else {
            s.push(ch);
        }
    }
    s
}

fn colonnes(valeurs: &Map<String, Value>) -> Vec<String> {
    valeurs.keys().map(|k| format!("\"{}\"", colonne(k))).collect()
}

fn snake(valeurs: &Map<String, Value>) -> Value {
    Value::Object(valeurs.iter().map(|(k, v)| (colonne(k), v.clone())).collect())
}

/// Insère une ligne et la renvoie.
pub async fn inserer(
    db: &PgPool,
    table: &str,
    valeurs: &Map<String, Value>,
) -> Result<Value, ErreurApi> {
    let cols = colonnes(valeurs).join(", ");
    let brut: Value = sqlx::query_scalar(&format!(
        "INSERT INTO {table} AS t ({cols})
         SELECT {cols} FROM jsonb_populate_record(NULL::{table}, $1)
         RETURNING to_jsonb(t)"
    ))
    .bind(snake(valeurs))
    .fetch_one(db)
    .await?;
    Ok(ligne_json(brut))
}

/// Condition d'appartenance : `id` et, si donné, `agence_id`.
pub struct Cible {
    pub id: Uuid,
    pub agence: Option<Uuid>,
}

impl Cible {
    pub fn de_agence(id: Uuid, agence: Uuid) -> Cible {
        Cible { id, agence: Some(agence) }
    }

    fn pousser(&self, q: &mut QueryBuilder<'_, Postgres>) {
        q.push(" WHERE t.id = ").push_bind(self.id);
        if let Some(a) = self.agence {
            q.push(" AND t.agence_id = ").push_bind(a);
        }
    }
}

/// Modifie les colonnes données ; renvoie la ligne, ou `None` si elle n'existe pas (ou pas
/// dans cette agence). Sans aucune colonne, renvoie la ligne telle quelle.
pub async fn modifier(
    db: &PgPool,
    table: &str,
    cible: &Cible,
    valeurs: &Map<String, Value>,
) -> Result<Option<Value>, ErreurApi> {
    let mut q: QueryBuilder<Postgres> = if valeurs.is_empty() {
        QueryBuilder::new(format!("SELECT to_jsonb(t) FROM {table} t"))
    } else {
        let affectations: Vec<String> = valeurs
            .keys()
            .map(|k| {
                let c = colonne(k);
                format!("\"{c}\" = n.\"{c}\"")
            })
            .collect();
        let mut q = QueryBuilder::new(format!(
            "UPDATE {table} AS t SET {} FROM jsonb_populate_record(NULL::{table}, ",
            affectations.join(", ")
        ));
        q.push_bind(snake(valeurs)).push(") AS n");
        q
    };
    cible.pousser(&mut q);
    if !valeurs.is_empty() {
        q.push(" RETURNING to_jsonb(t)");
    }
    let brut: Option<Value> = q.build_query_scalar().fetch_optional(db).await?;
    Ok(brut.map(ligne_json))
}

/// Supprime une ligne ; vrai si elle existait.
pub async fn supprimer(db: &PgPool, table: &str, cible: &Cible) -> Result<bool, ErreurApi> {
    let mut q = QueryBuilder::new(format!("DELETE FROM {table} AS t"));
    cible.pousser(&mut q);
    q.push(" RETURNING t.id");
    let id: Option<Uuid> = q.build_query_scalar().fetch_optional(db).await?;
    Ok(id.is_some())
}

/// Lignes JSON d'une requête qui renvoie une seule colonne jsonb (`to_jsonb(t)` ou objet).
pub fn lignes(brutes: Vec<Value>) -> Value {
    Value::Array(brutes.into_iter().map(ligne_json).collect())
}

#[cfg(test)]
mod tests {
    #[test]
    fn colonnes_en_snake_case() {
        assert_eq!(super::colonne("prochaineEcheanceKm"), "prochaine_echeance_km");
        assert_eq!(super::colonne("nom"), "nom");
    }
}
