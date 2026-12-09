//! Règles métier pures de durée et de prix (3.3, 4.8, règle 6.3.6), portées depuis
//! `packages/shared/src/regles.ts` avec les mêmes tests : mêmes montants au dinar près.
//! Tous les montants sont des entiers en DZD.

use chrono::{DateTime, FixedOffset, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;

use crate::erreurs::{Code, ErreurApi};

/// Statuts qui bloquent le véhicule (même liste que la contrainte SQL `pas_de_chevauchement`).
pub const STATUTS_BLOQUANTS_SQL: &str =
    "('en_attente_paiement','en_attente_agence','confirmee','en_cours')";

/// Options qu'un client peut réserver (`OPTIONS_RESERVABLES`).
pub const OPTIONS_RESERVABLES: &[&str] =
    &["siegeBebe", "gps", "conducteurAdditionnel", "avecChauffeur"];

/// Tolérance de retour avant de compter un jour de plus (décision D19).
pub const TOLERANCE_RETOUR_MINUTES: i64 = 59;

/// L'Algérie est en UTC+1 toute l'année (pas d'heure d'été depuis 1981).
pub fn fuseau_alger() -> FixedOffset {
    FixedOffset::east_opt(3600).unwrap()
}

/// Date calendaire à Alger.
pub fn date_alger(d: DateTime<Utc>) -> NaiveDate {
    d.with_timezone(&fuseau_alger()).date_naive()
}

/// Nombre de jours facturés : tranches de 24 h entamées, au-delà d'une tolérance de 59 min.
/// `None` si la fin n'est pas après le début.
pub fn jours_factures(debut: DateTime<Utc>, fin: DateTime<Utc>) -> Option<i64> {
    let duree = (fin - debut).num_milliseconds();
    if duree <= 0 {
        return None;
    }
    let jour = 86_400_000;
    let utile = duree - TOLERANCE_RETOUR_MINUTES * 60_000;
    // Math.ceil d'un nombre éventuellement négatif, puis au moins 1 jour.
    let jours = if utile <= 0 { 0 } else { (utile + jour - 1) / jour };
    Some(jours.max(1))
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Palier {
    pub a_partir_de_jours: i64,
    pub prix_jour: i64,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Supplement {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub par_jour: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub forfait: Option<f64>,
}

/// Tarif tel qu'utilisé pour le calcul (`TarifPourCalcul`).
#[derive(Clone, Debug)]
pub struct Tarif {
    pub id: String,
    /// Tarif propre au véhicule (prioritaire) ou à sa catégorie.
    pub vehicule_id: Option<String>,
    pub categorie_id: Option<String>,
    pub prix_jour: i64,
    pub paliers: Vec<Palier>,
    /// Gardé tel quel (JSON) pour être renvoyé à l'identique par la fiche véhicule.
    pub supplements: Value,
    pub saison_debut: Option<NaiveDate>,
    pub saison_fin: Option<NaiveDate>,
    pub caution: i64,
    pub actif: bool,
}

impl Tarif {
    fn supplement(&self, code: &str) -> Option<Supplement> {
        let s = self.supplements.get(code)?;
        serde_json::from_value(s.clone()).ok()
    }

    fn de_saison(&self) -> bool {
        self.saison_debut.is_some() && self.saison_fin.is_some()
    }
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct MontantOption {
    pub code: String,
    pub montant: i64,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DetailPrix {
    pub jours: i64,
    pub prix_jour_applique: i64,
    pub sous_total_location: i64,
    pub options: Vec<MontantOption>,
    pub frais_livraison: i64,
    pub remise: i64,
    pub total: i64,
    pub caution: i64,
    pub tarif_id: String,
}

/// Choisit le tarif applicable : tarif du véhicule avant celui de la catégorie, tarif de saison
/// (date de départ à Alger comprise dans la saison) avant le tarif de base.
pub fn choisir_tarif(tarifs: &[Tarif], debut: DateTime<Utc>) -> Result<&Tarif, ErreurApi> {
    let jour = date_alger(debut);
    let score =
        |t: &Tarif| (if t.vehicule_id.is_some() { 2 } else { 0 }) + i32::from(t.de_saison());
    let mut candidats: Vec<&Tarif> = tarifs
        .iter()
        .filter(|t| t.actif)
        .filter(|t| match (t.saison_debut, t.saison_fin) {
            (Some(d), Some(f)) => d <= jour && jour <= f,
            _ => true,
        })
        .collect();
    // Tri stable, comme Array.prototype.sort.
    candidats.sort_by_key(|t| std::cmp::Reverse(score(t)));
    candidats.first().copied().ok_or(ErreurApi::avec_details(Code::TarifIntrouvable, json!({})))
}

/// Prix par jour selon les paliers dégressifs (le palier le plus élevé atteint s'applique).
pub fn prix_jour_degressif(prix_jour: i64, paliers: &[Palier], jours: i64) -> i64 {
    paliers
        .iter()
        .filter(|p| p.a_partir_de_jours <= jours)
        .max_by_key(|p| p.a_partir_de_jours)
        .map_or(prix_jour, |p| p.prix_jour.min(prix_jour))
}

/// `Math.round` de JavaScript (les demis vont vers +∞).
fn arrondi_js(x: f64) -> i64 {
    (x + 0.5).floor() as i64
}

/// Calcule le prix total détaillé d'une location.
pub fn calculer_prix(
    debut: DateTime<Utc>,
    fin: DateTime<Utc>,
    tarifs: &[Tarif],
    options: &[String],
    livraison: bool,
    remise: i64,
) -> Result<DetailPrix, ErreurApi> {
    let tarif = choisir_tarif(tarifs, debut)?;
    let jours = jours_factures(debut, fin).ok_or(ErreurApi::new(Code::DatesInvalides))?;
    let prix_jour_applique = prix_jour_degressif(tarif.prix_jour, &tarif.paliers, jours);
    let sous_total_location = prix_jour_applique * jours;

    let montant = |code: &str| -> Result<i64, ErreurApi> {
        let s = tarif.supplement(code).ok_or_else(|| {
            ErreurApi::avec_details(Code::OptionIndisponible, json!({ "option": code }))
        })?;
        Ok(arrondi_js(s.par_jour.unwrap_or(0.0) * jours as f64 + s.forfait.unwrap_or(0.0)))
    };
    // Options sans doublon, dans l'ordre de la demande.
    let mut vues: Vec<&str> = Vec::new();
    let mut lignes = Vec::new();
    for code in options {
        if !vues.contains(&code.as_str()) {
            vues.push(code);
            lignes.push(MontantOption { code: code.clone(), montant: montant(code)? });
        }
    }
    let frais_livraison = if livraison { montant("livraison")? } else { 0 };
    let brut =
        sous_total_location + lignes.iter().map(|o| o.montant).sum::<i64>() + frais_livraison;
    let remise = remise.max(0).min(brut);

    Ok(DetailPrix {
        jours,
        prix_jour_applique,
        sous_total_location,
        options: lignes,
        frais_livraison,
        remise,
        total: brut - remise,
        caution: tarif.caution,
        tarif_id: tarif.id.clone(),
    })
}

/// Tarif de base affiché (sans saison), celui du véhicule avant celui de la catégorie.
pub fn tarif_de_base(tarifs: &[Tarif]) -> Option<&Tarif> {
    let mut base: Vec<&Tarif> = tarifs.iter().filter(|t| t.saison_debut.is_none()).collect();
    base.sort_by_key(|t| std::cmp::Reverse(t.vehicule_id.is_some()));
    base.first().copied()
}

#[derive(sqlx::FromRow)]
struct LigneTarif {
    id: uuid::Uuid,
    agence_id: uuid::Uuid,
    vehicule_id: Option<uuid::Uuid>,
    categorie_id: Option<uuid::Uuid>,
    prix_jour: i32,
    paliers: Value,
    supplements: Value,
    saison_debut: Option<NaiveDate>,
    saison_fin: Option<NaiveDate>,
    caution: i32,
    actif: bool,
}

/// Un véhicule pour lequel on cherche les tarifs (identifiant, agence, catégorie).
#[derive(Clone, Copy, Debug)]
pub struct VehiculeTarife {
    pub id: uuid::Uuid,
    pub agence_id: uuid::Uuid,
    pub categorie_id: uuid::Uuid,
}

/// Tarifs actifs de chaque véhicule (ceux du véhicule et ceux de sa catégorie, dans son agence).
pub async fn tarifs_par_vehicule(
    db: &sqlx::PgPool,
    vehicules: &[VehiculeTarife],
) -> Result<HashMap<uuid::Uuid, Vec<Tarif>>, ErreurApi> {
    if vehicules.is_empty() {
        return Ok(HashMap::new());
    }
    let ids: Vec<uuid::Uuid> = vehicules.iter().map(|v| v.id).collect();
    let agences: Vec<uuid::Uuid> = vehicules.iter().map(|v| v.agence_id).collect();
    let categories: Vec<uuid::Uuid> = vehicules.iter().map(|v| v.categorie_id).collect();
    let tous: Vec<LigneTarif> = sqlx::query_as(
        "SELECT id, agence_id, vehicule_id, categorie_id, prix_jour, paliers, supplements,
                saison_debut, saison_fin, caution, actif
         FROM tarifs
         WHERE actif AND agence_id = ANY($1)
           AND (vehicule_id = ANY($2) OR categorie_id = ANY($3))",
    )
    .bind(&agences)
    .bind(&ids)
    .bind(&categories)
    .fetch_all(db)
    .await?;
    Ok(vehicules
        .iter()
        .map(|v| {
            let liste = tous
                .iter()
                .filter(|t| {
                    t.agence_id == v.agence_id
                        && (t.vehicule_id == Some(v.id) || t.categorie_id == Some(v.categorie_id))
                })
                .map(|t| Tarif {
                    id: t.id.to_string(),
                    vehicule_id: t.vehicule_id.map(|x| x.to_string()),
                    categorie_id: t.categorie_id.map(|x| x.to_string()),
                    prix_jour: t.prix_jour.into(),
                    paliers: serde_json::from_value(t.paliers.clone()).unwrap_or_default(),
                    supplements: t.supplements.clone(),
                    saison_debut: t.saison_debut,
                    saison_fin: t.saison_fin,
                    caution: t.caution.into(),
                    actif: t.actif,
                })
                .collect();
            (v.id, liste)
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Heure locale d'Alger « AAAA-MM-JJTHH:MM » → instant (comme `depuisHeureAlger`).
    fn a(local: &str) -> DateTime<Utc> {
        DateTime::parse_from_str(&format!("{local}:00+01:00"), "%Y-%m-%dT%H:%M:%S%:z")
            .unwrap()
            .to_utc()
    }

    fn tarif_base() -> Tarif {
        Tarif {
            id: "t-base".into(),
            vehicule_id: Some("v1".into()),
            categorie_id: None,
            prix_jour: 5000,
            paliers: vec![
                Palier { a_partir_de_jours: 7, prix_jour: 4500 },
                Palier { a_partir_de_jours: 30, prix_jour: 3800 },
            ],
            supplements: json!({
                "siegeBebe": { "parJour": 500 },
                "conducteurAdditionnel": { "forfait": 1500 },
                "livraison": { "forfait": 2000 },
            }),
            saison_debut: None,
            saison_fin: None,
            caution: 40000,
            actif: true,
        }
    }

    #[test]
    fn duree_facturee() {
        for (debut, fin, jours) in [
            ("2026-07-01T10:00", "2026-07-01T12:00", 1),
            ("2026-07-01T10:00", "2026-07-02T10:00", 1),
            ("2026-07-01T10:00", "2026-07-02T10:59", 1),
            ("2026-07-01T10:00", "2026-07-02T11:00", 2),
            ("2026-07-01T10:00", "2026-07-08T10:00", 7),
        ] {
            assert_eq!(jours_factures(a(debut), a(fin)), Some(jours), "{debut} → {fin}");
        }
        assert_eq!(jours_factures(a("2026-07-02T10:00"), a("2026-07-01T10:00")), None);
    }

    #[test]
    fn prix_simple() {
        let p = calculer_prix(
            a("2026-07-01T10:00"),
            a("2026-07-04T10:00"),
            &[tarif_base()],
            &[],
            false,
            0,
        )
        .unwrap();
        assert_eq!(
            (p.jours, p.prix_jour_applique, p.sous_total_location, p.total, p.caution),
            (3, 5000, 15000, 15000, 40000)
        );
        assert_eq!(p.tarif_id, "t-base");
    }

    #[test]
    fn paliers_degressifs() {
        let t = tarif_base();
        assert_eq!(prix_jour_degressif(t.prix_jour, &t.paliers, 6), 5000);
        assert_eq!(prix_jour_degressif(t.prix_jour, &t.paliers, 7), 4500);
        assert_eq!(prix_jour_degressif(t.prix_jour, &t.paliers, 45), 3800);
        // Un palier plus cher que le prix de base est ignoré.
        let cher = [Palier { a_partir_de_jours: 7, prix_jour: 4200 }];
        assert_eq!(prix_jour_degressif(4000, &cher, 10), 4000);
    }

    #[test]
    fn options_forfaits_livraison_et_remise() {
        let options: Vec<String> =
            ["siegeBebe", "conducteurAdditionnel", "siegeBebe"].map(String::from).to_vec();
        let p = calculer_prix(
            a("2026-07-01T10:00"),
            a("2026-07-08T10:00"),
            &[tarif_base()],
            &options,
            true,
            1000,
        )
        .unwrap();
        assert_eq!(p.jours, 7);
        assert_eq!(p.sous_total_location, 31500);
        assert_eq!(
            p.options,
            vec![
                MontantOption { code: "siegeBebe".into(), montant: 3500 },
                MontantOption { code: "conducteurAdditionnel".into(), montant: 1500 },
            ]
        );
        assert_eq!((p.frais_livraison, p.remise), (2000, 1000));
        assert_eq!(p.total, 31500 + 3500 + 1500 + 2000 - 1000);
        // La remise ne dépasse jamais le total, et n'est jamais négative.
        let p = calculer_prix(
            a("2026-07-01T10:00"),
            a("2026-07-02T10:00"),
            &[tarif_base()],
            &[],
            false,
            99_999,
        )
        .unwrap();
        assert_eq!((p.remise, p.total), (5000, 0));
        let p = calculer_prix(
            a("2026-07-01T10:00"),
            a("2026-07-02T10:00"),
            &[tarif_base()],
            &[],
            false,
            -5,
        )
        .unwrap();
        assert_eq!(p.remise, 0);
    }

    #[test]
    fn option_non_proposee() {
        let e = calculer_prix(
            a("2026-07-01T10:00"),
            a("2026-07-02T10:00"),
            &[tarif_base()],
            &["gps".into()],
            false,
            0,
        )
        .unwrap_err();
        assert_eq!(e.code, Code::OptionIndisponible);
        assert_eq!(e.details, Some(json!({ "option": "gps" })));
    }

    #[test]
    fn choix_du_tarif() {
        let base = tarif_base();
        let categorie = Tarif {
            id: "t-cat".into(),
            vehicule_id: None,
            categorie_id: Some("c1".into()),
            prix_jour: 4000,
            ..tarif_base()
        };
        let ete = Tarif {
            id: "t-ete".into(),
            prix_jour: 7000,
            saison_debut: NaiveDate::from_ymd_opt(2026, 6, 15),
            saison_fin: NaiveDate::from_ymd_opt(2026, 9, 15),
            ..tarif_base()
        };
        let inactif = Tarif { id: "t-off".into(), prix_jour: 1, actif: false, ..tarif_base() };
        let id = |l: &[Tarif], quand: &str| choisir_tarif(l, a(quand)).unwrap().id.clone();
        assert_eq!(id(&[categorie.clone(), base.clone()], "2026-01-10T10:00"), "t-base");
        assert_eq!(
            id(&[categorie.clone(), base.clone(), ete.clone()], "2026-07-01T10:00"),
            "t-ete"
        );
        assert_eq!(
            id(&[categorie.clone(), base.clone(), ete.clone()], "2026-09-16T10:00"),
            "t-base"
        );
        assert_eq!(id(&[categorie.clone(), inactif], "2026-07-01T10:00"), "t-cat");
        // La saison est jugée sur la date à Alger (00:30 à Alger le 15 juin = 23:30 UTC le 14).
        assert_eq!(id(&[base.clone(), ete], "2026-06-15T00:30"), "t-ete");
        let e = choisir_tarif(&[], a("2026-07-01T10:00")).unwrap_err();
        assert_eq!(e.code, Code::TarifIntrouvable);
        assert_eq!(tarif_de_base(&[categorie, base]).unwrap().id, "t-base");
    }
}
