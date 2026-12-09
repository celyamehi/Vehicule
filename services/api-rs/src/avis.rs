//! Avis clients (règle 6.3.9) et messagerie client ↔ agence (3.5), comme
//! `avis-messages.controller.ts`.

use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::{get, post},
};
use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::agence::noter;
use crate::auth::garde::{Admin, Agence, Connecte};
use crate::erreurs::{Code, ErreurApi};
use crate::etat::{Etat, ligne_json};
use crate::journal::{self, Entree};
use crate::reservations::client::uuid_chemin;
use crate::schema::{self, T, c, texte};
use crate::table;
use crate::temps_reel::{vers_agence, vers_utilisateur};
use crate::validation::{Brut, Champs, Corps, Parametres, Valider};

pub fn routes() -> Router<Etat> {
    Router::new()
        .route("/moi/reservations/{id}/avis", get(mon_avis).post(donner_avis))
        .route("/agences/{id}/avis", get(avis_agence))
        .route("/agence/avis", get(avis_de_mon_agence))
        .route("/agence/avis/{id}/reponse", post(repondre))
        .route("/agence/avis/{id}/signaler", post(signaler))
        .route("/admin/avis", get(avis_admin))
        .route("/admin/avis/{id}/decision", post(moderer))
        .route("/moi/reservations/{id}/messages", get(messages_client).post(ecrire_client))
        .route("/agence/reservations/{id}/messages", get(messages_agence).post(ecrire_agence))
        .route("/agence/conversations", get(conversations))
        .route("/agence/messages/non-lus", get(non_lus))
}

/// Délai pour donner un avis après le retour.
const AVIS_APRES_RETOUR_JOURS: i64 = 14;

/// Nom affiché publiquement : prénom et initiale du nom (vie privée).
const NOM_PUBLIC: &str = "nullif(concat_ws(' ', u.prenom, left(u.nom, 1) || '.'), '')";

fn avis_possible(statut: &str, retour_le: Option<DateTime<Utc>>) -> bool {
    let Some(retour) = retour_le.filter(|_| statut == "terminee") else { return false };
    let ecoule = Utc::now() - retour;
    ecoule >= Duration::zero() && ecoule <= Duration::days(AVIS_APRES_RETOUR_JOURS)
}

/// Réservation du client : (agence, véhicule, statut, retour, code, client).
type Resa = (Uuid, Uuid, String, Option<DateTime<Utc>>, String, Option<Uuid>);

async fn reservation_du_client(etat: &Etat, id: Uuid, client: Uuid) -> Result<Resa, ErreurApi> {
    sqlx::query_as(
        "SELECT agence_id, vehicule_id, statut::text, retour_le, code, client_id FROM reservations
         WHERE id = $1 AND client_id = $2",
    )
    .bind(id)
    .bind(client)
    .fetch_optional(&etat.db)
    .await?
    .ok_or(ErreurApi::new(Code::Introuvable))
}

async fn reservation_de_l_agence(etat: &Etat, id: Uuid, agence: Uuid) -> Result<Resa, ErreurApi> {
    sqlx::query_as(
        "SELECT agence_id, vehicule_id, statut::text, retour_le, code, client_id FROM reservations
         WHERE id = $1 AND agence_id = $2 AND origine <> 'blocage'",
    )
    .bind(id)
    .bind(agence)
    .fetch_optional(&etat.db)
    .await?
    .ok_or(ErreurApi::new(Code::Introuvable))
}

// ---- Avis -------------------------------------------------------------------------------------

/// L'avis du client sur sa réservation, et s'il peut encore en donner un.
async fn mon_avis(
    State(etat): State<Etat>,
    Connecte(moi): Connecte,
    Path(id): Path<String>,
) -> Result<Json<Value>, ErreurApi> {
    let id = uuid_chemin(&id)?;
    let r = reservation_du_client(&etat, id, moi.id).await?;
    let avis: Option<Value> =
        sqlx::query_scalar("SELECT to_jsonb(a) FROM avis a WHERE reservation_id = $1")
            .bind(id)
            .fetch_optional(&etat.db)
            .await?;
    let possible = avis.is_none() && avis_possible(&r.2, r.3);
    Ok(Json(json!({ "avis": avis.map(ligne_json), "possible": possible })))
}

async fn donner_avis(
    State(etat): State<Etat>,
    Connecte(moi): Connecte,
    Path(id): Path<String>,
    Corps(Brut(corps)): Corps<Brut>,
) -> Result<(StatusCode, Json<Value>), ErreurApi> {
    let id = uuid_chemin(&id)?;
    let v = schema::valider(
        corps,
        &[c("note", T::Entier(1, 5)), c("commentaire", texte(0, 1000)).opt()],
    )?;
    let r = reservation_du_client(&etat, id, moi.id).await?;
    if !avis_possible(&r.2, r.3) {
        return Err(Code::TransitionInterdite.into());
    }
    let commentaire = v.get("commentaire").and_then(Value::as_str).filter(|c| !c.is_empty());
    let avis: Option<Value> = sqlx::query_scalar(
        "INSERT INTO avis AS t (agence_id, reservation_id, vehicule_id, auteur_id, note, commentaire)
         VALUES ($1, $2, $3, $4, $5, $6) ON CONFLICT DO NOTHING RETURNING to_jsonb(t)",
    )
    .bind(r.0)
    .bind(id)
    .bind(r.1)
    .bind(moi.id)
    .bind(v["note"].as_i64().map(|n| n as i16))
    .bind(commentaire)
    .fetch_optional(&etat.db)
    .await?;
    let avis = avis.ok_or(ErreurApi::new(Code::Conflit))?;
    Ok((StatusCode::CREATED, Json(ligne_json(avis))))
}

struct Pagination {
    page: i64,
    par_page: i64,
}

impl Valider for Pagination {
    fn valider(c: &mut Champs) -> Option<Self> {
        let page = c.nombre_optionnel("page", 1.0, f64::MAX, true);
        let par_page = c.nombre_optionnel("parPage", 1.0, 100.0, true);
        Some(Pagination {
            page: page?.map_or(1, |p| p as i64),
            par_page: par_page?.map_or(20, |p| p as i64),
        })
    }
}

/// Avis publiés d'une agence, avec la note moyenne (page publique, fiche véhicule).
async fn avis_agence(
    State(etat): State<Etat>,
    Path(id): Path<String>,
    Parametres(p): Parametres<Pagination>,
) -> Result<Json<Value>, ErreurApi> {
    let id = uuid_chemin(&id)?;
    let lignes: Vec<Value> = sqlx::query_scalar(&format!(
        "SELECT jsonb_build_object('id', a.id, 'note', a.note, 'commentaire', a.commentaire,
                'reponseAgence', a.reponse_agence, 'createdAt', a.created_at,
                'auteur', {NOM_PUBLIC}, 'vehicule', v.marque || ' ' || v.modele)
         FROM avis a JOIN utilisateurs u ON u.id = a.auteur_id
         LEFT JOIN vehicules v ON v.id = a.vehicule_id
         WHERE a.agence_id = $1 AND a.statut = 'publie'
         ORDER BY a.created_at DESC LIMIT $2 OFFSET $3"
    ))
    .bind(id)
    .bind(p.par_page)
    .bind((p.page - 1) * p.par_page)
    .fetch_all(&etat.db)
    .await?;
    let notes: Vec<i16> =
        sqlx::query_scalar("SELECT note FROM avis WHERE agence_id = $1 AND statut = 'publie'")
            .bind(id)
            .fetch_all(&etat.db)
            .await?;
    let moyenne = (!notes.is_empty()).then(|| {
        let m = notes.iter().map(|n| f64::from(*n)).sum::<f64>() / notes.len() as f64;
        (m * 10.0 + 0.5).floor() / 10.0
    });
    let repartition: Vec<Value> = [5, 4, 3, 2, 1]
        .iter()
        .map(|n| json!({ "note": n, "nombre": notes.iter().filter(|x| i32::from(**x) == *n).count() }))
        .collect();
    Ok(Json(json!({
        "moyenne": moyenne,
        "nombre": notes.len(),
        "repartition": repartition,
        "avis": table::lignes(lignes),
    })))
}

async fn avis_de_mon_agence(
    State(etat): State<Etat>,
    Agence(_, a): Agence,
) -> Result<Json<Value>, ErreurApi> {
    let lignes: Vec<(Value, Option<String>, String)> = sqlx::query_as(&format!(
        "SELECT to_jsonb(a), {NOM_PUBLIC}, r.code FROM avis a
         JOIN utilisateurs u ON u.id = a.auteur_id
         JOIN reservations r ON r.id = a.reservation_id
         WHERE a.agence_id = $1 ORDER BY a.created_at DESC LIMIT 200"
    ))
    .bind(a.agence_id)
    .fetch_all(&etat.db)
    .await?;
    Ok(Json(Value::Array(
        lignes
            .into_iter()
            .map(|(avis, auteur, code)| {
                let mut avis = ligne_json(avis);
                avis["auteur"] = json!(auteur);
                avis["code"] = json!(code);
                avis
            })
            .collect(),
    )))
}

async fn repondre(
    State(etat): State<Etat>,
    Agence(moi, a): Agence,
    Path(id): Path<String>,
    Corps(Brut(corps)): Corps<Brut>,
) -> Result<Json<Value>, ErreurApi> {
    let id = uuid_chemin(&id)?;
    let v = schema::valider(corps, &[c("reponse", texte(2, 1000))])?;
    let avis: Option<Value> = sqlx::query_scalar(
        "UPDATE avis AS t SET reponse_agence = $3, repondu_le = now()
         WHERE id = $1 AND agence_id = $2 RETURNING to_jsonb(t)",
    )
    .bind(id)
    .bind(a.agence_id)
    .bind(v["reponse"].as_str())
    .fetch_optional(&etat.db)
    .await?;
    let avis = avis.ok_or(ErreurApi::new(Code::Introuvable))?;
    noter(&etat, "avis.repondre", "avis", id, a.agence_id, moi.id, Value::Null).await?;
    Ok(Json(ligne_json(avis)))
}

/// L'agence signale un avis abusif ; l'administrateur décide (section 5).
async fn signaler(
    State(etat): State<Etat>,
    Agence(_, a): Agence,
    Path(id): Path<String>,
) -> Result<Json<Value>, ErreurApi> {
    let id = uuid_chemin(&id)?;
    let avis: Option<Value> = sqlx::query_scalar(
        "UPDATE avis AS t SET signale = true WHERE id = $1 AND agence_id = $2 RETURNING to_jsonb(t)",
    )
    .bind(id)
    .bind(a.agence_id)
    .fetch_optional(&etat.db)
    .await?;
    avis.map(|a| Json(ligne_json(a))).ok_or(ErreurApi::new(Code::Introuvable))
}

struct FiltreSignales(bool);

impl Valider for FiltreSignales {
    fn valider(c: &mut Champs) -> Option<Self> {
        Some(FiltreSignales(
            c.choix_optionnel("signales", &["true", "false"])?.as_deref() == Some("true"),
        ))
    }
}

async fn avis_admin(
    State(etat): State<Etat>,
    Admin(_): Admin,
    Parametres(FiltreSignales(signales)): Parametres<FiltreSignales>,
) -> Result<Json<Value>, ErreurApi> {
    let lignes: Vec<(Value, Option<String>, String)> = sqlx::query_as(&format!(
        "SELECT to_jsonb(a), {NOM_PUBLIC}, ag.raison_sociale FROM avis a
         JOIN utilisateurs u ON u.id = a.auteur_id
         JOIN agences ag ON ag.id = a.agence_id
         WHERE (NOT $1 OR a.signale)
         ORDER BY a.signale DESC, a.created_at DESC LIMIT 200"
    ))
    .bind(signales)
    .fetch_all(&etat.db)
    .await?;
    Ok(Json(Value::Array(
        lignes
            .into_iter()
            .map(|(avis, auteur, agence)| {
                let mut avis = ligne_json(avis);
                avis["auteur"] = json!(auteur);
                avis["agence"] = json!(agence);
                avis
            })
            .collect(),
    )))
}

async fn moderer(
    State(etat): State<Etat>,
    Admin(moi): Admin,
    Path(id): Path<String>,
    Corps(Brut(corps)): Corps<Brut>,
) -> Result<Json<Value>, ErreurApi> {
    let id = uuid_chemin(&id)?;
    let v = schema::valider(corps, &[c("decision", T::Choix(&["publier", "masquer"]))])?;
    let decision = v["decision"].as_str().unwrap_or("publier");
    let avis: Option<Value> = sqlx::query_scalar(
        "UPDATE avis AS t SET statut = $2::statut_avis, signale = false WHERE id = $1
         RETURNING to_jsonb(t)",
    )
    .bind(id)
    .bind(if decision == "masquer" { "masque" } else { "publie" })
    .fetch_optional(&etat.db)
    .await?;
    let avis = avis.ok_or(ErreurApi::new(Code::Introuvable))?;
    journal::noter(
        &etat.db,
        Entree {
            action: &format!("admin.avis.{decision}"),
            entite: "avis",
            entite_id: Some(id),
            agence_id: None,
            utilisateur_id: Some(moi.id),
            details: Value::Null,
        },
    )
    .await?;
    Ok(Json(ligne_json(avis)))
}

// ---- Messagerie -------------------------------------------------------------------------------

/// Fil d'une réservation ; les messages de l'autre partie sont marqués lus.
async fn fil(etat: &Etat, reservation: Uuid, lecteur: &str) -> Result<Json<Value>, ErreurApi> {
    sqlx::query(
        "UPDATE messages SET lu_le = now()
         WHERE reservation_id = $1 AND auteur <> $2::auteur_message AND lu_le IS NULL",
    )
    .bind(reservation)
    .bind(lecteur)
    .execute(&etat.db)
    .await?;
    let lignes: Vec<Value> = sqlx::query_scalar(
        "SELECT to_jsonb(m) FROM messages m WHERE reservation_id = $1
         ORDER BY created_at LIMIT 500",
    )
    .bind(reservation)
    .fetch_all(&etat.db)
    .await?;
    Ok(Json(table::lignes(lignes)))
}

async fn envoyer(
    etat: &Etat,
    reservation: Uuid,
    r: &Resa,
    auteur_id: Uuid,
    auteur: &str,
    corps: Value,
) -> Result<(StatusCode, Json<Value>), ErreurApi> {
    let v = schema::valider(corps, &[c("texte", texte(1, 2000))])?;
    let m: Value = sqlx::query_scalar(
        "INSERT INTO messages AS t (agence_id, reservation_id, auteur_id, auteur, texte)
         VALUES ($1, $2, $3, $4::auteur_message, $5) RETURNING to_jsonb(t)",
    )
    .bind(r.0)
    .bind(reservation)
    .bind(auteur_id)
    .bind(auteur)
    .bind(v["texte"].as_str())
    .fetch_one(&etat.db)
    .await?;
    let m = ligne_json(m);
    let mut evenement = m.clone();
    evenement["code"] = json!(r.4);
    vers_agence(etat, r.0, "message.nouveau", evenement.clone());
    if let Some(client) = r.5 {
        vers_utilisateur(etat, client, "message.nouveau", evenement);
    }
    Ok((StatusCode::CREATED, Json(m)))
}

async fn messages_client(
    State(etat): State<Etat>,
    Connecte(moi): Connecte,
    Path(id): Path<String>,
) -> Result<Json<Value>, ErreurApi> {
    let id = uuid_chemin(&id)?;
    reservation_du_client(&etat, id, moi.id).await?;
    fil(&etat, id, "client").await
}

async fn ecrire_client(
    State(etat): State<Etat>,
    Connecte(moi): Connecte,
    Path(id): Path<String>,
    Corps(Brut(corps)): Corps<Brut>,
) -> Result<(StatusCode, Json<Value>), ErreurApi> {
    let id = uuid_chemin(&id)?;
    let r = reservation_du_client(&etat, id, moi.id).await?;
    envoyer(&etat, id, &r, moi.id, "client", corps).await
}

async fn messages_agence(
    State(etat): State<Etat>,
    Agence(_, a): Agence,
    Path(id): Path<String>,
) -> Result<Json<Value>, ErreurApi> {
    let id = uuid_chemin(&id)?;
    reservation_de_l_agence(&etat, id, a.agence_id).await?;
    fil(&etat, id, "agence").await
}

async fn ecrire_agence(
    State(etat): State<Etat>,
    Agence(moi, a): Agence,
    Path(id): Path<String>,
    Corps(Brut(corps)): Corps<Brut>,
) -> Result<(StatusCode, Json<Value>), ErreurApi> {
    let id = uuid_chemin(&id)?;
    let r = reservation_de_l_agence(&etat, id, a.agence_id).await?;
    envoyer(&etat, id, &r, moi.id, "agence", corps).await
}

/// Boîte de réception : une conversation par réservation, la plus récente d'abord, avec le
/// nombre de messages clients non lus.
async fn conversations(
    State(etat): State<Etat>,
    Agence(_, a): Agence,
) -> Result<Json<Value>, ErreurApi> {
    let lignes: Vec<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object('reservationId', r.id, 'code', r.code, 'statut', r.statut,
                'debut', r.debut, 'fin', r.fin, 'vehicule', v.marque || ' ' || v.modele,
                'clientId', u.id, 'prenom', u.prenom, 'nom', u.nom,
                'telephone', coalesce(u.telephone, u.telephone_contact),
                'dernierTexte', dernier.texte, 'dernierAuteur', dernier.auteur,
                'dernierLe', dernier.created_at,
                'nonLus', (SELECT count(*)::int FROM messages m2
                           WHERE m2.reservation_id = r.id AND m2.auteur = 'client'
                             AND m2.lu_le IS NULL))
         FROM reservations r
         JOIN vehicules v ON v.id = r.vehicule_id
         JOIN utilisateurs u ON u.id = r.client_id
         JOIN LATERAL (
           SELECT texte, auteur, created_at FROM messages m
           WHERE m.reservation_id = r.id ORDER BY created_at DESC LIMIT 1
         ) dernier ON true
         WHERE r.agence_id = $1
         ORDER BY dernier.created_at DESC LIMIT 200",
    )
    .bind(a.agence_id)
    .fetch_all(&etat.db)
    .await?;
    Ok(Json(table::lignes(lignes)))
}

/// Nombre de messages clients non lus, par réservation (badge du logiciel).
async fn non_lus(State(etat): State<Etat>, Agence(_, a): Agence) -> Result<Json<Value>, ErreurApi> {
    let lignes: Vec<(Uuid, i32)> = sqlx::query_as(
        "SELECT reservation_id, count(*)::int FROM messages
         WHERE agence_id = $1 AND auteur = 'client' AND lu_le IS NULL GROUP BY reservation_id",
    )
    .bind(a.agence_id)
    .fetch_all(&etat.db)
    .await?;
    Ok(Json(Value::Array(
        lignes.into_iter().map(|(r, n)| json!({ "reservationId": r, "n": n })).collect(),
    )))
}
