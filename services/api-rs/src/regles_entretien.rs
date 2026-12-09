//! Entretien et échéances administratives (section 4.10), portés depuis
//! `packages/shared/src/entretien.ts` : prochaine échéance, rappels, rentabilité.

use chrono::{Datelike, NaiveDate};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::HashMap;

pub const TYPES_ENTRETIEN: &[&str] = &[
    "vidange",
    "assurance",
    "controle_technique",
    "vignette",
    "pneus",
    "freins",
    "revision",
    "reparation",
    "autre",
];

/// Intervalles proposés par défaut (décision D37) : (mois, km).
fn intervalle(type_: &str) -> (Option<u32>, Option<i64>) {
    match type_ {
        "vidange" => (Some(12), Some(10_000)),
        "assurance" | "controle_technique" | "vignette" => (Some(12), None),
        "pneus" => (Some(48), Some(40_000)),
        "freins" => (None, Some(30_000)),
        "revision" => (Some(12), Some(15_000)),
        _ => (None, None),
    }
}

/// Seuils d'alerte « bientôt ».
const SEUIL_JOURS: i64 = 15;
const SEUIL_KM: i64 = 1_000;

/// Ajoute des mois à une date (fin de mois gérée : 31 janvier + 1 mois = 28/29 février).
pub fn ajouter_mois(date: NaiveDate, mois: u32) -> NaiveDate {
    let total = date.year() * 12 + date.month0() as i32 + mois as i32;
    let (annee, mois0) = (total.div_euclid(12), total.rem_euclid(12) as u32);
    let premier = NaiveDate::from_ymd_opt(annee, mois0 + 1, 1).unwrap();
    let suivant = if mois0 == 11 {
        NaiveDate::from_ymd_opt(annee + 1, 1, 1).unwrap()
    } else {
        NaiveDate::from_ymd_opt(annee, mois0 + 2, 1).unwrap()
    };
    let dernier = (suivant - premier).num_days() as u32;
    NaiveDate::from_ymd_opt(annee, mois0 + 1, date.day().min(dernier)).unwrap()
}

/// Prochaine échéance proposée après une intervention : (date, km).
pub fn prochaine_echeance(
    type_: &str,
    date: NaiveDate,
    kilometrage: Option<i64>,
) -> (Option<NaiveDate>, Option<i64>) {
    let (mois, km) = intervalle(type_);
    (mois.map(|m| ajouter_mois(date, m)), km.zip(kilometrage).map(|(i, k)| k + i))
}

/// Dernière intervention d'un type sur un véhicule.
pub struct EntretienPourRappel {
    pub vehicule_id: String,
    pub type_: String,
    pub date: NaiveDate,
    pub echeance_date: Option<NaiveDate>,
    pub echeance_km: Option<i64>,
}

#[derive(Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Rappel {
    pub vehicule_id: String,
    #[serde(rename = "type")]
    pub type_: String,
    pub derniere_fois: NaiveDate,
    pub echeance_date: Option<NaiveDate>,
    pub echeance_km: Option<i64>,
    pub niveau: &'static str,
    pub jours_restants: Option<i64>,
    pub km_restants: Option<i64>,
}

/// Rappels de la flotte : la dernière intervention de chaque type compte, du plus urgent au
/// moins urgent.
pub fn calculer_rappels(
    entretiens: Vec<EntretienPourRappel>,
    kilometrages: &HashMap<String, i64>,
    aujourdhui: NaiveDate,
) -> Vec<Rappel> {
    let mut derniers: Vec<EntretienPourRappel> = Vec::new();
    let mut index: HashMap<(String, String), usize> = HashMap::new();
    for e in entretiens {
        if !kilometrages.contains_key(&e.vehicule_id) {
            continue;
        }
        let cle = (e.vehicule_id.clone(), e.type_.clone());
        match index.get(&cle) {
            Some(&i) if e.date > derniers[i].date => derniers[i] = e,
            Some(_) => {}
            None => {
                index.insert(cle, derniers.len());
                derniers.push(e);
            }
        }
    }
    let mut rappels: Vec<Rappel> = derniers
        .into_iter()
        .filter(|e| e.echeance_date.is_some() || e.echeance_km.is_some())
        .map(|e| {
            let jours = e.echeance_date.map(|d| (d - aujourdhui).num_days());
            let km = e.echeance_km.map(|k| k - kilometrages[&e.vehicule_id]);
            let en_retard = jours.is_some_and(|j| j < 0) || km.is_some_and(|k| k < 0);
            let bientot =
                jours.is_some_and(|j| j <= SEUIL_JOURS) || km.is_some_and(|k| k <= SEUIL_KM);
            Rappel {
                vehicule_id: e.vehicule_id,
                type_: e.type_,
                derniere_fois: e.date,
                echeance_date: e.echeance_date,
                echeance_km: e.echeance_km,
                niveau: if en_retard {
                    "en_retard"
                } else if bientot {
                    "bientot"
                } else {
                    "ok"
                },
                jours_restants: jours,
                km_restants: km,
            }
        })
        .collect();
    let ordre = |n: &str| match n {
        "en_retard" => 0,
        "bientot" => 1,
        _ => 2,
    };
    rappels.sort_by_key(|r| {
        (ordre(r.niveau), r.jours_restants.unwrap_or(i64::MAX), r.km_restants.unwrap_or(i64::MAX))
    });
    rappels
}

/// Rentabilité : revenus des locations moins coûts d'entretien, taux de marge à 0,1 près.
pub fn rentabilite(revenus: i64, couts: i64) -> Value {
    let marge = revenus - couts;
    let taux =
        (revenus > 0).then(|| ((marge as f64 / revenus as f64) * 1000.0 + 0.5).floor() / 10.0);
    json!({ "revenus": revenus, "couts": couts, "marge": marge, "tauxMarge": taux })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(v: &str) -> NaiveDate {
        v.parse().unwrap()
    }

    #[test]
    fn mois_et_echeances() {
        assert_eq!(ajouter_mois(d("2026-01-31"), 1), d("2026-02-28"));
        assert_eq!(ajouter_mois(d("2028-01-31"), 1), d("2028-02-29"));
        assert_eq!(ajouter_mois(d("2026-11-15"), 12), d("2027-11-15"));
        assert_eq!(
            prochaine_echeance("vidange", d("2026-03-01"), Some(50_000)),
            (Some(d("2027-03-01")), Some(60_000))
        );
        assert_eq!(prochaine_echeance("freins", d("2026-03-01"), None), (None, None));
        assert_eq!(prochaine_echeance("reparation", d("2026-03-01"), Some(1)), (None, None));
    }

    #[test]
    fn rappels_tries_par_urgence() {
        let km = HashMap::from([("v1".to_string(), 49_500), ("v2".to_string(), 10_000)]);
        let e = |v: &str, t: &str, date: &str, ed: Option<&str>, ekm: Option<i64>| {
            EntretienPourRappel {
                vehicule_id: v.into(),
                type_: t.into(),
                date: d(date),
                echeance_date: ed.map(d),
                echeance_km: ekm,
            }
        };
        let r = calculer_rappels(
            vec![
                e("v1", "vidange", "2025-01-01", Some("2026-01-01"), Some(50_000)),
                e("v1", "vidange", "2024-01-01", Some("2025-01-01"), None),
                e("v2", "assurance", "2026-01-01", Some("2027-01-01"), None),
                e("v2", "reparation", "2026-01-01", None, None),
                e("inconnu", "vidange", "2026-01-01", Some("2020-01-01"), None),
            ],
            &km,
            d("2026-06-01"),
        );
        assert_eq!(r.len(), 2);
        assert_eq!(
            (r[0].niveau, r[0].jours_restants, r[0].km_restants),
            ("en_retard", Some(-151), Some(500))
        );
        assert_eq!(r[0].derniere_fois, d("2025-01-01"));
        assert_eq!(r[1].niveau, "ok");
    }

    #[test]
    fn marge() {
        assert_eq!(rentabilite(10_000, 2_500)["tauxMarge"], json!(75.0));
        assert_eq!(rentabilite(0, 100)["tauxMarge"], Value::Null);
    }
}
