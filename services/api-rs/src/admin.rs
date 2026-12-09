//! Back-office de base (section 5, périmètre Phase 1), comme `admin/admin.controller.ts`.

use axum::{
    Json, Router,
    extract::{Path, State},
    routing::{get, post},
};
use chrono::{Datelike, NaiveDate, Utc};
use serde_json::{Value, json};
use std::time::Duration;
use uuid::Uuid;

use crate::agence::minuit_alger;
use crate::auth::garde::Admin;
use crate::erreurs::{Code, ErreurApi};
use crate::etat::{Etat, ligne_json};
use crate::journal::{self, Entree};
use crate::regles::date_alger;
use crate::regles_reservation::STATUTS_RESERVATION;
use crate::reservations::{DTO, client::uuid_chemin};
use crate::schema::{self, T, c, texte};
use crate::stockage::LECTURE_COURTE;
use crate::table;
use crate::validation::{Brut, Champs, Corps, Parametres, Valider};

pub fn routes() -> Router<Etat> {
    Router::new()
        .route("/admin/agences", get(agences))
        .route("/admin/agences/{id}", get(agence))
        .route("/admin/agences/{id}/decision", post(decider))
        .route("/admin/reservations", get(reservations))
        .route("/admin/documents", get(documents))
        .route("/admin/documents/{id}/decision", post(decider_document))
        .route("/admin/utilisateurs", get(utilisateurs))
        .route("/admin/utilisateurs/{id}/decision", post(decider_utilisateur))
        .route("/admin/stats", get(stats))
}

const STATUTS_AGENCE: &[&str] = &["en_attente", "validee", "suspendue"];

async fn noter(
    etat: &Etat,
    action: &str,
    entite: &str,
    id: Option<Uuid>,
    agence: Option<Uuid>,
    moi: Uuid,
    details: Value,
) -> Result<(), ErreurApi> {
    journal::noter(
        &etat.db,
        Entree {
            action,
            entite,
            entite_id: id,
            agence_id: agence,
            utilisateur_id: Some(moi),
            details,
        },
    )
    .await?;
    Ok(())
}

fn motif(recherche: Option<String>) -> Option<String> {
    recherche.filter(|r| !r.is_empty()).map(|r| format!("%{r}%"))
}

// ---- Agences ----------------------------------------------------------------------------------

struct FiltreAgences {
    statut: Option<String>,
    recherche: Option<String>,
}

impl Valider for FiltreAgences {
    fn valider(c: &mut Champs) -> Option<Self> {
        let statut = c.choix_optionnel("statut", STATUTS_AGENCE);
        let recherche = c.texte_facultatif("recherche");
        let recherche = recherche?;
        if recherche.as_ref().is_some_and(|r| r.chars().count() > 100) {
            c.erreur("recherche", "Too big: expected string to have <=100 characters");
            return None;
        }
        Some(FiltreAgences { statut: statut?, recherche })
    }
}

async fn agences(
    State(etat): State<Etat>,
    Admin(_): Admin,
    Parametres(q): Parametres<FiltreAgences>,
) -> Result<Json<Value>, ErreurApi> {
    let lignes: Vec<(Value, i32, Option<String>)> = sqlx::query_as(
        "SELECT to_jsonb(a),
                (SELECT count(*)::int FROM vehicules v WHERE v.agence_id = a.id),
                (SELECT coalesce(u.telephone, u.email) FROM membres_agence m
                   JOIN utilisateurs u ON u.id = m.utilisateur_id
                  WHERE m.agence_id = a.id AND m.role = 'gerant' ORDER BY m.created_at LIMIT 1)
         FROM agences a
         WHERE ($1::text IS NULL OR a.statut::text = $1)
           AND ($2::text IS NULL OR a.raison_sociale ILIKE $2 OR a.nif ILIKE $2)
         ORDER BY a.statut, a.created_at DESC",
    )
    .bind(q.statut)
    .bind(motif(q.recherche))
    .fetch_all(&etat.db)
    .await?;
    Ok(Json(Value::Array(
        lignes
            .into_iter()
            .map(|(a, n, gerant)| {
                let mut a = ligne_json(a);
                a["nbVehicules"] = json!(n);
                a["telephoneGerant"] = json!(gerant);
                a
            })
            .collect(),
    )))
}

fn cles(v: &Value) -> Vec<String> {
    v.as_array().into_iter().flatten().filter_map(|c| c.as_str().map(String::from)).collect()
}

async fn agence(
    State(etat): State<Etat>,
    Admin(moi): Admin,
    Path(id): Path<String>,
) -> Result<Json<Value>, ErreurApi> {
    let id = uuid_chemin(&id)?;
    let a: Option<Value> = sqlx::query_scalar("SELECT to_jsonb(a) FROM agences a WHERE id = $1")
        .bind(id)
        .fetch_optional(&etat.db)
        .await?;
    let mut a = ligne_json(a.ok_or(ErreurApi::new(Code::Introuvable))?);
    let membres: Vec<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object('nom', u.nom, 'prenom', u.prenom,
                'telephone', coalesce(u.telephone, u.telephone_contact), 'role', m.role)
         FROM membres_agence m JOIN utilisateurs u ON u.id = m.utilisateur_id
         WHERE m.agence_id = $1",
    )
    .bind(id)
    .fetch_all(&etat.db)
    .await?;
    let points: Vec<Value> =
        sqlx::query_scalar("SELECT to_jsonb(p) FROM points_retrait p WHERE agence_id = $1")
            .bind(id)
            .fetch_all(&etat.db)
            .await?;
    let n: i32 = sqlx::query_scalar("SELECT count(*)::int FROM vehicules WHERE agence_id = $1")
        .bind(id)
        .fetch_one(&etat.db)
        .await?;
    let justificatifs = cles(&a["justificatifs"]);
    if !justificatifs.is_empty() {
        noter(
            &etat,
            "document.consulter",
            "agence",
            Some(id),
            None,
            moi.id,
            json!({
                "justificatifs": justificatifs.len(),
            }),
        )
        .await?;
    }
    a["justificatifsUrls"] = json!(
        justificatifs
            .iter()
            .map(|c| etat.stockage.url_lecture(c, LECTURE_COURTE))
            .collect::<Vec<_>>()
    );
    a["photosUrls"] = json!(
        cles(&a["photos"])
            .iter()
            .map(|c| etat.stockage.url_lecture(c, Duration::from_secs(3600)))
            .collect::<Vec<_>>()
    );
    a["membres"] = Value::Array(membres);
    a["points"] = table::lignes(points);
    a["nbVehicules"] = json!(n);
    Ok(Json(a))
}

/// Valider, suspendre ou réactiver une agence (seule une agence validée est visible).
async fn decider(
    State(etat): State<Etat>,
    Admin(moi): Admin,
    Path(id): Path<String>,
    Corps(Brut(corps)): Corps<Brut>,
) -> Result<Json<Value>, ErreurApi> {
    let id = uuid_chemin(&id)?;
    let v = schema::valider(
        corps,
        &[
            c("decision", T::Choix(&["valider", "suspendre", "reactiver"])),
            c("motif", texte(0, 500)).opt(),
            c("tauxCommissionBp", T::Entier(0, 10_000)).opt(),
        ],
    )?;
    let decision = v["decision"].as_str().unwrap_or("valider").to_string();
    let a: Option<Value> = sqlx::query_scalar(
        "UPDATE agences AS a SET statut = $2::statut_agence, motif_statut = $3,
                validee_le = CASE WHEN $5 THEN now() ELSE validee_le END,
                taux_commission_bp = coalesce($4, taux_commission_bp)
         WHERE id = $1 RETURNING to_jsonb(a)",
    )
    .bind(id)
    .bind(if decision == "suspendre" { "suspendue" } else { "validee" })
    .bind(v.get("motif").and_then(Value::as_str))
    .bind(v.get("tauxCommissionBp").and_then(Value::as_i64).map(|t| t as i32))
    .bind(decision == "valider")
    .fetch_optional(&etat.db)
    .await?;
    let a = a.ok_or(ErreurApi::new(Code::Introuvable))?;
    noter(
        &etat,
        &format!("admin.agence.{decision}"),
        "agence",
        Some(id),
        Some(id),
        moi.id,
        Value::Object(v),
    )
    .await?;
    Ok(Json(ligne_json(a)))
}

// ---- Réservations -----------------------------------------------------------------------------

struct FiltreReservations {
    page: i64,
    par_page: i64,
    statut: Option<String>,
    recherche: Option<String>,
}

impl Valider for FiltreReservations {
    fn valider(c: &mut Champs) -> Option<Self> {
        let page = c.nombre_optionnel("page", 1.0, f64::MAX, true);
        let par_page = c.nombre_optionnel("parPage", 1.0, 100.0, true);
        let statut = c.choix_optionnel("statut", STATUTS_RESERVATION);
        let recherche = recherche(c);
        Some(FiltreReservations {
            page: page?.map_or(1, |p| p as i64),
            par_page: par_page?.map_or(20, |p| p as i64),
            statut: statut?,
            recherche: recherche?,
        })
    }
}

/// `recherche` : texte facultatif, espaces retirés, 100 caractères au plus.
fn recherche(c: &mut Champs) -> Option<Option<String>> {
    let r = c.texte_facultatif("recherche")?.map(|r| r.trim().to_string());
    if r.as_ref().is_some_and(|r| r.chars().count() > 100) {
        c.erreur("recherche", "Too big: expected string to have <=100 characters");
        return None;
    }
    Some(r)
}

async fn reservations(
    State(etat): State<Etat>,
    Admin(_): Admin,
    Parametres(q): Parametres<FiltreReservations>,
) -> Result<Json<Value>, ErreurApi> {
    let lignes: Vec<(Value, String, Option<String>, String)> = sqlx::query_as(&format!(
        "SELECT {DTO}, a.raison_sociale, coalesce(u.telephone, u.telephone_contact),
                v.marque || ' ' || v.modele
         FROM reservations r
         JOIN agences a ON a.id = r.agence_id
         JOIN vehicules v ON v.id = r.vehicule_id
         LEFT JOIN utilisateurs u ON u.id = r.client_id
         WHERE r.origine <> 'blocage'
           AND ($1::text IS NULL OR r.statut::text = $1)
           AND ($2::text IS NULL OR r.code ILIKE $2 OR u.telephone ILIKE $2
                OR u.telephone_contact ILIKE $2 OR u.email ILIKE $2 OR a.raison_sociale ILIKE $2)
         ORDER BY r.created_at DESC LIMIT $3 OFFSET $4"
    ))
    .bind(q.statut)
    .bind(motif(q.recherche))
    .bind(q.par_page)
    .bind((q.page - 1) * q.par_page)
    .fetch_all(&etat.db)
    .await?;
    Ok(Json(Value::Array(
        lignes
            .into_iter()
            .map(|(r, agence, client, vehicule)| {
                let mut r = ligne_json(r);
                r["agence"] = json!(agence);
                r["client"] = json!(client);
                r["vehicule"] = json!(vehicule);
                r
            })
            .collect(),
    )))
}

// ---- Documents et comptes ---------------------------------------------------------------------

async fn documents(State(etat): State<Etat>, Admin(moi): Admin) -> Result<Json<Value>, ErreurApi> {
    let docs: Vec<(Value, Value)> = sqlx::query_as(
        "SELECT to_jsonb(d), jsonb_build_object(
                  'telephone', coalesce(u.telephone, u.telephone_contact),
                  'nom', u.nom, 'prenom', u.prenom)
         FROM documents_identite d JOIN utilisateurs u ON u.id = d.utilisateur_id
         WHERE d.statut_verification = 'en_attente'
         ORDER BY d.created_at LIMIT 100",
    )
    .fetch_all(&etat.db)
    .await?;
    if !docs.is_empty() {
        noter(
            &etat,
            "document.consulter",
            "documents_identite",
            None,
            None,
            moi.id,
            json!({
                "nombre": docs.len(),
            }),
        )
        .await?;
    }
    let url = |c: &Value| c.as_str().map(|c| etat.stockage.url_lecture(c, LECTURE_COURTE));
    Ok(Json(Value::Array(
        docs.into_iter()
            .map(|(d, u)| {
                let mut d = ligne_json(d);
                d["urls"] = json!({
                    "recto": url(&d["fichiers"]["recto"]),
                    "verso": url(&d["fichiers"]["verso"]),
                });
                d["utilisateur"] = u;
                d
            })
            .collect(),
    )))
}

async fn decider_document(
    State(etat): State<Etat>,
    Admin(moi): Admin,
    Path(id): Path<String>,
    Corps(Brut(corps)): Corps<Brut>,
) -> Result<Json<Value>, ErreurApi> {
    let id = uuid_chemin(&id)?;
    let v = schema::valider(corps, &[c("decision", T::Choix(&["verifie", "refuse"]))])?;
    let decision = v["decision"].as_str().unwrap_or("refuse");
    let d: Option<Value> = sqlx::query_scalar(
        "UPDATE documents_identite AS d SET statut_verification = $2::statut_verification,
                verifie_par = $3, verifie_le = now()
         WHERE id = $1 RETURNING to_jsonb(d)",
    )
    .bind(id)
    .bind(decision)
    .bind(moi.id)
    .fetch_optional(&etat.db)
    .await?;
    let d = d.ok_or(ErreurApi::new(Code::Introuvable))?;
    noter(
        &etat,
        &format!("admin.document.{decision}"),
        "document",
        Some(id),
        None,
        moi.id,
        Value::Null,
    )
    .await?;
    Ok(Json(ligne_json(d)))
}

struct Recherche(Option<String>);

impl Valider for Recherche {
    fn valider(c: &mut Champs) -> Option<Self> {
        recherche(c).map(Recherche)
    }
}

async fn utilisateurs(
    State(etat): State<Etat>,
    Admin(_): Admin,
    Parametres(Recherche(r)): Parametres<Recherche>,
) -> Result<Json<Value>, ErreurApi> {
    let lignes: Vec<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object('id', id, 'telephone', coalesce(telephone, telephone_contact),
                'nom', nom, 'prenom', prenom, 'statut', statut, 'rolePlateforme', role_plateforme,
                'createdAt', created_at)
         FROM utilisateurs
         WHERE $1::text IS NULL OR telephone ILIKE $1 OR telephone_contact ILIKE $1
            OR email ILIKE $1 OR nom ILIKE $1 OR prenom ILIKE $1
         ORDER BY created_at DESC LIMIT 100",
    )
    .bind(motif(r))
    .fetch_all(&etat.db)
    .await?;
    Ok(Json(table::lignes(lignes)))
}

async fn decider_utilisateur(
    State(etat): State<Etat>,
    Admin(moi): Admin,
    Path(id): Path<String>,
    Corps(Brut(corps)): Corps<Brut>,
) -> Result<Json<Value>, ErreurApi> {
    let id = uuid_chemin(&id)?;
    let v = schema::valider(corps, &[c("decision", T::Choix(&["bloquer", "debloquer"]))])?;
    let decision = v["decision"].as_str().unwrap_or("debloquer");
    let u: Option<(Uuid, String)> = sqlx::query_as(
        "UPDATE utilisateurs SET statut = $2::statut_utilisateur
         WHERE id = $1 AND role_plateforme <> 'admin' RETURNING id, statut::text",
    )
    .bind(id)
    .bind(if decision == "bloquer" { "bloque" } else { "actif" })
    .fetch_optional(&etat.db)
    .await?;
    let (uid, statut) = u.ok_or(ErreurApi::new(Code::Introuvable))?;
    if decision == "bloquer" {
        sqlx::query(
            "UPDATE sessions SET revoque_le = now() WHERE utilisateur_id = $1 AND revoque_le IS NULL",
        )
        .bind(id)
        .execute(&etat.db)
        .await?;
    }
    noter(
        &etat,
        &format!("admin.utilisateur.{decision}"),
        "utilisateur",
        Some(id),
        None,
        moi.id,
        Value::Null,
    )
    .await?;
    Ok(Json(json!({ "id": uid, "statut": statut })))
}

// ---- Statistiques -----------------------------------------------------------------------------

/// Indicateurs de la section 15, depuis le début du mois (heure d'Alger).
async fn stats(State(etat): State<Etat>, Admin(_): Admin) -> Result<Json<Value>, ErreurApi> {
    let jour = date_alger(Utc::now());
    let debut_mois =
        minuit_alger(NaiveDate::from_ymd_opt(jour.year(), jour.month(), 1).unwrap_or(jour));
    let s: Value = sqlx::query_scalar(
        "SELECT jsonb_build_object(
          'agencesValidees', (SELECT count(*)::int FROM agences WHERE statut = 'validee'),
          'agencesEnAttente', (SELECT count(*)::int FROM agences WHERE statut = 'en_attente'),
          'agencesActives', (SELECT count(DISTINCT agence_id)::int FROM journal_actions
             WHERE agence_id IS NOT NULL AND created_at > now() - interval '30 days'),
          'vehiculesVisibles', (SELECT count(*)::int FROM vehicules v JOIN agences a ON a.id = v.agence_id
             WHERE v.visible_plateforme AND a.statut = 'validee' AND v.statut <> 'hors_service'),
          'reservationsPlateformeMois', (SELECT count(*)::int FROM reservations
             WHERE origine = 'plateforme' AND confirmee_le >= $1),
          'chiffreAffairesPlateformeMois', (SELECT coalesce(sum(prix_total), 0)::int FROM reservations
             WHERE origine = 'plateforme' AND statut IN ('confirmee', 'en_cours', 'terminee')
               AND confirmee_le >= $1),
          'demandes', (SELECT count(*)::int FROM reservations
             WHERE origine = 'plateforme' AND created_at >= $1),
          'acceptees', (SELECT count(*)::int FROM reservations
             WHERE origine = 'plateforme' AND created_at >= $1
               AND statut IN ('confirmee', 'en_cours', 'terminee', 'annulee_client',
                              'annulee_agence', 'non_presentation')),
          'delaiMedian', (SELECT percentile_cont(0.5) WITHIN GROUP
               (ORDER BY extract(epoch FROM confirmee_le - created_at) / 60)
             FROM reservations WHERE origine = 'plateforme' AND confirmee_le IS NOT NULL
               AND created_at >= $1))",
    )
    .bind(debut_mois)
    .fetch_one(&etat.db)
    .await?;
    let par_wilaya: Vec<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object('wilaya', a.wilaya, 'reservations', count(r.id)::int,
                'chiffre_affaires', coalesce(sum(r.prix_total), 0)::int)
         FROM reservations r JOIN agences a ON a.id = r.agence_id
         WHERE r.origine = 'plateforme' AND r.statut IN ('confirmee', 'en_cours', 'terminee')
         GROUP BY a.wilaya ORDER BY count(r.id) DESC",
    )
    .fetch_all(&etat.db)
    .await?;
    let par_agence: Vec<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object('id', a.id, 'raison_sociale', a.raison_sociale,
                'reservations', count(r.id)::int,
                'chiffre_affaires', coalesce(sum(r.prix_total), 0)::int)
         FROM agences a LEFT JOIN reservations r ON r.agence_id = a.id
           AND r.origine = 'plateforme' AND r.statut IN ('confirmee', 'en_cours', 'terminee')
         WHERE a.statut = 'validee'
         GROUP BY a.id ORDER BY count(r.id) DESC LIMIT 20",
    )
    .fetch_all(&etat.db)
    .await?;
    let demandes = s["demandes"].as_i64().unwrap_or(0);
    let taux = (demandes > 0).then(|| {
        let t = s["acceptees"].as_f64().unwrap_or(0.0) / demandes as f64 * 1000.0;
        (t + 0.5).floor() / 10.0
    });
    let delai = s["delaiMedian"].as_f64().map(|d| (d + 0.5).floor() as i64);
    Ok(Json(json!({
        "agencesValidees": s["agencesValidees"],
        "agencesEnAttente": s["agencesEnAttente"],
        "agencesActives": s["agencesActives"],
        "vehiculesVisibles": s["vehiculesVisibles"],
        "reservationsPlateformeMois": s["reservationsPlateformeMois"],
        "chiffreAffairesPlateformeMois": s["chiffreAffairesPlateformeMois"],
        "tauxAcceptation": taux,
        "delaiMedianConfirmationMinutes": delai,
        "parWilaya": par_wilaya,
        "parAgence": par_agence,
    })))
}
