//! Entretien de la flotte (4.10) : interventions, échéances, rappels, rentabilité, comme
//! `entretiens.controller.ts`.

use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::get,
};
use chrono::{NaiveDate, Utc};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use uuid::Uuid;

use super::flotte::vehicule_de_l_agence;
use super::noter;
use crate::auth::garde::Agence;
use crate::erreurs::{Code, ErreurApi};
use crate::etat::Etat;
use crate::regles::date_alger;
use crate::regles_entretien::{
    EntretienPourRappel, TYPES_ENTRETIEN, calculer_rappels, prochaine_echeance, rentabilite,
};
use crate::reservations::client::uuid_chemin;
use crate::schema::{self, C, T, brut, c, texte};
use crate::table::{self, Cible};
use crate::validation::{Brut, Champs, Corps, Parametres, Valider, valider_avec};

pub fn routes() -> Router<Etat> {
    Router::new()
        .route("/agence/entretiens", get(lister).post(creer))
        .route("/agence/entretiens/rappels", get(rappels))
        .route("/agence/entretiens/{id}", axum::routing::patch(modifier).delete(supprimer))
        .route("/agence/vehicules/{id}/rentabilite", get(rentabilite_vehicule))
}

struct FiltreVehicule(Option<Uuid>);

impl Valider for FiltreVehicule {
    fn valider(c: &mut Champs) -> Option<Self> {
        Some(FiltreVehicule(c.uuid_optionnel("vehiculeId")?))
    }
}

async fn lister(
    State(etat): State<Etat>,
    Agence(_, a): Agence,
    Parametres(FiltreVehicule(vehicule)): Parametres<FiltreVehicule>,
) -> Result<Json<Value>, ErreurApi> {
    let lignes: Vec<(Value, String, String)> = sqlx::query_as(
        "SELECT to_jsonb(e), v.marque || ' ' || v.modele, v.immatriculation
         FROM entretiens e JOIN vehicules v ON v.id = e.vehicule_id
         WHERE e.agence_id = $1 AND ($2::uuid IS NULL OR e.vehicule_id = $2)
         ORDER BY e.date DESC, e.created_at DESC LIMIT 300",
    )
    .bind(a.agence_id)
    .bind(vehicule)
    .fetch_all(&etat.db)
    .await?;
    Ok(Json(Value::Array(
        lignes
            .into_iter()
            .map(|(e, nom, immatriculation)| {
                let mut e = crate::etat::ligne_json(e);
                e["vehicule"] = json!(nom);
                e["immatriculation"] = json!(immatriculation);
                e
            })
            .collect(),
    )))
}

/// Rappels de toute la flotte, du plus urgent au moins urgent.
async fn rappels(State(etat): State<Etat>, Agence(_, a): Agence) -> Result<Json<Value>, ErreurApi> {
    let flotte: Vec<(Uuid, i32, String, String, String)> = sqlx::query_as(
        "SELECT id, kilometrage, marque, modele, immatriculation FROM vehicules
         WHERE agence_id = $1 AND statut <> 'hors_service'",
    )
    .bind(a.agence_id)
    .fetch_all(&etat.db)
    .await?;
    if flotte.is_empty() {
        return Ok(Json(json!([])));
    }
    let lignes: Vec<(Uuid, String, NaiveDate, Option<NaiveDate>, Option<i32>)> = sqlx::query_as(
        "SELECT e.vehicule_id, e.type::text, e.date, e.prochaine_echeance_date,
                e.prochaine_echeance_km
         FROM entretiens e JOIN vehicules v ON v.id = e.vehicule_id
         WHERE e.agence_id = $1 AND v.statut <> 'hors_service'",
    )
    .bind(a.agence_id)
    .fetch_all(&etat.db)
    .await?;
    let km: HashMap<String, i64> =
        flotte.iter().map(|v| (v.0.to_string(), i64::from(v.1))).collect();
    let infos: HashMap<String, &(Uuid, i32, String, String, String)> =
        flotte.iter().map(|v| (v.0.to_string(), v)).collect();
    let entretiens = lignes
        .into_iter()
        .map(|(v, type_, date, ed, ekm)| EntretienPourRappel {
            vehicule_id: v.to_string(),
            type_,
            date,
            echeance_date: ed,
            echeance_km: ekm.map(i64::from),
        })
        .collect();
    let rappels = calculer_rappels(entretiens, &km, date_alger(Utc::now()));
    Ok(Json(Value::Array(
        rappels
            .into_iter()
            .map(|r| {
                let v = infos[&r.vehicule_id];
                let mut j = json!(r);
                j["vehicule"] = json!(format!("{} {}", v.2, v.3));
                j["immatriculation"] = json!(v.4);
                j["kilometrageActuel"] = json!(v.1);
                j
            })
            .collect(),
    )))
}

fn schema_entretien() -> Vec<C> {
    let km = || T::Entier(0, 2_000_000);
    vec![
        c("vehiculeId", T::Uuid),
        c("type", T::Choix(TYPES_ENTRETIEN)),
        c("date", T::Date),
        c("kilometrage", km()).nul(),
        c("cout", T::Montant(false)).defaut(json!(0)),
        c("prochaineEcheanceDate", T::Date).nul(),
        c("prochaineEcheanceKm", km()).nul(),
        c("prestataire", texte(0, 150)).nul(),
        c("notes", brut(0, 2000)).nul(),
    ]
}

fn valider_entretien(corps: Value) -> Result<Map<String, Value>, ErreurApi> {
    valider_avec(corps, |ch| {
        let e = schema::objet(ch, &schema_entretien())?;
        if let (Some(echeance), Some(date)) = (
            e.get("prochaineEcheanceDate").and_then(Value::as_str),
            e.get("date").and_then(Value::as_str),
        ) && echeance < date
        {
            ch.erreur("prochaineEcheanceDate", "validation.echeance_avant_date");
        }
        Some(e)
    })
}

fn uuid_de(v: &Value) -> Uuid {
    v.as_str().and_then(|s| Uuid::try_parse(s).ok()).unwrap_or_default()
}

async fn creer(
    State(etat): State<Etat>,
    Agence(moi, a): Agence,
    Corps(Brut(corps)): Corps<Brut>,
) -> Result<(StatusCode, Json<Value>), ErreurApi> {
    a.exiger("flotte.modifier")?;
    let mut e = valider_entretien(corps)?;
    let vehicule = vehicule_de_l_agence(&etat, a.agence_id, uuid_de(&e["vehiculeId"])).await?;
    // Échéance proposée par défaut si l'agence ne l'a pas saisie (null = aucune échéance voulue).
    let kilometrage = e.get("kilometrage").and_then(Value::as_i64);
    let date: NaiveDate = e["date"].as_str().and_then(|d| d.parse().ok()).unwrap_or_default();
    let (date_defaut, km_defaut) =
        prochaine_echeance(e["type"].as_str().unwrap_or_default(), date, kilometrage);
    e.entry("prochaineEcheanceDate").or_insert(json!(date_defaut));
    e.entry("prochaineEcheanceKm").or_insert(json!(km_defaut));
    e.insert("agenceId".into(), json!(a.agence_id));
    e.insert("creePar".into(), json!(moi.id));
    let ligne = table::inserer(&etat.db, "entretiens", &e).await?;
    if let Some(k) = kilometrage
        && k > vehicule["kilometrage"].as_i64().unwrap_or(0)
    {
        sqlx::query("UPDATE vehicules SET kilometrage = $2 WHERE id = $1")
            .bind(uuid_de(&vehicule["id"]))
            .bind(k as i32)
            .execute(&etat.db)
            .await?;
    }
    noter(
        &etat,
        "entretien.creer",
        "vehicule",
        uuid_de(&vehicule["id"]),
        a.agence_id,
        moi.id,
        json!({
            "type": e["type"],
            "cout": e["cout"],
        }),
    )
    .await?;
    Ok((StatusCode::CREATED, Json(ligne)))
}

async fn modifier(
    State(etat): State<Etat>,
    Agence(_, a): Agence,
    Path(id): Path<String>,
    Corps(Brut(corps)): Corps<Brut>,
) -> Result<Json<Value>, ErreurApi> {
    a.exiger("flotte.modifier")?;
    let id = uuid_chemin(&id)?;
    let mut e = valider_entretien(corps)?;
    vehicule_de_l_agence(&etat, a.agence_id, uuid_de(&e["vehiculeId"])).await?;
    for k in ["kilometrage", "prochaineEcheanceDate", "prochaineEcheanceKm", "prestataire", "notes"]
    {
        e.entry(k).or_insert(Value::Null);
    }
    table::modifier(&etat.db, "entretiens", &Cible::de_agence(id, a.agence_id), &e)
        .await?
        .map(Json)
        .ok_or(ErreurApi::new(Code::Introuvable))
}

async fn supprimer(
    State(etat): State<Etat>,
    Agence(moi, a): Agence,
    Path(id): Path<String>,
) -> Result<StatusCode, ErreurApi> {
    a.exiger("flotte.modifier")?;
    let id = uuid_chemin(&id)?;
    if !table::supprimer(&etat.db, "entretiens", &Cible::de_agence(id, a.agence_id)).await? {
        return Err(Code::Introuvable.into());
    }
    noter(&etat, "entretien.supprimer", "entretien", id, a.agence_id, moi.id, Value::Null).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Rentabilité (4.10) : revenus des locations réalisées moins les coûts d'entretien.
async fn rentabilite_vehicule(
    State(etat): State<Etat>,
    Agence(_, a): Agence,
    Path(id): Path<String>,
) -> Result<Json<Value>, ErreurApi> {
    let id = uuid_chemin(&id)?;
    vehicule_de_l_agence(&etat, a.agence_id, id).await?;
    let (revenus, locations): (i32, i32) = sqlx::query_as(
        "SELECT coalesce(sum(prix_total + coalesce((frais_retour->>'total')::int, 0)), 0)::int,
                count(*)::int
         FROM reservations
         WHERE vehicule_id = $1 AND agence_id = $2 AND statut IN ('en_cours', 'terminee')
           AND origine <> 'blocage'",
    )
    .bind(id)
    .bind(a.agence_id)
    .fetch_one(&etat.db)
    .await?;
    let couts: i32 = sqlx::query_scalar(
        "SELECT coalesce(sum(cout), 0)::int FROM entretiens WHERE vehicule_id = $1 AND agence_id = $2",
    )
    .bind(id)
    .bind(a.agence_id)
    .fetch_one(&etat.db)
    .await?;
    let mut r = rentabilite(i64::from(revenus), i64::from(couts));
    r["vehiculeId"] = json!(id);
    r["locations"] = json!(locations);
    Ok(Json(r))
}
