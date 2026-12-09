//! Dépenses, caisse et statistiques de la flotte, comme `caisse.controller.ts`. Les paiements
//! des locations entrent seuls dans la caisse ; les dépenses et les coûts d'entretien en
//! sortent (D43).

use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::get,
};
use chrono::{DateTime, Duration, NaiveDate, Utc};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::{minuit_alger, noter};
use crate::auth::garde::Agence;
use crate::erreurs::{Code, ErreurApi};
use crate::etat::{Etat, iso, ligne_json};
use crate::schema::{self, C, T, brut, c, texte};
use crate::table::{self, Cible};
use crate::validation::{Brut, Champs, Corps, Parametres, Valider};

pub const MOYENS_PAIEMENT: &[&str] =
    &["especes", "cib", "edahabia", "virement", "baridimob", "cheque"];

const CATEGORIES_DEPENSE: &[&str] = &[
    "carburant",
    "pneus",
    "reparation",
    "entretien",
    "assurance",
    "lavage",
    "loyer",
    "salaires",
    "taxes",
    "publicite",
    "autre",
];

pub fn routes() -> Router<Etat> {
    Router::new()
        .route("/agence/depenses", get(lister).post(creer))
        .route("/agence/depenses/{id}", axum::routing::patch(modifier).delete(supprimer))
        .route("/agence/caisse", get(caisse))
        .route("/agence/statistiques/vehicules", get(statistiques))
}

/// Période en dates calendaires d'Alger, bornes incluses.
pub struct PeriodeJours {
    pub du: NaiveDate,
    pub au: NaiveDate,
}

impl Valider for PeriodeJours {
    fn valider(c: &mut Champs) -> Option<Self> {
        let du = c.date("du");
        let au = c.date("au");
        let (du, au) = (du?, au?);
        c.verifier(au >= du, "au", "validation.fin_avant_debut");
        Some(PeriodeJours { du, au })
    }
}

impl PeriodeJours {
    /// Bornes instantanées : [du 00:00, au+1 00:00) à Alger, et le nombre de jours.
    fn bornes(&self) -> (DateTime<Utc>, DateTime<Utc>, i64) {
        let debut = minuit_alger(self.du);
        let fin = minuit_alger(self.au) + Duration::days(1);
        (debut, fin, (fin - debut).num_days())
    }
}

/// Sens d'un paiement dans la caisse.
pub fn sens_paiement(type_: &str) -> &'static str {
    match type_ {
        "acompte" | "solde" | "frais" => "entree",
        "remboursement" => "sortie",
        _ => "caution",
    }
}

async fn verifier_vehicule(etat: &Etat, agence: Uuid, v: Option<&Value>) -> Result<(), ErreurApi> {
    let Some(id) = v.and_then(Value::as_str).and_then(|s| Uuid::try_parse(s).ok()) else {
        return Ok(());
    };
    let existe: Option<Uuid> =
        sqlx::query_scalar("SELECT id FROM vehicules WHERE id = $1 AND agence_id = $2")
            .bind(id)
            .bind(agence)
            .fetch_optional(&etat.db)
            .await?;
    existe.map(|_| ()).ok_or(ErreurApi::new(Code::Introuvable))
}

// ---- Dépenses ---------------------------------------------------------------------------------

/// Dépenses saisies et coûts d'entretien (en lecture seule) de la période, plus récents d'abord.
async fn sorties(etat: &Etat, agence: Uuid, p: &PeriodeJours) -> Result<Vec<Value>, ErreurApi> {
    let manuelles: Vec<(Value, Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT to_jsonb(d), v.marque || ' ' || v.modele, v.immatriculation
         FROM depenses d LEFT JOIN vehicules v ON v.id = d.vehicule_id
         WHERE d.agence_id = $1 AND d.date >= $2 AND d.date <= $3
         ORDER BY d.date DESC, d.created_at DESC",
    )
    .bind(agence)
    .bind(p.du)
    .bind(p.au)
    .fetch_all(&etat.db)
    .await?;
    let entretiens: Vec<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object('id', e.id, 'origine', 'entretien', 'categorie', e.type,
                'libelle', coalesce(e.prestataire, ''), 'montant', e.cout, 'date', e.date,
                'vehiculeId', e.vehicule_id, 'moyen', NULL, 'notes', e.notes,
                'vehicule', v.marque || ' ' || v.modele, 'immatriculation', v.immatriculation)
         FROM entretiens e JOIN vehicules v ON v.id = e.vehicule_id
         WHERE e.agence_id = $1 AND e.cout > 0 AND e.date >= $2 AND e.date <= $3
         ORDER BY e.date DESC",
    )
    .bind(agence)
    .bind(p.du)
    .bind(p.au)
    .fetch_all(&etat.db)
    .await?;
    let mut toutes: Vec<Value> = manuelles
        .into_iter()
        .map(|(d, vehicule, immatriculation)| {
            let mut d = ligne_json(d);
            d["origine"] = json!("depense");
            d["vehicule"] = json!(vehicule);
            d["immatriculation"] = json!(immatriculation);
            d
        })
        .chain(entretiens)
        .collect();
    let date = |v: &Value| v["date"].as_str().unwrap_or("").to_string();
    toutes.sort_by_key(|v| std::cmp::Reverse(date(v)));
    Ok(toutes)
}

async fn lister(
    State(etat): State<Etat>,
    Agence(_, a): Agence,
    Parametres(p): Parametres<PeriodeJours>,
) -> Result<Json<Value>, ErreurApi> {
    a.exiger("encaissements")?;
    Ok(Json(Value::Array(sorties(&etat, a.agence_id, &p).await?)))
}

fn schema_depense() -> Vec<C> {
    vec![
        c("categorie", T::Choix(CATEGORIES_DEPENSE)),
        c("libelle", texte(2, 200)),
        c("montant", T::Montant(true)),
        c("date", T::Date),
        c("vehiculeId", T::Uuid).nul(),
        c("moyen", T::Choix(MOYENS_PAIEMENT)).nul(),
        c("notes", brut(0, 2000)).nul(),
    ]
}

/// Valeurs d'une dépense : les champs facultatifs absents valent null.
fn depense(corps: Value) -> Result<Map<String, Value>, ErreurApi> {
    let mut d = schema::valider(corps, &schema_depense())?;
    for k in ["vehiculeId", "moyen", "notes"] {
        d.entry(k).or_insert(Value::Null);
    }
    Ok(d)
}

fn id_de(v: &Value) -> Uuid {
    v["id"].as_str().and_then(|s| Uuid::try_parse(s).ok()).unwrap_or_default()
}

async fn creer(
    State(etat): State<Etat>,
    Agence(moi, a): Agence,
    Corps(Brut(corps)): Corps<Brut>,
) -> Result<(StatusCode, Json<Value>), ErreurApi> {
    a.exiger("encaissements")?;
    let mut d = depense(corps)?;
    verifier_vehicule(&etat, a.agence_id, d.get("vehiculeId")).await?;
    d.insert("agenceId".into(), json!(a.agence_id));
    d.insert("creePar".into(), json!(moi.id));
    let ligne = table::inserer(&etat.db, "depenses", &d).await?;
    noter(
        &etat,
        "depense.creer",
        "depense",
        id_de(&ligne),
        a.agence_id,
        moi.id,
        json!({
            "montant": d["montant"],
            "categorie": d["categorie"],
        }),
    )
    .await?;
    Ok((StatusCode::CREATED, Json(ligne)))
}

async fn modifier(
    State(etat): State<Etat>,
    Agence(moi, a): Agence,
    Path(id): Path<String>,
    Corps(Brut(corps)): Corps<Brut>,
) -> Result<Json<Value>, ErreurApi> {
    a.exiger("encaissements")?;
    let id = crate::reservations::client::uuid_chemin(&id)?;
    let d = depense(corps)?;
    verifier_vehicule(&etat, a.agence_id, d.get("vehiculeId")).await?;
    let ligne = table::modifier(&etat.db, "depenses", &Cible::de_agence(id, a.agence_id), &d)
        .await?
        .ok_or(ErreurApi::new(Code::Introuvable))?;
    noter(
        &etat,
        "depense.modifier",
        "depense",
        id,
        a.agence_id,
        moi.id,
        json!({
            "montant": d["montant"],
        }),
    )
    .await?;
    Ok(Json(ligne))
}

async fn supprimer(
    State(etat): State<Etat>,
    Agence(moi, a): Agence,
    Path(id): Path<String>,
) -> Result<StatusCode, ErreurApi> {
    a.exiger("encaissements")?;
    let id = crate::reservations::client::uuid_chemin(&id)?;
    let montant: Option<i32> = sqlx::query_scalar(
        "DELETE FROM depenses WHERE id = $1 AND agence_id = $2 RETURNING montant",
    )
    .bind(id)
    .bind(a.agence_id)
    .fetch_optional(&etat.db)
    .await?;
    let montant = montant.ok_or(ErreurApi::new(Code::Introuvable))?;
    noter(
        &etat,
        "depense.supprimer",
        "depense",
        id,
        a.agence_id,
        moi.id,
        json!({
            "montant": montant,
        }),
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

// ---- Caisse -----------------------------------------------------------------------------------

/// Entrées (paiements des locations), sorties (remboursements, dépenses, entretiens) et solde.
async fn caisse(
    State(etat): State<Etat>,
    Agence(_, a): Agence,
    Parametres(p): Parametres<PeriodeJours>,
) -> Result<Json<Value>, ErreurApi> {
    a.exiger("encaissements")?;
    let (debut, fin, _) = p.bornes();
    let paiements: Vec<(Uuid, String, DateTime<Utc>, i32, Option<String>, Uuid, String, String)> =
        sqlx::query_as(
            "SELECT p.id, p.type::text, p.created_at, p.montant, p.moyen::text, p.reservation_id,
                    r.code, v.marque || ' ' || v.modele
             FROM paiements p
             JOIN reservations r ON r.id = p.reservation_id
             JOIN vehicules v ON v.id = r.vehicule_id
             WHERE p.agence_id = $1 AND p.statut = 'reussi'
               AND p.created_at >= $2 AND p.created_at < $3",
        )
        .bind(a.agence_id)
        .bind(debut)
        .bind(fin)
        .fetch_all(&etat.db)
        .await?;
    let sorties = sorties(&etat, a.agence_id, &p).await?;

    let (mut entrees, mut total_sorties, mut cautions) = (0i64, 0i64, 0i64);
    let mut mouvements: Vec<Value> = Vec::new();
    for (id, type_, le, montant, moyen, reservation, code, vehicule) in paiements {
        let sens = sens_paiement(&type_);
        let m = i64::from(montant);
        match sens {
            "entree" => entrees += m,
            "sortie" => total_sorties += m,
            _ => cautions += if type_ == "caution" { m } else { -m },
        }
        mouvements.push(json!({
            "id": id, "origine": "paiement", "sens": sens, "type": type_, "le": iso(&le),
            "jourSeul": false, "montant": montant, "moyen": moyen, "reservationId": reservation,
            "code": code, "vehicule": vehicule,
        }));
    }
    for d in &sorties {
        total_sorties += d["montant"].as_i64().unwrap_or(0);
        let jour: NaiveDate = d["date"].as_str().and_then(|j| j.parse().ok()).unwrap_or_default();
        mouvements.push(json!({
            "id": d["id"], "origine": d["origine"], "sens": "sortie", "type": d["categorie"],
            "le": iso(&minuit_alger(jour)), "jourSeul": true, "montant": d["montant"],
            "moyen": d["moyen"], "reservationId": null, "code": null, "vehicule": d["vehicule"],
            "libelle": d["libelle"],
        }));
    }
    let le = |m: &Value| m["le"].as_str().unwrap_or("").to_string();
    mouvements.sort_by_key(|m| std::cmp::Reverse(le(m)));

    // Répartition par moyen de paiement (espèces = argent présent au comptoir).
    let mut par_moyen: Vec<(String, i64, i64)> = Vec::new();
    for m in &mouvements {
        if m["sens"] == "caution" {
            continue;
        }
        let cle = m["moyen"].as_str().unwrap_or("non_precise").to_string();
        let i = match par_moyen.iter().position(|x| x.0 == cle) {
            Some(i) => i,
            None => {
                par_moyen.push((cle, 0, 0));
                par_moyen.len() - 1
            }
        };
        let montant = m["montant"].as_i64().unwrap_or(0);
        if m["sens"] == "entree" {
            par_moyen[i].1 += montant;
        } else {
            par_moyen[i].2 += montant;
        }
    }
    mouvements.truncate(500);
    Ok(Json(json!({
        "entrees": entrees,
        "sorties": total_sorties,
        "solde": entrees - total_sorties,
        "cautionsDetenues": cautions,
        "parMoyen": par_moyen.into_iter().map(|(moyen, e, s)| json!({
            "moyen": moyen, "entrees": e, "sorties": s, "solde": e - s,
        })).collect::<Vec<_>>(),
        "mouvements": mouvements,
    })))
}

// ---- Statistiques par véhicule ----------------------------------------------------------------

/// Arrondi de JavaScript (`Math.round`) : les demis vont vers +∞.
fn arrondi(x: f64) -> f64 {
    (x + 0.5).floor()
}

/// Véhicules les plus rentables et les plus loués sur la période.
async fn statistiques(
    State(etat): State<Etat>,
    Agence(_, a): Agence,
    Parametres(p): Parametres<PeriodeJours>,
) -> Result<Json<Value>, ErreurApi> {
    a.exiger("encaissements")?;
    let (debut, fin, jours) = p.bornes();
    let lignes: Vec<(Uuid, String, String, i32, f64, i32, i32)> = sqlx::query_as(
        "SELECT v.id, v.marque || ' ' || v.modele, v.immatriculation,
                coalesce(r.locations, 0)::int, coalesce(r.jours, 0)::float8,
                coalesce(r.revenus, 0)::int,
                (coalesce(dp.total, 0) + coalesce(en.total, 0))::int
         FROM vehicules v
         LEFT JOIN LATERAL (
           SELECT count(*) FILTER (WHERE x.debut >= $2 AND x.debut < $3) AS locations,
                  sum(extract(epoch FROM least(coalesce(x.retour_le, x.fin), $3)
                                        - greatest(x.debut, $2)) / 86400) AS jours,
                  sum(x.prix_total + coalesce((x.frais_retour->>'total')::int, 0))
                    FILTER (WHERE x.debut >= $2 AND x.debut < $3) AS revenus
           FROM reservations x
           WHERE x.vehicule_id = v.id AND x.origine <> 'blocage'
             AND x.statut IN ('confirmee', 'en_cours', 'terminee', 'litige')
             AND x.debut < $3 AND coalesce(x.retour_le, x.fin) > $2
         ) r ON true
         LEFT JOIN LATERAL (
           SELECT sum(montant) AS total FROM depenses
           WHERE vehicule_id = v.id AND date BETWEEN $4 AND $5
         ) dp ON true
         LEFT JOIN LATERAL (
           SELECT sum(cout) AS total FROM entretiens
           WHERE vehicule_id = v.id AND date BETWEEN $4 AND $5
         ) en ON true
         WHERE v.agence_id = $1",
    )
    .bind(a.agence_id)
    .bind(debut)
    .bind(fin)
    .bind(p.du)
    .bind(p.au)
    .fetch_all(&etat.db)
    .await?;
    let vehicules: Vec<(Value, i64, f64, i64, i64)> = lignes
        .into_iter()
        .map(|(id, nom, immatriculation, locations, jours_loues, revenus, couts)| {
            let jl = jours_loues.max(0.0);
            let marge = i64::from(revenus) - i64::from(couts);
            let taux =
                if jours > 0 { (arrondi(jl / jours as f64 * 100.0)).min(100.0) } else { 0.0 };
            let jl_arrondi = arrondi(jl * 10.0) / 10.0;
            let v = json!({
                "vehiculeId": id, "locations": locations, "joursLoues": jl_arrondi,
                "revenus": revenus, "couts": couts, "marge": marge, "tauxOccupation": taux,
                "nom": nom, "immatriculation": immatriculation,
            });
            (v, i64::from(locations), jl_arrondi, i64::from(revenus), marge)
        })
        .collect();
    let mut rentables: Vec<&(Value, i64, f64, i64, i64)> = vehicules.iter().collect();
    rentables.sort_by(|x, y| y.4.cmp(&x.4).then(y.3.cmp(&x.3)));
    let mut loues: Vec<&(Value, i64, f64, i64, i64)> = vehicules.iter().collect();
    loues.sort_by(|x, y| y.1.cmp(&x.1).then(y.2.total_cmp(&x.2)));
    let somme = |f: fn(&(Value, i64, f64, i64, i64)) -> i64| vehicules.iter().map(f).sum::<i64>();
    Ok(Json(json!({
        "jours": jours,
        "totaux": {
            "locations": somme(|v| v.1),
            "revenus": somme(|v| v.3),
            "couts": somme(|v| v.3 - v.4),
            "marge": somme(|v| v.4),
        },
        "plusRentables": rentables.into_iter().map(|v| v.0.clone()).collect::<Vec<_>>(),
        "plusLoues": loues.into_iter().map(|v| v.0.clone()).collect::<Vec<_>>(),
    })))
}

#[cfg(test)]
mod tests {
    #[test]
    fn sens() {
        assert_eq!(super::sens_paiement("acompte"), "entree");
        assert_eq!(super::sens_paiement("remboursement"), "sortie");
        assert_eq!(super::sens_paiement("restitution_caution"), "caution");
    }
}
