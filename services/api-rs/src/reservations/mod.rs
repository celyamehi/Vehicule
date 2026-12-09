//! Réservations (partie 4) : service commun aux routes client et agence, comme
//! `reservations.service.ts`. La contrainte PostgreSQL `pas_de_chevauchement` tranche les
//! conflits, y compris entre deux requêtes simultanées.
//!
//! Les diffusions temps réel (Socket.IO) de NestJS arrivent avec la partie 8.

pub mod agence;
pub mod client;

use axum::Router;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Postgres, QueryBuilder};
use uuid::Uuid;

use crate::erreurs::{Code, ErreurApi, est_blocage_mutuel};
use crate::etat::{Etat, iso, ligne_json};
use crate::notifications;
use crate::regles::{DetailPrix, VehiculeTarife, calculer_prix, tarifs_par_vehicule};
use crate::regles_reservation::{code_aleatoire, statuts_vers};
use crate::temps_reel::{vers_agence, vers_utilisateur};

pub fn routes() -> Router<Etat> {
    client::routes().merge(agence::routes())
}

/// Colonnes renvoyées par l'API (toutes sauf la colonne technique `periode`).
pub const DTO: &str = "to_jsonb(r) - 'periode'";

/// Champs d'une réservation utiles aux règles, lus depuis son JSON (`ligne_json`).
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Resa {
    pub id: Uuid,
    pub code: String,
    pub agence_id: Uuid,
    pub vehicule_id: Uuid,
    pub client_id: Option<Uuid>,
    pub debut: DateTime<Utc>,
    pub fin: DateTime<Utc>,
    pub statut: String,
    pub origine: String,
    pub prix_total: i64,
    pub caution: i64,
    pub detail_prix: Option<Value>,
    pub conditions: Option<Value>,
    pub options_choisies: Vec<String>,
    pub politique_annulation: String,
    pub note_interne: Option<String>,
    pub point_retrait_depart_id: Option<Uuid>,
    pub point_retrait_retour_id: Option<Uuid>,
}

/// Réservation : JSON renvoyé par l'API et champs typés.
pub struct Ligne {
    pub json: Value,
    pub r: Resa,
}

impl Ligne {
    fn depuis(brut: Value) -> Result<Ligne, ErreurApi> {
        let json = ligne_json(brut);
        let r = serde_json::from_value(json.clone()).map_err(ErreurApi::interne)?;
        Ok(Ligne { json, r })
    }
}

/// Filtre d'appartenance : la réservation doit être celle de l'agence ou du client.
#[derive(Clone, Copy)]
pub enum Filtre {
    Agence(Uuid),
    Client(Uuid),
}

impl Filtre {
    fn pousser(self, q: &mut QueryBuilder<'_, Postgres>) {
        match self {
            Filtre::Agence(a) => q.push(" AND r.agence_id = ").push_bind(a),
            Filtre::Client(c) => q.push(" AND r.client_id = ").push_bind(c),
        };
    }
}

/// Réservation visible par l'agence ou le client, sinon INTROUVABLE.
pub async fn charger(etat: &Etat, id: Uuid, filtre: Filtre) -> Result<Ligne, ErreurApi> {
    let mut q = QueryBuilder::new(format!("SELECT {DTO} FROM reservations r WHERE r.id = "));
    q.push_bind(id);
    filtre.pousser(&mut q);
    let brut: Option<Value> = q.build_query_scalar().fetch_optional(&etat.db).await?;
    Ligne::depuis(brut.ok_or(ErreurApi::new(Code::Introuvable))?)
}

/// Détail complet d'une réservation (véhicule, agence, client, points, états des lieux).
pub async fn detail(etat: &Etat, id: Uuid, filtre: Filtre) -> Result<Value, ErreurApi> {
    let l = charger(etat, id, filtre).await?;
    let vehicule: Option<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object('id', v.id, 'marque', v.marque, 'modele', v.modele,
                'annee', v.annee, 'immatriculation', v.immatriculation, 'categorie', c.code,
                'boite', v.boite, 'carburant', v.carburant, 'places', v.places,
                'kmInclusParJour', v.km_inclus_par_jour)
         FROM vehicules v JOIN categories_vehicule c ON c.id = v.categorie_id WHERE v.id = $1",
    )
    .bind(l.r.vehicule_id)
    .fetch_optional(&etat.db)
    .await?;
    let agence: Option<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object('id', id, 'raisonSociale', raison_sociale,
                'telephone', telephone, 'adresse', adresse, 'wilaya', wilaya)
         FROM agences WHERE id = $1",
    )
    .bind(l.r.agence_id)
    .fetch_optional(&etat.db)
    .await?;
    let client: Option<Value> = match l.r.client_id {
        None => None,
        Some(c) => {
            sqlx::query_scalar(
                "SELECT jsonb_build_object('id', id, 'nom', nom, 'prenom', prenom,
                        'telephone', coalesce(telephone, telephone_contact),
                        'dateNaissance', date_naissance)
                 FROM utilisateurs WHERE id = $1",
            )
            .bind(c)
            .fetch_optional(&etat.db)
            .await?
        }
    };
    let points: Vec<(Uuid, String, String)> =
        sqlx::query_as("SELECT id, nom, adresse FROM points_retrait WHERE agence_id = $1")
            .bind(l.r.agence_id)
            .fetch_all(&etat.db)
            .await?;
    let point = |id: Option<Uuid>| {
        points
            .iter()
            .find(|p| Some(p.0) == id)
            .map_or(Value::Null, |p| json!({ "id": p.0, "nom": p.1, "adresse": p.2 }))
    };
    let edl: Vec<Value> =
        sqlx::query_scalar("SELECT to_jsonb(e) FROM etats_des_lieux e WHERE reservation_id = $1")
            .bind(id)
            .fetch_all(&etat.db)
            .await?;

    let mut corps = l.json;
    corps["vehicule"] = vehicule.unwrap_or(Value::Null);
    corps["agence"] = agence.unwrap_or(Value::Null);
    corps["client"] = client.unwrap_or(Value::Null);
    corps["pointDepart"] = point(l.r.point_retrait_depart_id);
    corps["pointRetour"] = point(l.r.point_retrait_retour_id);
    corps["etatsDesLieux"] = Value::Array(edl.into_iter().map(ligne_json).collect());
    Ok(corps)
}

/// Véhicule et agence (lignes complètes) d'une réservation à créer.
#[derive(sqlx::FromRow)]
pub struct VehiculeAgence {
    pub vehicule_id: Uuid,
    pub agence_id: Uuid,
    pub categorie_id: Uuid,
    pub point_retrait_id: Uuid,
    pub marque: String,
    pub modele: String,
    pub statut_vehicule: String,
    pub visible_plateforme: bool,
    pub km_inclus_par_jour: Option<i32>,
    pub statut_agence: String,
    pub raison_sociale: String,
    pub telephone_agence: String,
    pub wilaya: i16,
    pub battement_minutes: i32,
    pub politique_annulation: String,
    pub confirmation_instantanee: bool,
    pub age_minimum: i16,
    pub anciennete_min_permis_annees: i16,
}

impl VehiculeAgence {
    /// Conditions figées dans la réservation.
    pub fn conditions(&self) -> Value {
        json!({
            "ageMinimum": self.age_minimum,
            "ancienneteMinPermisAnnees": self.anciennete_min_permis_annees,
            "kmInclusParJour": self.km_inclus_par_jour,
            "politiqueAnnulation": self.politique_annulation,
        })
    }

    pub fn tarife(&self) -> VehiculeTarife {
        VehiculeTarife {
            id: self.vehicule_id,
            agence_id: self.agence_id,
            categorie_id: self.categorie_id,
        }
    }
}

pub async fn vehicule_et_agence(etat: &Etat, vehicule: Uuid) -> Result<VehiculeAgence, ErreurApi> {
    sqlx::query_as(
        "SELECT v.id AS vehicule_id, a.id AS agence_id, v.categorie_id, v.point_retrait_id,
                v.marque, v.modele, v.statut::text AS statut_vehicule, v.visible_plateforme,
                v.km_inclus_par_jour, a.statut::text AS statut_agence, a.raison_sociale,
                a.telephone AS telephone_agence, a.wilaya, a.battement_minutes,
                a.politique_annulation::text AS politique_annulation, a.confirmation_instantanee,
                a.age_minimum, a.anciennete_min_permis_annees
         FROM vehicules v JOIN agences a ON a.id = v.agence_id WHERE v.id = $1",
    )
    .bind(vehicule)
    .fetch_optional(&etat.db)
    .await?
    .ok_or(ErreurApi::new(Code::Introuvable))
}

/// Prix d'une période pour un véhicule, avec ses tarifs actifs.
pub async fn calculer(
    etat: &Etat,
    v: VehiculeTarife,
    debut: DateTime<Utc>,
    fin: DateTime<Utc>,
    options: &[String],
    livraison: bool,
    remise: i64,
) -> Result<DetailPrix, ErreurApi> {
    let tarifs = tarifs_par_vehicule(&etat.db, &[v]).await?.remove(&v.id).unwrap_or_default();
    calculer_prix(debut, fin, &tarifs, options, livraison, remise)
}

/// Client sur la liste noire de l'agence : réservation refusée.
pub async fn verifier_liste_noire(
    etat: &Etat,
    agence: Uuid,
    client: Uuid,
) -> Result<(), ErreurApi> {
    let liste_noire: Option<bool> = sqlx::query_scalar(
        "SELECT liste_noire FROM clients_agence WHERE agence_id = $1 AND utilisateur_id = $2",
    )
    .bind(agence)
    .bind(client)
    .fetch_optional(&etat.db)
    .await?;
    if liste_noire == Some(true) {
        return Err(Code::ClientListeNoire.into());
    }
    Ok(())
}

/// Le client devient client de l'agence (fiche client).
pub async fn rattacher_client(etat: &Etat, agence: Uuid, client: Uuid) -> Result<(), ErreurApi> {
    sqlx::query(
        "INSERT INTO clients_agence (agence_id, utilisateur_id) VALUES ($1, $2)
         ON CONFLICT DO NOTHING",
    )
    .bind(agence)
    .bind(client)
    .execute(&etat.db)
    .await?;
    Ok(())
}

/// Valeurs d'une nouvelle réservation (le code est attribué à l'insertion).
#[derive(Default)]
pub struct Nouvelle {
    pub agence_id: Uuid,
    pub vehicule_id: Uuid,
    pub client_id: Option<Uuid>,
    pub point_depart: Option<Uuid>,
    pub point_retour: Option<Uuid>,
    pub debut: DateTime<Utc>,
    pub fin: DateTime<Utc>,
    pub battement_minutes: i32,
    pub origine: &'static str,
    pub statut: &'static str,
    pub prix_total: i64,
    pub detail_prix: Option<Value>,
    pub politique_annulation: String,
    pub caution: i64,
    pub conditions: Option<Value>,
    pub options_choisies: Vec<String>,
    pub livraison: Option<Value>,
    pub expire_le: Option<DateTime<Utc>>,
    pub confirmee_le: Option<DateTime<Utc>>,
    pub depart_le: Option<DateTime<Utc>>,
    pub motif_blocage: Option<String>,
    pub note_interne: Option<String>,
    pub entreprise_id: Option<Uuid>,
    pub cree_par: Option<Uuid>,
}

/// Insère une réservation. Chevauchement → VEHICULE_INDISPONIBLE ; blocage mutuel avec une
/// insertion simultanée (40P01) ou collision de code → nouvel essai.
pub async fn inserer(etat: &Etat, n: &Nouvelle, wilaya: i64) -> Result<Ligne, ErreurApi> {
    for _ in 0..5 {
        let resultat: Result<Value, sqlx::Error> = sqlx::query_scalar(
            "INSERT INTO reservations AS r (code, agence_id, vehicule_id, client_id,
                    point_retrait_depart_id, point_retrait_retour_id, debut, fin, battement_minutes,
                    origine, statut, prix_total, detail_prix, politique_annulation, caution,
                    conditions, options_choisies, livraison, expire_le, confirmee_le, depart_le,
                    motif_blocage, note_interne, entreprise_id, cree_par)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10::origine_reservation,
                    $11::statut_reservation, $12, $13, $14::politique_annulation, $15, $16, $17,
                    $18, $19, $20, $21, $22, $23, $24, $25)
             RETURNING to_jsonb(r) - 'periode'",
        )
        .bind(code_aleatoire(wilaya))
        .bind(n.agence_id)
        .bind(n.vehicule_id)
        .bind(n.client_id)
        .bind(n.point_depart)
        .bind(n.point_retour)
        .bind(n.debut)
        .bind(n.fin)
        .bind(n.battement_minutes)
        .bind(n.origine)
        .bind(n.statut)
        .bind(n.prix_total as i32)
        .bind(&n.detail_prix)
        .bind(&n.politique_annulation)
        .bind(n.caution as i32)
        .bind(&n.conditions)
        .bind(json!(n.options_choisies))
        .bind(&n.livraison)
        .bind(n.expire_le)
        .bind(n.confirmee_le)
        .bind(n.depart_le)
        .bind(&n.motif_blocage)
        .bind(&n.note_interne)
        .bind(n.entreprise_id)
        .bind(n.cree_par)
        .fetch_one(&etat.db)
        .await;
        match resultat {
            Ok(brut) => return Ligne::depuis(brut),
            Err(e) if est_blocage_mutuel(&e) => continue,
            Err(sqlx::Error::Database(d)) if d.constraint() == Some("reservations_code_uq") => {
                continue;
            }
            Err(e) => return Err(e.into()),
        }
    }
    Err(Code::Conflit.into())
}

/// Champs mis à jour avec un changement de statut.
pub type Champs<'a> = Box<dyn FnOnce(&mut QueryBuilder<'a, Postgres>) + Send + 'a>;

pub fn aucun_champ<'a>() -> Champs<'a> {
    Box::new(|_| {})
}

/// Passe une réservation à `vers` seulement si son statut actuel l'autorise (tableau 6.2).
/// L'UPDATE conditionnel évite toute course entre deux actions simultanées.
pub async fn transitionner<'a>(
    etat: &Etat,
    id: Uuid,
    filtre: Filtre,
    vers: &'a str,
    champs: Champs<'a>,
    condition: Option<&'a str>,
) -> Result<Ligne, ErreurApi> {
    let mut q: QueryBuilder<Postgres> = QueryBuilder::new("UPDATE reservations AS r SET statut = ");
    q.push_bind(vers).push("::statut_reservation");
    champs(&mut q);
    q.push(" WHERE r.id = ").push_bind(id);
    filtre.pousser(&mut q);
    let depuis: Vec<String> = statuts_vers(vers).into_iter().map(String::from).collect();
    q.push(" AND r.statut::text = ANY(").push_bind(depuis).push(") AND r.origine <> 'blocage'");
    if let Some(c) = condition {
        q.push(" AND ").push(c);
    }
    q.push(" RETURNING to_jsonb(r) - 'periode'");
    let brut: Option<Value> = q.build_query_scalar().fetch_optional(&etat.db).await?;
    match brut {
        Some(b) => {
            let l = Ligne::depuis(b)?;
            diffuser(
                etat,
                &l,
                "reservation.statut_change",
                !["en_cours", "confirmee"].contains(&vers),
            );
            Ok(l)
        }
        None => {
            charger(etat, id, filtre).await?; // INTROUVABLE si la réservation n'est pas visible
            Err(Code::TransitionInterdite.into())
        }
    }
}

/// Déplace une réservation (dates ou véhicule) avec son nouveau prix ; la contrainte
/// d'exclusion refuse tout chevauchement.
pub async fn deplacer(
    etat: &Etat,
    id: Uuid,
    debut: Option<DateTime<Utc>>,
    fin: Option<DateTime<Utc>>,
    vehicule: Option<Uuid>,
    detail: &Value,
) -> Result<Ligne, ErreurApi> {
    let total = detail["total"].as_i64().unwrap_or(0);
    let caution = detail["caution"].as_i64().unwrap_or(0);
    let resultat: Result<Value, sqlx::Error> = sqlx::query_scalar(
        "UPDATE reservations AS r SET debut = coalesce($2, debut), fin = coalesce($3, fin),
                vehicule_id = coalesce($4, vehicule_id), detail_prix = $5, prix_total = $6,
                caution = $7
         WHERE r.id = $1 RETURNING to_jsonb(r) - 'periode'",
    )
    .bind(id)
    .bind(debut)
    .bind(fin)
    .bind(vehicule)
    .bind(detail)
    .bind(total as i32)
    .bind(caution as i32)
    .fetch_one(&etat.db)
    .await;
    match resultat {
        Ok(b) => {
            let l = Ligne::depuis(b)?;
            diffuser(etat, &l, "reservation.modifiee", true);
            Ok(l)
        }
        Err(e) if est_blocage_mutuel(&e) => Err(Code::VehiculeIndisponible.into()),
        Err(e) => Err(e.into()),
    }
}

/// Diffuse un événement de réservation à l'agence et au client (temps réel, section 9) ;
/// `disponibilite` prévient aussi que le planning du véhicule a changé.
pub fn diffuser(etat: &Etat, l: &Ligne, evenement: &'static str, disponibilite: bool) {
    vers_agence(etat, l.r.agence_id, evenement, l.json.clone());
    if let Some(client) = l.r.client_id {
        vers_utilisateur(etat, client, evenement, l.json.clone());
    }
    if disponibilite {
        vers_agence(
            etat,
            l.r.agence_id,
            "vehicule.disponibilite_change",
            json!({ "vehiculeId": l.r.vehicule_id }),
        );
    }
}

/// `toISOString().slice(0, 10)` : date UTC du départ, dans les messages.
pub fn date_message(d: DateTime<Utc>) -> String {
    iso(&d)[..10].to_string()
}

/// Notification « réservation confirmée » au client, avec e-mail ou SMS.
pub async fn notifier_confirmation(etat: &Etat, r: &Resa, v: &str, agence: &str, tel: &str) {
    if let Some(client) = r.client_id {
        notifications::notifier(
            etat,
            client,
            "reservation_confirmee",
            json!({ "code": r.code }),
            Some((
                "reservationConfirmee",
                json!({
                    "code": r.code,
                    "vehicule": v,
                    "date": date_message(r.debut),
                    "agence": agence,
                    "telephone": tel,
                }),
            )),
        )
        .await;
    }
}

/// Passe en `expiree` les réservations en attente dont l'échéance est dépassée (règle 6.3.3)
/// et prévient les clients. Renvoie le nombre de réservations expirées.
pub async fn expirer(etat: &Etat) -> Result<usize, ErreurApi> {
    let expirees: Vec<Value> = sqlx::query_scalar(
        "UPDATE reservations AS r SET statut = 'expiree'
         WHERE statut IN ('en_attente_paiement', 'en_attente_agence') AND expire_le <= now()
         RETURNING to_jsonb(r) - 'periode'",
    )
    .fetch_all(&etat.db)
    .await?;
    for brut in &expirees {
        let l = Ligne::depuis(brut.clone())?;
        diffuser(etat, &l, "reservation.statut_change", true);
        if let Some(client) = l.r.client_id {
            notifications::notifier(
                etat,
                client,
                "reservation_expiree",
                json!({ "code": l.r.code }),
                Some(("reservationExpiree", json!({ "code": l.r.code }))),
            )
            .await;
        }
    }
    Ok(expirees.len())
}

/// Tâche planifiée : toutes les 30 s, expire les réservations non confirmées dans les délais.
pub fn lancer_expiration(etat: Etat) {
    tokio::spawn(async move {
        let mut minuterie = tokio::time::interval(std::time::Duration::from_secs(30));
        loop {
            minuterie.tick().await;
            match expirer(&etat).await {
                Ok(0) => {}
                Ok(n) => tracing::info!("{n} réservation(s) expirée(s)"),
                Err(e) => tracing::error!("Échec de l'expiration : {:?}", e.code),
            }
        }
    });
}
