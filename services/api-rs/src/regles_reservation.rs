//! Règles métier pures des réservations (section 6), portées depuis `packages/shared` avec les
//! mêmes tests : statuts et transitions (6.2), expiration (6.3.3), remboursement (6.3.4, 6.3.5),
//! conditions conducteur (6.3.7), frais au retour (4.6) et code de réservation.

use chrono::{DateTime, Datelike, Duration, NaiveDate, Utc};
use rand::Rng;
use serde::Serialize;

use crate::regles::{date_alger, jours_factures};

/// Statuts qui bloquent le véhicule (contrainte SQL `pas_de_chevauchement`).
pub const STATUTS_BLOQUANTS: &[&str] =
    &["en_attente_paiement", "en_attente_agence", "confirmee", "en_cours"];

/// Tous les statuts d'une réservation (`STATUTS_RESERVATION`).
pub const STATUTS_RESERVATION: &[&str] = &[
    "en_attente_paiement",
    "en_attente_agence",
    "confirmee",
    "en_cours",
    "terminee",
    "refusee",
    "expiree",
    "annulee_client",
    "annulee_agence",
    "non_presentation",
    "litige",
];

/// Transitions autorisées (tableau 6.2).
pub fn transitions(depuis: &str) -> &'static [&'static str] {
    match depuis {
        "en_attente_paiement" => &["en_attente_agence", "confirmee", "expiree", "annulee_client"],
        "en_attente_agence" => &["confirmee", "refusee", "expiree", "annulee_client"],
        "confirmee" => &["en_cours", "annulee_client", "annulee_agence", "non_presentation"],
        "en_cours" => &["terminee"],
        "terminee" => &["litige"],
        _ => &[],
    }
}

/// Statuts depuis lesquels on peut passer à `vers`.
pub fn statuts_vers(vers: &str) -> Vec<&'static str> {
    STATUTS_RESERVATION.iter().copied().filter(|s| transitions(s).contains(&vers)).collect()
}

/// Statut initial selon l'origine (6.2 et décision D3 : paiement sur place en Phase 1).
pub fn statut_initial(
    origine: &str,
    paiement_en_ligne: bool,
    confirmation_instantanee: bool,
    depart_immediat: bool,
) -> &'static str {
    if origine == "blocage" {
        "confirmee"
    } else if origine != "plateforme" {
        if depart_immediat { "en_cours" } else { "confirmee" }
    } else if paiement_en_ligne {
        "en_attente_paiement"
    } else if confirmation_instantanee {
        "confirmee"
    } else {
        "en_attente_agence"
    }
}

/// Délais de paiement (15 min) et de confirmation par l'agence (2 h).
pub const DELAI_PAIEMENT_MINUTES: i64 = 15;
pub const DELAI_CONFIRMATION_AGENCE_MINUTES: i64 = 120;

/// Échéance d'expiration d'un statut en attente (règle 6.3.3).
pub fn echeance_expiration(statut: &str, maintenant: DateTime<Utc>) -> Option<DateTime<Utc>> {
    match statut {
        "en_attente_paiement" => Some(maintenant + Duration::minutes(DELAI_PAIEMENT_MINUTES)),
        "en_attente_agence" => {
            Some(maintenant + Duration::minutes(DELAI_CONFIRMATION_AGENCE_MINUTES))
        }
        _ => None,
    }
}

/// Barèmes de remboursement (décision D20) : « au moins N heures avant le départ → X % ».
fn bareme(politique: &str) -> &'static [(f64, i64)] {
    match politique {
        "souple" => &[(24.0, 100), (0.0, 50)],
        "moderee" => &[(72.0, 100), (24.0, 50), (0.0, 0)],
        _ => &[(168.0, 100), (72.0, 50), (0.0, 0)],
    }
}

#[derive(Debug, Serialize, PartialEq)]
pub struct Remboursement {
    pub pourcentage: i64,
    pub montant: i64,
}

/// Montant remboursé : intégral si l'agence annule, sinon barème de la politique figée ; rien
/// après l'heure de départ.
pub fn calculer_remboursement(
    politique: &str,
    montant_paye: i64,
    debut: DateTime<Utc>,
    annule_le: DateTime<Utc>,
    par_agence: bool,
) -> Remboursement {
    if par_agence {
        return Remboursement { pourcentage: 100, montant: montant_paye };
    }
    let heures = (debut - annule_le).num_milliseconds() as f64 / 3_600_000.0;
    let pourcentage = if heures < 0.0 {
        0
    } else {
        bareme(politique).iter().find(|(h, _)| heures >= *h).map_or(0, |(_, p)| *p)
    };
    Remboursement { pourcentage, montant: (montant_paye * pourcentage).div_euclid(100) }
}

/// Pénalité de score d'une agence qui annule une réservation confirmée (6.3.5).
pub const PENALITE_ANNULATION_AGENCE: i32 = 5;

/// Années révolues entre deux dates calendaires.
pub fn annees_revolues(depuis: NaiveDate, jusqua: NaiveDate) -> i32 {
    let mut n = jusqua.year() - depuis.year();
    if (jusqua.month(), jusqua.day()) < (depuis.month(), depuis.day()) {
        n -= 1;
    }
    n
}

/// Âge, ancienneté et expiration du permis à la date de départ (6.3.7). Liste des problèmes.
pub fn verifier_conditions_conducteur(
    date_naissance: Option<NaiveDate>,
    permis: Option<(Option<NaiveDate>, Option<NaiveDate>)>,
    depart: DateTime<Utc>,
    fin: DateTime<Utc>,
    age_minimum: i32,
    anciennete_min_permis_annees: i32,
) -> Vec<&'static str> {
    let mut erreurs = Vec::new();
    match date_naissance {
        None => erreurs.push("DATE_NAISSANCE_MANQUANTE"),
        Some(n) if annees_revolues(n, date_alger(depart)) < age_minimum => {
            erreurs.push("AGE_INSUFFISANT")
        }
        _ => {}
    }
    match permis {
        Some((Some(delivrance), expiration)) => {
            if annees_revolues(delivrance, date_alger(depart)) < anciennete_min_permis_annees {
                erreurs.push("PERMIS_TROP_RECENT");
            }
            if expiration.is_some_and(|e| e < date_alger(fin)) {
                erreurs.push("PERMIS_EXPIRE");
            }
        }
        _ => erreurs.push("PERMIS_MANQUANT"),
    }
    erreurs
}

#[derive(Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct FraisRetour {
    pub km_parcourus: i64,
    pub km_inclus: Option<i64>,
    pub km_supplementaires: i64,
    pub montant_km: i64,
    pub huitiemes_manquants: i64,
    pub montant_carburant: i64,
    pub jours_retard: i64,
    pub montant_retard: i64,
    pub montant_dommages: i64,
    pub total: i64,
}

/// Paramètres de `calculer_frais_retour` (comparaison des états des lieux, 4.6).
pub struct ParametresRetour {
    /// (kilométrage, carburant en huitièmes) au départ et au retour.
    pub depart: (i64, i64),
    pub retour: (i64, i64),
    pub debut: DateTime<Utc>,
    pub fin_prevue: DateTime<Utc>,
    pub retour_reel: DateTime<Utc>,
    pub km_inclus_par_jour: Option<i64>,
    pub prix_jour_applique: i64,
    pub prix_km_supplementaire: i64,
    pub prix_huitieme_carburant: i64,
    pub montant_dommages: i64,
}

/// Frais au retour : km au-delà du forfait, carburant manquant, jours de retard, dommages.
pub fn calculer_frais_retour(p: &ParametresRetour) -> FraisRetour {
    let km_parcourus = (p.retour.0 - p.depart.0).max(0);
    let jours_prevus = jours_factures(p.debut, p.fin_prevue).unwrap_or(1);
    let jours_reels = if p.retour_reel > p.fin_prevue {
        jours_factures(p.debut, p.retour_reel).unwrap_or(jours_prevus)
    } else {
        jours_prevus
    };
    let jours_retard = (jours_reels - jours_prevus).max(0);
    let km_inclus = p.km_inclus_par_jour.map(|k| k * jours_reels);
    let km_supplementaires = km_inclus.map_or(0, |k| (km_parcourus - k).max(0));
    let huitiemes_manquants = (p.depart.1 - p.retour.1).max(0);
    let montant_km = km_supplementaires * p.prix_km_supplementaire;
    let montant_carburant = huitiemes_manquants * p.prix_huitieme_carburant;
    let montant_retard = jours_retard * p.prix_jour_applique;
    let montant_dommages = p.montant_dommages.max(0);
    FraisRetour {
        km_parcourus,
        km_inclus,
        km_supplementaires,
        montant_km,
        huitiemes_manquants,
        montant_carburant,
        jours_retard,
        montant_retard,
        montant_dommages,
        total: montant_km + montant_carburant + montant_retard + montant_dommages,
    }
}

/// Alphabet sans caractères ambigus (0/O, 1/I/L).
const ALPHABET: &[u8] = b"23456789ABCDEFGHJKMNPQRSTUVWXYZ";

/// Préfixe de code : 3 premières lettres du nom français de la wilaya (BÉJ → BEJ, ALG…).
const PREFIXES_WILAYAS: [&str; 58] = [
    "ADR", "CHL", "LAG", "OUM", "BAT", "BEJ", "BIS", "BEC", "BLI", "BOU", "TAM", "TEB", "TLE",
    "TIA", "TIZ", "ALG", "DJE", "JIJ", "SET", "SAI", "SKI", "SID", "ANN", "GUE", "CON", "MED",
    "MOS", "MSI", "MAS", "OUA", "ORA", "ELB", "ILL", "BOR", "BOU", "ELT", "TIN", "TIS", "ELO",
    "KHE", "SOU", "TIP", "MIL", "AIN", "NAA", "AIN", "GHA", "REL", "TIM", "BOR", "OUL", "BEN",
    "INS", "ING", "TOU", "DJA", "ELM", "ELM",
];

pub fn prefixe_wilaya(wilaya: i64) -> String {
    usize::try_from(wilaya - 1)
        .ok()
        .and_then(|i| PREFIXES_WILAYAS.get(i))
        .map_or_else(|| wilaya.to_string(), |p| (*p).to_string())
}

/// Code de réservation lisible, ex. « BEJ-7K3QX9 ».
pub fn generer_code(prefixe: &str, octets: [u8; 6]) -> String {
    let corps: String =
        octets.iter().map(|o| ALPHABET[*o as usize % ALPHABET.len()] as char).collect();
    format!("{prefixe}-{corps}")
}

pub fn code_aleatoire(wilaya: i64) -> String {
    generer_code(&prefixe_wilaya(wilaya), rand::thread_rng().r#gen())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(local: &str) -> DateTime<Utc> {
        DateTime::parse_from_str(&format!("{local}:00+01:00"), "%Y-%m-%dT%H:%M:%S%:z")
            .unwrap()
            .to_utc()
    }

    fn d(v: &str) -> NaiveDate {
        v.parse().unwrap()
    }

    #[test]
    fn statuts_et_transitions() {
        let bloquants: Vec<&str> =
            STATUTS_RESERVATION.iter().copied().filter(|s| STATUTS_BLOQUANTS.contains(s)).collect();
        assert_eq!(bloquants, STATUTS_BLOQUANTS);
        for (de, vers, attendu) in [
            ("en_attente_paiement", "en_attente_agence", true),
            ("en_attente_agence", "confirmee", true),
            ("en_attente_agence", "expiree", true),
            ("confirmee", "non_presentation", true),
            ("en_cours", "terminee", true),
            ("terminee", "litige", true),
            ("en_attente_agence", "en_cours", false),
            ("confirmee", "terminee", false),
            ("en_cours", "annulee_client", false),
            ("refusee", "confirmee", false),
        ] {
            assert_eq!(transitions(de).contains(&vers), attendu, "{de} → {vers}");
        }
        assert_eq!(statuts_vers("confirmee"), ["en_attente_paiement", "en_attente_agence"]);
    }

    #[test]
    fn statut_initial_selon_l_origine() {
        assert_eq!(statut_initial("plateforme", false, false, false), "en_attente_agence");
        assert_eq!(statut_initial("plateforme", false, true, false), "confirmee");
        assert_eq!(statut_initial("plateforme", true, false, false), "en_attente_paiement");
        assert_eq!(statut_initial("comptoir", false, false, false), "confirmee");
        assert_eq!(statut_initial("telephone", false, false, false), "confirmee");
        assert_eq!(statut_initial("comptoir", false, false, true), "en_cours");
        assert_eq!(statut_initial("blocage", false, false, false), "confirmee");
    }

    #[test]
    fn echeances() {
        let t = a("2026-07-01T10:00");
        assert_eq!(echeance_expiration("en_attente_paiement", t), Some(a("2026-07-01T10:15")));
        assert_eq!(echeance_expiration("en_attente_agence", t), Some(a("2026-07-01T12:00")));
        assert_eq!(echeance_expiration("confirmee", t), None);
    }

    #[test]
    fn remboursements() {
        let debut = a("2026-07-10T10:00");
        let cas = |politique: &str, heures: i64| {
            calculer_remboursement(politique, 10_000, debut, debut - Duration::hours(heures), false)
        };
        for (politique, heures, pourcentage) in [
            ("souple", 48, 100),
            ("souple", 24, 100),
            ("souple", 23, 50),
            ("souple", 0, 50),
            ("moderee", 72, 100),
            ("moderee", 71, 50),
            ("moderee", 24, 50),
            ("moderee", 23, 0),
            ("stricte", 168, 100),
            ("stricte", 100, 50),
            ("stricte", 72, 50),
            ("stricte", 71, 0),
        ] {
            assert_eq!(
                cas(politique, heures),
                Remboursement { pourcentage, montant: 10_000 * pourcentage / 100 },
                "{politique} {heures} h"
            );
        }
        assert_eq!(cas("souple", -1), Remboursement { pourcentage: 0, montant: 0 });
        assert_eq!(
            calculer_remboursement("stricte", 7_777, debut, debut, true),
            Remboursement { pourcentage: 100, montant: 7_777 }
        );
        assert_eq!(calculer_remboursement("souple", 3_333, debut, debut, false).montant, 1_666);
    }

    #[test]
    fn conditions_conducteur() {
        let v = |naissance: Option<&str>, permis: Option<(&str, Option<&str>)>| {
            verifier_conditions_conducteur(
                naissance.map(d),
                permis.map(|(dl, ex)| (Some(d(dl)), ex.map(d))),
                a("2026-07-01T10:00"),
                a("2026-07-05T10:00"),
                21,
                2,
            )
        };
        let permis = Some(("2015-01-01", Some("2030-01-01")));
        assert!(v(Some("1990-01-01"), permis).is_empty());
        assert!(v(Some("2005-07-01"), permis).is_empty(), "anniversaire le jour du départ");
        assert_eq!(v(Some("2005-07-02"), permis), ["AGE_INSUFFISANT"]);
        assert_eq!(v(Some("1990-01-01"), Some(("2025-01-01", None))), ["PERMIS_TROP_RECENT"]);
        assert_eq!(
            v(Some("1990-01-01"), Some(("2015-01-01", Some("2026-07-03")))),
            ["PERMIS_EXPIRE"]
        );
        assert_eq!(v(None, None), ["DATE_NAISSANCE_MANQUANTE", "PERMIS_MANQUANT"]);
    }

    fn retour(retour_reel: &str, dommages: i64) -> FraisRetour {
        calculer_frais_retour(&ParametresRetour {
            depart: (10_000, 8),
            retour: (10_600, 6),
            debut: a("2026-07-01T10:00"),
            fin_prevue: a("2026-07-03T10:00"),
            retour_reel: a(retour_reel),
            km_inclus_par_jour: Some(250),
            prix_jour_applique: 5000,
            prix_km_supplementaire: 20,
            prix_huitieme_carburant: 1000,
            montant_dommages: dommages,
        })
    }

    #[test]
    fn frais_au_retour() {
        assert_eq!(
            retour("2026-07-03T10:30", 0),
            FraisRetour {
                km_parcourus: 600,
                km_inclus: Some(500),
                km_supplementaires: 100,
                montant_km: 2000,
                huitiemes_manquants: 2,
                montant_carburant: 2000,
                jours_retard: 0,
                montant_retard: 0,
                montant_dommages: 0,
                total: 4000,
            }
        );
        let f = retour("2026-07-03T11:30", 3000);
        assert_eq!((f.jours_retard, f.montant_retard), (1, 5000));
        assert_eq!((f.km_inclus, f.km_supplementaires), (Some(750), 0));
        assert_eq!(f.total, 5000 + 2000 + 3000);
    }

    #[test]
    fn codes_de_reservation() {
        assert_eq!(generer_code("ALG", [0; 6]), "ALG-222222");
        assert_eq!(prefixe_wilaya(6), "BEJ");
        assert_eq!(prefixe_wilaya(16), "ALG");
        let code = code_aleatoire(6);
        assert!(regex::Regex::new("^BEJ-[2-9A-HJKMNP-Z]{6}$").unwrap().is_match(&code), "{code}");
    }
}
