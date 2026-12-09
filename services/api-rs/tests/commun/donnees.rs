//! Données de test créées directement en base : agence validée (ou non), point de retrait,
//! véhicules avec tarif, blocage d'un créneau.

use super::Contexte;
use chrono::{DateTime, Duration, Utc};
use uuid::Uuid;

pub struct Agence {
    pub id: Uuid,
    pub slug: String,
    pub point: Uuid,
    pub categorie: Uuid,
}

pub fn aleatoire() -> String {
    Uuid::new_v4().simple().to_string()
}

/// Instant à N jours, 10:00 à Alger, au format ISO (comme `periode()` des tests NestJS).
pub fn jour(n: i64, heure: u32) -> DateTime<Utc> {
    let d = (Utc::now() + Duration::days(n)).date_naive();
    d.and_hms_opt(heure - 1, 0, 0).unwrap().and_utc()
}

pub fn iso(d: DateTime<Utc>) -> String {
    d.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

pub fn q(v: &str) -> String {
    form_urlencoded::byte_serialize(v.as_bytes()).collect()
}

impl Contexte {
    pub async fn agence(&self, statut: &str) -> Agence {
        let categorie: Uuid = sqlx::query_scalar(
            "INSERT INTO categories_vehicule (code, libelles, ordre)
             VALUES ('citadine', '{\"fr\":\"Citadine\",\"ar\":\"سيارة مدينة\",\"kab\":\"Citadine\"}', 1)
             ON CONFLICT (code) DO UPDATE SET code = EXCLUDED.code RETURNING id",
        )
        .fetch_one(&self.db)
        .await
        .unwrap();
        let slug = format!("agence-{}", &aleatoire()[..10]);
        let nif: String = aleatoire()
            .bytes()
            .filter(u8::is_ascii_digit)
            .chain(*b"000000000000000")
            .take(15)
            .map(char::from)
            .collect();
        let id: Uuid = sqlx::query_scalar(
            "INSERT INTO agences (raison_sociale, nif, registre_commerce, wilaya, adresse, telephone,
                                  statut, slug)
             VALUES ('Yemma Gouraya Location', $1, 'RC-06/00-1', 6, 'Rue de la Liberté',
                     '+213550000000', $2::statut_agence, $3) RETURNING id",
        )
        .bind(format!("1{}", &nif[1..]))
        .bind(statut)
        .bind(&slug)
        .fetch_one(&self.db)
        .await
        .unwrap();
        let point: Uuid = sqlx::query_scalar(
            "INSERT INTO points_retrait (agence_id, nom, adresse, wilaya, commune, position)
             VALUES ($1, 'Agence centre', 'Rue de la Liberté', 6, 'Béjaïa',
                     ST_GeogFromText('SRID=4326;POINT(5.0843 36.7509)')) RETURNING id",
        )
        .bind(id)
        .fetch_one(&self.db)
        .await
        .unwrap();
        Agence { id, slug, point, categorie }
    }

    /// Véhicule avec, si `prix_jour` est donné, un tarif propre (paliers, suppléments, caution).
    pub async fn vehicule(&self, a: &Agence, prix_jour: Option<i32>, visible: bool) -> Uuid {
        let id: Uuid = sqlx::query_scalar(
            "INSERT INTO vehicules (agence_id, point_retrait_id, categorie_id, marque, modele, annee,
                                    immatriculation, boite, carburant, places, visible_plateforme,
                                    options)
             VALUES ($1, $2, $3, 'Renault', 'Clio', 2022, $4, 'manuelle', 'essence', 5, $5,
                     '{\"climatisation\": true}') RETURNING id",
        )
        .bind(a.id)
        .bind(a.point)
        .bind(a.categorie)
        .bind(aleatoire())
        .bind(visible)
        .fetch_one(&self.db)
        .await
        .unwrap();
        if let Some(prix) = prix_jour {
            sqlx::query(
                "INSERT INTO tarifs (agence_id, vehicule_id, prix_jour, paliers, supplements, caution)
                 VALUES ($1, $2, $3, '[{\"aPartirDeJours\": 7, \"prixJour\": 4500}]',
                         '{\"siegeBebe\": {\"parJour\": 500}, \"livraison\": {\"forfait\": 2000}}',
                         40000)",
            )
            .bind(a.id)
            .bind(id)
            .bind(prix)
            .execute(&self.db)
            .await
            .unwrap();
        }
        id
    }

    /// Blocage manuel confirmé sur [debut, fin) : la base y ajoute le battement de 2 h.
    pub async fn bloquer(
        &self,
        a: &Agence,
        vehicule: Uuid,
        debut: DateTime<Utc>,
        fin: DateTime<Utc>,
    ) {
        sqlx::query(
            "INSERT INTO reservations (code, agence_id, vehicule_id, debut, fin, battement_minutes,
                                       origine, statut, politique_annulation)
             VALUES ($1, $2, $3, $4, $5, 120, 'blocage', 'confirmee', 'moderee')",
        )
        .bind(format!("T-{}", &aleatoire()[..10]))
        .bind(a.id)
        .bind(vehicule)
        .bind(debut)
        .bind(fin)
        .execute(&self.db)
        .await
        .unwrap();
    }
}
