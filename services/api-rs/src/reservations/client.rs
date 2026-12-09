//! Réservations côté client (section 9 : « Réservations client »), comme `client.controller.ts`.

use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::{get, patch, post},
};
use chrono::{DateTime, Duration, NaiveDate, Utc};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{
    Filtre, Nouvelle, calculer, charger, deplacer, detail, inserer, rattacher_client,
    transitionner, vehicule_et_agence, verifier_liste_noire,
};
use crate::auth::garde::Connecte;
use crate::erreurs::{Code, ErreurApi};
use crate::etat::{Etat, ligne_json};
use crate::journal;
use crate::notifications;
use crate::regles::OPTIONS_RESERVABLES;
use crate::regles_reservation::{
    calculer_remboursement, echeance_expiration, statut_initial, verifier_conditions_conducteur,
};
use crate::validation::{Champs, Corps, Valider};

pub fn routes() -> Router<Etat> {
    Router::new()
        .route("/reservations", post(creer))
        .route("/moi/reservations", get(lister))
        .route("/moi/reservations/{id}", get(detail_client))
        .route("/reservations/{id}/annuler", post(annuler))
        .route("/reservations/{id}/dates", patch(modifier_dates))
}

/// Identifiant de chemin (`ParseUUIDPipe` : 400 si ce n'est pas un UUID).
pub fn uuid_chemin(id: &str) -> Result<Uuid, ErreurApi> {
    Uuid::try_parse(id).map_err(|_| ErreurApi::new(Code::RequeteInvalide))
}

/// Période `{ debut, fin }` avec fin après début (schéma `periode`).
pub struct Periode {
    pub debut: DateTime<Utc>,
    pub fin: DateTime<Utc>,
}

impl Valider for Periode {
    fn valider(c: &mut Champs) -> Option<Self> {
        let debut = c.instant("debut");
        let fin = c.instant("fin");
        let (debut, fin) = (debut?, fin?);
        c.verifier(fin > debut, "fin", "validation.fin_avant_debut");
        Some(Periode { debut, fin })
    }
}

/// Adresse de livraison (hôtel, domicile, aéroport).
struct AdresseLivraison {
    adresse: String,
    commune: String,
    instructions: Option<String>,
    recuperation: bool,
}

fn adresse_livraison(c: &mut Champs) -> Option<AdresseLivraison> {
    let adresse = c.texte_net("adresse", 0, 300);
    if adresse.as_ref().is_some_and(|a| a.chars().count() < 5) {
        c.erreur("adresse", "validation.adresse_livraison");
    }
    let commune = c.texte_net("commune", 2, 100);
    let instructions = c.texte_net_optionnel("instructions", 0, 500);
    let recuperation = c.booleen("recuperation", false);
    if !c.sans_erreur() {
        return None;
    }
    Some(AdresseLivraison {
        adresse: adresse?,
        commune: commune?,
        instructions: instructions?,
        recuperation: recuperation?,
    })
}

/// Schéma `reservationClientCreer`.
struct CreerReservation {
    vehicule_id: Uuid,
    debut: DateTime<Utc>,
    fin: DateTime<Utc>,
    options: Vec<String>,
    livraison: bool,
    point_depart: Option<Uuid>,
    point_retour: Option<Uuid>,
    adresse: Option<AdresseLivraison>,
}

impl Valider for CreerReservation {
    fn valider(c: &mut Champs) -> Option<Self> {
        let debut = c.instant("debut");
        let fin = c.instant("fin");
        let vehicule_id = c.uuid("vehiculeId");
        let options = c.tableau_choix("options", OPTIONS_RESERVABLES, 10);
        let livraison = c.booleen("livraison", false);
        let point_depart = c.uuid_optionnel("pointRetraitDepartId");
        let point_retour = c.uuid_optionnel("pointRetraitRetourId");
        let adresse = c.objet_optionnel("adresseLivraison", adresse_livraison);
        let (debut, fin, livraison, adresse) = (debut?, fin?, livraison?, adresse?);
        if c.sans_erreur() {
            if fin <= debut {
                c.erreur("fin", "validation.fin_avant_debut");
            }
            if livraison && adresse.is_none() {
                c.erreur("adresseLivraison", "validation.adresse_livraison");
            }
        }
        Some(CreerReservation {
            vehicule_id: vehicule_id?,
            debut,
            fin,
            options: options?,
            livraison,
            point_depart: point_depart?,
            point_retour: point_retour?,
            adresse,
        })
    }
}

/// Réservation en ligne par un client (section 3.4, paiement sur place en Phase 1).
async fn creer(
    State(etat): State<Etat>,
    Connecte(moi): Connecte,
    Corps(e): Corps<CreerReservation>,
) -> Result<(StatusCode, Json<Value>), ErreurApi> {
    let va = vehicule_et_agence(&etat, e.vehicule_id).await?;
    if va.statut_agence != "validee" || !va.visible_plateforme {
        return Err(Code::Introuvable.into());
    }
    if va.statut_vehicule == "hors_service" || va.statut_vehicule == "en_entretien" {
        return Err(Code::VehiculeIndisponible.into());
    }
    if e.debut < Utc::now() - Duration::minutes(5) {
        return Err(Code::DatesInvalides.into());
    }
    verifier_liste_noire(&etat, va.agence_id, moi.id).await?;

    // Conditions conducteur vérifiées avant toute confirmation (règle 6.3.7).
    let client: Option<(Option<String>, Option<String>, Option<NaiveDate>)> = sqlx::query_as(
        "SELECT telephone, telephone_contact, date_naissance FROM utilisateurs WHERE id = $1",
    )
    .bind(moi.id)
    .fetch_optional(&etat.db)
    .await?;
    // L'agence doit pouvoir joindre le client (compte ouvert par e-mail ou Google, D45).
    if client.as_ref().is_some_and(|c| c.0.is_none() && c.1.is_none()) {
        return Err(Code::TelephoneRequis.into());
    }
    let permis: Option<(Option<NaiveDate>, Option<NaiveDate>)> = sqlx::query_as(
        "SELECT date_delivrance, date_expiration FROM documents_identite
         WHERE utilisateur_id = $1 AND type = 'permis' ORDER BY created_at DESC LIMIT 1",
    )
    .bind(moi.id)
    .fetch_optional(&etat.db)
    .await?;
    let problemes = verifier_conditions_conducteur(
        client.and_then(|c| c.2),
        permis,
        e.debut,
        e.fin,
        va.age_minimum.into(),
        va.anciennete_min_permis_annees.into(),
    );
    if !problemes.is_empty() {
        return Err(ErreurApi::avec_details(
            Code::ConditionsConducteur,
            json!({
                "problemes": problemes,
                "ageMinimum": va.age_minimum,
                "ancienneteMinPermisAnnees": va.anciennete_min_permis_annees,
            }),
        ));
    }

    // Prix figé dès la création (règle 6.3.6) : un changement de tarif ne le modifie pas.
    let prix = calculer(&etat, va.tarife(), e.debut, e.fin, &e.options, e.livraison, 0).await?;
    let maintenant = Utc::now();
    let statut = statut_initial("plateforme", false, va.confirmation_instantanee, false);
    let livraison = match (&e.adresse, e.livraison) {
        (Some(a), true) => {
            let mut l = json!({
                "adresse": a.adresse,
                "commune": a.commune,
                "recuperation": a.recuperation,
            });
            if let Some(i) = a.instructions.as_ref().filter(|i| !i.is_empty()) {
                l["instructions"] = json!(i);
            }
            Some(l)
        }
        _ => None,
    };
    let point_depart = e.point_depart.unwrap_or(va.point_retrait_id);
    let l = inserer(
        &etat,
        &Nouvelle {
            agence_id: va.agence_id,
            vehicule_id: va.vehicule_id,
            client_id: Some(moi.id),
            point_depart: Some(point_depart),
            point_retour: Some(e.point_retour.unwrap_or(point_depart)),
            debut: e.debut,
            fin: e.fin,
            battement_minutes: va.battement_minutes,
            origine: "plateforme",
            statut,
            prix_total: prix.total,
            detail_prix: Some(serde_json::to_value(&prix).map_err(ErreurApi::interne)?),
            politique_annulation: va.politique_annulation.clone(),
            caution: prix.caution,
            conditions: Some(va.conditions()),
            options_choisies: e.options.clone(),
            livraison,
            expire_le: echeance_expiration(statut, maintenant),
            confirmee_le: (statut == "confirmee").then_some(maintenant),
            cree_par: Some(moi.id),
            ..Nouvelle::default()
        },
        va.wilaya.into(),
    )
    .await?;
    rattacher_client(&etat, va.agence_id, moi.id).await?;

    let vehicule = format!("{} {}", va.marque, va.modele);
    if statut == "confirmee" {
        super::notifier_confirmation(
            &etat,
            &l.r,
            &vehicule,
            &va.raison_sociale,
            &va.telephone_agence,
        )
        .await;
    } else {
        notifications::notifier(
            &etat,
            moi.id,
            "reservation_creee",
            json!({ "code": l.r.code }),
            Some(("reservationRecue", json!({ "code": l.r.code }))),
        )
        .await;
    }
    notifications::notifier_agence(
        &etat,
        va.agence_id,
        json!({ "code": l.r.code, "vehicule": vehicule, "date": super::date_message(l.r.debut) }),
    )
    .await;
    super::diffuser(&etat, &l, "reservation.creee", true);
    Ok((StatusCode::CREATED, Json(l.json)))
}

/// Réservations du client (l'interface les groupe : à venir, en cours, passées).
async fn lister(
    State(etat): State<Etat>,
    Connecte(moi): Connecte,
) -> Result<Json<Value>, ErreurApi> {
    let lignes: Vec<(Value, Value, Value)> = sqlx::query_as(
        "SELECT to_jsonb(r) - 'periode',
                jsonb_build_object('marque', v.marque, 'modele', v.modele, 'categorie', c.code),
                jsonb_build_object('raisonSociale', a.raison_sociale, 'telephone', a.telephone)
         FROM reservations r
         JOIN vehicules v ON v.id = r.vehicule_id
         JOIN categories_vehicule c ON c.id = v.categorie_id
         JOIN agences a ON a.id = r.agence_id
         WHERE r.client_id = $1 AND r.motif_blocage IS NULL
         ORDER BY r.debut DESC",
    )
    .bind(moi.id)
    .fetch_all(&etat.db)
    .await?;
    Ok(Json(Value::Array(
        lignes
            .into_iter()
            .map(|(r, vehicule, agence)| {
                let mut r = ligne_json(r);
                r["vehicule"] = vehicule;
                r["agence"] = agence;
                r
            })
            .collect(),
    )))
}

async fn detail_client(
    State(etat): State<Etat>,
    Connecte(moi): Connecte,
    Path(id): Path<String>,
) -> Result<Json<Value>, ErreurApi> {
    Ok(Json(detail(&etat, uuid_chemin(&id)?, Filtre::Client(moi.id)).await?))
}

/// Schéma `reservationAnnuler`.
pub struct Annuler {
    pub motif: Option<String>,
}

impl Valider for Annuler {
    fn valider(c: &mut Champs) -> Option<Self> {
        Some(Annuler { motif: c.texte_net_optionnel("motif", 0, 500)? })
    }
}

/// Annulation par le client : remboursement selon la politique figée (6.3.4).
async fn annuler(
    State(etat): State<Etat>,
    Connecte(moi): Connecte,
    Path(id): Path<String>,
    Corps(c): Corps<Annuler>,
) -> Result<Json<Value>, ErreurApi> {
    let id = uuid_chemin(&id)?;
    let avant = charger(&etat, id, Filtre::Client(moi.id)).await?;
    let maintenant = Utc::now();
    let note = match c.motif.filter(|m| !m.is_empty()) {
        Some(m) => Some(format!("Motif client : {m}")),
        None => avant.r.note_interne.clone(),
    };
    let l = transitionner(
        &etat,
        id,
        Filtre::Client(moi.id),
        "annulee_client",
        Box::new(move |q| {
            q.push(", annulee_le = ").push_bind(maintenant);
            q.push(", expire_le = NULL, note_interne = ").push_bind(note);
        }),
        None,
    )
    .await?;
    // Phase 1 : paiement sur place, rien n'a été encaissé en ligne.
    let remboursement =
        calculer_remboursement(&l.r.politique_annulation, 0, l.r.debut, maintenant, false);
    let remboursement = serde_json::to_value(remboursement).map_err(ErreurApi::interne)?;
    journal::reservation(
        &etat.db,
        "reservation.annuler_client",
        id,
        l.r.agence_id,
        moi.id,
        json!({ "remboursement": remboursement }),
    )
    .await?;
    let mut corps = l.json;
    corps["remboursement"] = remboursement;
    Ok(Json(corps))
}

/// Modification des dates par le client (3.5), soumise à disponibilité ; prix recalculé.
async fn modifier_dates(
    State(etat): State<Etat>,
    Connecte(moi): Connecte,
    Path(id): Path<String>,
    Corps(p): Corps<Periode>,
) -> Result<Json<Value>, ErreurApi> {
    let id = uuid_chemin(&id)?;
    let r = charger(&etat, id, Filtre::Client(moi.id)).await?.r;
    if !["en_attente_agence", "confirmee"].contains(&r.statut.as_str()) {
        return Err(Code::TransitionInterdite.into());
    }
    if p.debut < Utc::now() {
        return Err(Code::DatesInvalides.into());
    }
    let va = vehicule_et_agence(&etat, r.vehicule_id).await?;
    let livraison =
        r.detail_prix.as_ref().and_then(|d| d["fraisLivraison"].as_i64()).is_some_and(|f| f > 0);
    let prix =
        calculer(&etat, va.tarife(), p.debut, p.fin, &r.options_choisies, livraison, 0).await?;
    let detail = serde_json::to_value(&prix).map_err(ErreurApi::interne)?;
    let maj = deplacer(&etat, id, Some(p.debut), Some(p.fin), None, &detail).await?;
    journal::reservation(
        &etat.db,
        "reservation.modifier_dates",
        id,
        r.agence_id,
        moi.id,
        json!({ "prixAvant": r.prix_total, "prixApres": maj.r.prix_total }),
    )
    .await?;
    Ok(Json(maj.json))
}
