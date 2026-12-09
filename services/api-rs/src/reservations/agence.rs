//! Réservations côté agence (section 9 : « Réservations agence »), comme `agence.controller.ts`.

use crate::temps_reel::vers_agence;
use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::{delete, get, post},
};
use chrono::{DateTime, NaiveDate, Utc};
use serde_json::{Value, json};
use sqlx::{Postgres, QueryBuilder};
use uuid::Uuid;

use super::client::{Annuler, Periode, uuid_chemin};
use super::{
    Filtre, Nouvelle, aucun_champ, calculer, charger, deplacer, detail, inserer, rattacher_client,
    transitionner, vehicule_et_agence, verifier_liste_noire,
};
use crate::auth::garde::Agence;
use crate::erreurs::{Code, ErreurApi};
use crate::etat::{Etat, iso, ligne_json};
use crate::journal;
use crate::notifications;
use crate::regles::{OPTIONS_RESERVABLES, jours_factures};
use crate::regles_reservation::{
    PENALITE_ANNULATION_AGENCE, ParametresRetour, STATUTS_RESERVATION, calculer_frais_retour,
    statut_initial,
};
use crate::validation::{Champs, Corps, Parametres, Valider};

pub fn routes() -> Router<Etat> {
    Router::new()
        .route("/agence/reservations", get(lister).post(creer))
        .route("/agence/reservations/{id}", get(detail_agence))
        .route("/agence/reservations/{id}/accepter", post(accepter))
        .route("/agence/reservations/{id}/refuser", post(refuser))
        .route("/agence/reservations/{id}/annuler", post(annuler))
        .route("/agence/reservations/{id}/non-presentation", post(non_presentation))
        .route("/agence/reservations/{id}/depart", post(depart))
        .route("/agence/reservations/{id}/retour", post(retour))
        .route("/agence/reservations/{id}/prolonger", post(prolonger))
        .route("/agence/reservations/{id}/reaffecter", post(reaffecter))
        .route("/agence/reservations/{id}/paiements", post(encaisser))
        .route("/agence/blocages", post(bloquer))
        .route("/agence/blocages/{id}", delete(debloquer))
}

/// `Math.round` de JavaScript.
fn arrondi_js(x: f64) -> i64 {
    (x + 0.5).floor() as i64
}

// ---- Liste et détail --------------------------------------------------------------------------

/// Schéma `filtreReservations`.
struct FiltreReservations {
    page: i64,
    par_page: i64,
    statut: Option<String>,
    debut: Option<DateTime<Utc>>,
    fin: Option<DateTime<Utc>>,
    recherche: Option<String>,
}

impl Valider for FiltreReservations {
    fn valider(c: &mut Champs) -> Option<Self> {
        let page = c.nombre_optionnel("page", 1.0, f64::MAX, true);
        let par_page = c.nombre_optionnel("parPage", 1.0, 100.0, true);
        let statut = c.choix_optionnel("statut", STATUTS_RESERVATION);
        let debut = c.instant_optionnel("debut");
        let fin = c.instant_optionnel("fin");
        let recherche = c.texte_net_optionnel("recherche", 0, 100);
        Some(FiltreReservations {
            page: page?.map_or(1, |n| n as i64),
            par_page: par_page?.map_or(20, |n| n as i64),
            statut: statut?,
            debut: debut?,
            fin: fin?,
            recherche: recherche?.filter(|r| !r.is_empty()),
        })
    }
}

fn conditions_liste(q: &mut QueryBuilder<'_, Postgres>, agence: Uuid, f: &FiltreReservations) {
    q.push(
        " FROM reservations r
          JOIN vehicules v ON v.id = r.vehicule_id
          LEFT JOIN utilisateurs u ON u.id = r.client_id
          WHERE r.agence_id = ",
    )
    .push_bind(agence)
    .push(" AND r.origine <> 'blocage'");
    if let Some(s) = &f.statut {
        q.push(" AND r.statut::text = ").push_bind(s.clone());
    }
    if let Some(d) = f.debut {
        q.push(" AND r.fin >= ").push_bind(d);
    }
    if let Some(d) = f.fin {
        q.push(" AND r.debut <= ").push_bind(d);
    }
    if let Some(r) = &f.recherche {
        let motif = format!("%{r}%");
        q.push(" AND (r.code ILIKE ").push_bind(motif.clone());
        for colonne in ["u.nom", "u.telephone", "u.telephone_contact", "u.email"] {
            q.push(format!(" OR {colonne} ILIKE ")).push_bind(motif.clone());
        }
        q.push(" OR v.immatriculation ILIKE ").push_bind(motif).push(")");
    }
}

/// Réservation, client, téléphone, véhicule et immatriculation.
type LigneListe = (Value, Option<String>, Option<String>, String, String);

async fn lister(
    State(etat): State<Etat>,
    Agence(_, a): Agence,
    Parametres(f): Parametres<FiltreReservations>,
) -> Result<Json<Value>, ErreurApi> {
    let mut q = QueryBuilder::new(
        "SELECT to_jsonb(r) - 'periode',
                nullif(trim(coalesce(u.prenom, '') || ' ' || coalesce(u.nom, '')), ''),
                coalesce(u.telephone, u.telephone_contact),
                v.marque || ' ' || v.modele, v.immatriculation",
    );
    conditions_liste(&mut q, a.agence_id, &f);
    q.push(" ORDER BY r.debut DESC LIMIT ")
        .push_bind(f.par_page)
        .push(" OFFSET ")
        .push_bind((f.page - 1) * f.par_page);
    let lignes: Vec<LigneListe> = q.build_query_as().fetch_all(&etat.db).await?;
    let mut compte = QueryBuilder::new("SELECT count(*)::int");
    conditions_liste(&mut compte, a.agence_id, &f);
    let total: i32 = compte.build_query_scalar().fetch_one(&etat.db).await?;
    Ok(Json(json!({
        "total": total,
        "page": f.page,
        "parPage": f.par_page,
        "resultats": lignes.into_iter().map(|(r, client, telephone, vehicule, immat)| {
            let mut r = ligne_json(r);
            r["client"] = json!(client);
            r["telephone"] = json!(telephone);
            r["vehicule"] = json!(vehicule);
            r["immatriculation"] = json!(immat);
            r
        }).collect::<Vec<_>>(),
    })))
}

async fn detail_agence(
    State(etat): State<Etat>,
    Agence(_, a): Agence,
    Path(id): Path<String>,
) -> Result<Json<Value>, ErreurApi> {
    let id = uuid_chemin(&id)?;
    let mut d = detail(&etat, id, Filtre::Agence(a.agence_id)).await?;
    let paiements: Vec<Value> = sqlx::query_scalar(
        "SELECT to_jsonb(p) FROM paiements p WHERE reservation_id = $1 ORDER BY created_at DESC",
    )
    .bind(id)
    .fetch_all(&etat.db)
    .await?;
    d["paiements"] = Value::Array(paiements.into_iter().map(ligne_json).collect());
    Ok(Json(d))
}

// ---- Création au comptoir ---------------------------------------------------------------------

struct Permis {
    numero: String,
    date_delivrance: NaiveDate,
    date_expiration: Option<NaiveDate>,
}

struct NouveauClient {
    telephone: String,
    nom: String,
    prenom: String,
    date_naissance: Option<NaiveDate>,
    permis: Option<Permis>,
}

enum ClientComptoir {
    Existant(Uuid),
    Nouveau(NouveauClient),
}

fn client_comptoir(c: &mut Champs) -> Option<ClientComptoir> {
    if c.present("id") {
        return c.uuid("id").map(ClientComptoir::Existant);
    }
    let telephone = c.telephone("telephone");
    let nom = c.texte_net("nom", 1, 100);
    let prenom = c.texte_net("prenom", 1, 100);
    let date_naissance = c.date_optionnelle("dateNaissance");
    let permis = c.objet_optionnel("permis", |p| {
        let numero = p.texte_net("numero", 3, 50);
        let date_delivrance = p.date("dateDelivrance");
        let date_expiration = p.date_nullable("dateExpiration");
        Some(Permis {
            numero: numero?,
            date_delivrance: date_delivrance?,
            date_expiration: date_expiration?,
        })
    });
    Some(ClientComptoir::Nouveau(NouveauClient {
        telephone: telephone?,
        nom: nom?,
        prenom: prenom?,
        date_naissance: date_naissance?,
        permis: permis?,
    }))
}

/// Schéma `reservationComptoirCreer`.
struct CreerComptoir {
    vehicule_id: Uuid,
    debut: DateTime<Utc>,
    fin: DateTime<Utc>,
    origine: String,
    client: ClientComptoir,
    options: Vec<String>,
    livraison: bool,
    depart_immediat: bool,
    prix_total: Option<i64>,
    remise: Option<i64>,
    note_interne: Option<String>,
    entreprise_id: Option<Uuid>,
}

impl Valider for CreerComptoir {
    fn valider(c: &mut Champs) -> Option<Self> {
        let debut = c.instant("debut");
        let fin = c.instant("fin");
        let vehicule_id = c.uuid("vehiculeId");
        let origine = c.choix_optionnel("origine", &["comptoir", "telephone"]);
        let client = c.objet("client", client_comptoir);
        let options = c.tableau_choix("options", OPTIONS_RESERVABLES, 10);
        let livraison = c.booleen("livraison", false);
        let depart_immediat = c.booleen("departImmediat", false);
        let prix_total = c.montant_optionnel("prixTotal");
        let remise = c.montant_optionnel("remise");
        let note_interne = c.texte_optionnel("noteInterne", 1000);
        let entreprise_id = c.uuid_nullable("entrepriseId");
        let (debut, fin) = (debut?, fin?);
        c.verifier(fin > debut, "fin", "validation.fin_avant_debut");
        Some(CreerComptoir {
            vehicule_id: vehicule_id?,
            debut,
            fin,
            origine: origine?.unwrap_or_else(|| "comptoir".into()),
            client: client?,
            options: options?,
            livraison: livraison?,
            depart_immediat: depart_immediat?,
            prix_total: prix_total?,
            remise: remise?,
            note_interne: note_interne?,
            entreprise_id: entreprise_id?,
        })
    }
}

/// Client trouvé par son téléphone, ou créé ; on complète sans écraser ce qu'il a renseigné.
async fn trouver_ou_creer_client(etat: &Etat, c: &NouveauClient) -> Result<Uuid, ErreurApi> {
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO utilisateurs (telephone, nom, prenom, date_naissance) VALUES ($1, $2, $3, $4)
         ON CONFLICT (telephone) DO UPDATE SET
           nom = coalesce(utilisateurs.nom, excluded.nom),
           prenom = coalesce(utilisateurs.prenom, excluded.prenom),
           date_naissance = coalesce(utilisateurs.date_naissance, excluded.date_naissance)
         RETURNING id",
    )
    .bind(&c.telephone)
    .bind(&c.nom)
    .bind(&c.prenom)
    .bind(c.date_naissance)
    .fetch_one(&etat.db)
    .await?;
    if let Some(p) = &c.permis {
        sqlx::query(
            "INSERT INTO documents_identite (utilisateur_id, type, numero, date_delivrance,
                                             date_expiration)
             VALUES ($1, 'permis', $2, $3, $4)",
        )
        .bind(id)
        .bind(&p.numero)
        .bind(p.date_delivrance)
        .bind(p.date_expiration)
        .execute(&etat.db)
        .await?;
    }
    Ok(id)
}

/// Réservation créée au comptoir ou par téléphone : directement confirmée ou en cours (6.2).
async fn creer(
    State(etat): State<Etat>,
    Agence(moi, a): Agence,
    Corps(e): Corps<CreerComptoir>,
) -> Result<(StatusCode, Json<Value>), ErreurApi> {
    a.exiger("reservations.creer")?;
    let va = vehicule_et_agence(&etat, e.vehicule_id).await?;
    if va.agence_id != a.agence_id {
        return Err(Code::Introuvable.into());
    }
    let client_id = match &e.client {
        ClientComptoir::Existant(id) => {
            let existe: Option<Uuid> =
                sqlx::query_scalar("SELECT id FROM utilisateurs WHERE id = $1")
                    .bind(id)
                    .fetch_optional(&etat.db)
                    .await?;
            existe.ok_or(ErreurApi::avec_details(Code::Introuvable, json!({ "client": id })))?
        }
        ClientComptoir::Nouveau(n) => trouver_ou_creer_client(&etat, n).await?,
    };
    verifier_liste_noire(&etat, a.agence_id, client_id).await?;
    if let Some(entreprise) = e.entreprise_id {
        // L'entreprise facturée doit appartenir à l'agence et ne pas être sur liste noire.
        let liste_noire: Option<bool> = sqlx::query_scalar(
            "SELECT liste_noire FROM entreprises WHERE id = $1 AND agence_id = $2",
        )
        .bind(entreprise)
        .bind(a.agence_id)
        .fetch_optional(&etat.db)
        .await?;
        match liste_noire {
            None => {
                return Err(ErreurApi::avec_details(
                    Code::Introuvable,
                    json!({ "entreprise": entreprise }),
                ));
            }
            Some(true) => return Err(Code::ClientListeNoire.into()),
            Some(false) => {}
        }
    }

    let mut prix = calculer(
        &etat,
        va.tarife(),
        e.debut,
        e.fin,
        &e.options,
        e.livraison,
        e.remise.unwrap_or(0),
    )
    .await?;
    if let Some(total) = e.prix_total {
        prix.total = total;
    }
    let origine = if e.origine == "telephone" { "telephone" } else { "comptoir" };
    let statut = statut_initial(origine, false, true, e.depart_immediat);
    let maintenant = Utc::now();
    let l = inserer(
        &etat,
        &Nouvelle {
            agence_id: a.agence_id,
            vehicule_id: va.vehicule_id,
            client_id: Some(client_id),
            point_depart: Some(va.point_retrait_id),
            point_retour: Some(va.point_retrait_id),
            debut: e.debut,
            fin: e.fin,
            battement_minutes: va.battement_minutes,
            origine,
            statut,
            prix_total: prix.total,
            detail_prix: Some(serde_json::to_value(&prix).map_err(ErreurApi::interne)?),
            politique_annulation: va.politique_annulation.clone(),
            caution: prix.caution,
            conditions: Some(va.conditions()),
            options_choisies: e.options.clone(),
            confirmee_le: Some(maintenant),
            depart_le: (statut == "en_cours").then_some(maintenant),
            note_interne: e.note_interne.clone(),
            entreprise_id: e.entreprise_id,
            cree_par: Some(moi.id),
            ..Nouvelle::default()
        },
        va.wilaya.into(),
    )
    .await?;
    if statut == "en_cours" {
        sqlx::query("UPDATE vehicules SET statut = 'loue' WHERE id = $1")
            .bind(va.vehicule_id)
            .execute(&etat.db)
            .await?;
    }
    rattacher_client(&etat, a.agence_id, client_id).await?;
    journal::reservation(
        &etat.db,
        "reservation.creer",
        l.r.id,
        a.agence_id,
        moi.id,
        json!({
            "origine": origine,
            "prixTotal": l.r.prix_total,
            "prixForce": e.prix_total.is_some(),
        }),
    )
    .await?;
    vers_agence(&etat, a.agence_id, "reservation.creee", l.json.clone());
    vers_agence(
        &etat,
        a.agence_id,
        "vehicule.disponibilite_change",
        json!({ "vehiculeId": l.r.vehicule_id }),
    );
    Ok((StatusCode::CREATED, Json(l.json)))
}

// ---- Changements de statut --------------------------------------------------------------------

async fn accepter(
    State(etat): State<Etat>,
    Agence(moi, a): Agence,
    Path(id): Path<String>,
) -> Result<Json<Value>, ErreurApi> {
    a.exiger("reservations.accepter")?;
    let id = uuid_chemin(&id)?;
    let maintenant = Utc::now();
    let l = transitionner(
        &etat,
        id,
        Filtre::Agence(a.agence_id),
        "confirmee",
        Box::new(move |q| {
            q.push(", confirmee_le = ").push_bind(maintenant).push(", expire_le = NULL");
        }),
        Some("(r.expire_le IS NULL OR r.expire_le > now())"),
    )
    .await?;
    journal::reservation(&etat.db, "reservation.accepter", id, a.agence_id, moi.id, json!({}))
        .await?;
    let va = vehicule_et_agence(&etat, l.r.vehicule_id).await?;
    let vehicule = format!("{} {}", va.marque, va.modele);
    super::notifier_confirmation(&etat, &l.r, &vehicule, &va.raison_sociale, &va.telephone_agence)
        .await;
    Ok(Json(l.json))
}

/// Schéma `reservationRefuser`.
struct Refuser {
    motif: String,
}

impl Valider for Refuser {
    fn valider(c: &mut Champs) -> Option<Self> {
        Some(Refuser { motif: c.texte_net("motif", 3, 500)? })
    }
}

async fn refuser(
    State(etat): State<Etat>,
    Agence(moi, a): Agence,
    Path(id): Path<String>,
    Corps(c): Corps<Refuser>,
) -> Result<Json<Value>, ErreurApi> {
    a.exiger("reservations.accepter")?;
    let id = uuid_chemin(&id)?;
    let motif = c.motif.clone();
    let l = transitionner(
        &etat,
        id,
        Filtre::Agence(a.agence_id),
        "refusee",
        Box::new(move |q| {
            q.push(", motif_refus = ").push_bind(motif).push(", expire_le = NULL");
        }),
        None,
    )
    .await?;
    journal::reservation(
        &etat.db,
        "reservation.refuser",
        id,
        a.agence_id,
        moi.id,
        json!({ "motif": c.motif }),
    )
    .await?;
    if let Some(client) = l.r.client_id {
        notifications::notifier(
            &etat,
            client,
            "reservation_refusee",
            json!({ "code": l.r.code }),
            Some(("reservationRefusee", json!({ "code": l.r.code }))),
        )
        .await;
    }
    Ok(Json(l.json))
}

/// Annulation par l'agence d'une réservation confirmée : remboursement intégral et pénalité (6.3.5).
async fn annuler(
    State(etat): State<Etat>,
    Agence(moi, a): Agence,
    Path(id): Path<String>,
    Corps(c): Corps<Annuler>,
) -> Result<Json<Value>, ErreurApi> {
    a.exiger("gerant")?;
    let id = uuid_chemin(&id)?;
    let motif = c.motif.clone();
    let l = transitionner(
        &etat,
        id,
        Filtre::Agence(a.agence_id),
        "annulee_agence",
        Box::new(move |q| {
            q.push(", annulee_le = now(), motif_refus = ").push_bind(motif);
        }),
        None,
    )
    .await?;
    sqlx::query("UPDATE agences SET score = greatest(0, score - $2) WHERE id = $1")
        .bind(a.agence_id)
        .bind(PENALITE_ANNULATION_AGENCE)
        .execute(&etat.db)
        .await?;
    let mut details = json!({ "remboursement": "integral" });
    if let Some(m) = &c.motif {
        details["motif"] = json!(m);
    }
    journal::reservation(&etat.db, "reservation.annuler_agence", id, a.agence_id, moi.id, details)
        .await?;
    if let Some(client) = l.r.client_id {
        notifications::notifier(
            &etat,
            client,
            "reservation_annulee",
            json!({ "code": l.r.code }),
            None,
        )
        .await;
    }
    Ok(Json(l.json))
}

async fn non_presentation(
    State(etat): State<Etat>,
    Agence(moi, a): Agence,
    Path(id): Path<String>,
) -> Result<Json<Value>, ErreurApi> {
    a.exiger("reservations.depart_retour")?;
    let id = uuid_chemin(&id)?;
    let l = transitionner(
        &etat,
        id,
        Filtre::Agence(a.agence_id),
        "non_presentation",
        aucun_champ(),
        Some("r.debut <= now()"),
    )
    .await?;
    journal::reservation(
        &etat.db,
        "reservation.non_presentation",
        id,
        a.agence_id,
        moi.id,
        json!({}),
    )
    .await?;
    Ok(Json(l.json))
}

/// États des lieux d'une réservation : (moment, kilométrage, carburant).
async fn etats_des_lieux(etat: &Etat, id: Uuid) -> Result<Vec<(String, i32, i16)>, ErreurApi> {
    Ok(sqlx::query_as(
        "SELECT moment::text, kilometrage, carburant FROM etats_des_lieux WHERE reservation_id = $1",
    )
    .bind(id)
    .fetch_all(&etat.db)
    .await?)
}

/// Remise du véhicule : l'état des lieux de départ doit exister.
async fn depart(
    State(etat): State<Etat>,
    Agence(moi, a): Agence,
    Path(id): Path<String>,
) -> Result<Json<Value>, ErreurApi> {
    a.exiger("reservations.depart_retour")?;
    let id = uuid_chemin(&id)?;
    let r = charger(&etat, id, Filtre::Agence(a.agence_id)).await?.r;
    let edl = etats_des_lieux(&etat, id).await?;
    let Some(km) = edl.iter().find(|e| e.0 == "depart").map(|e| e.1) else {
        return Err(ErreurApi::avec_details(
            Code::EtatDesLieuxManquant,
            json!({ "moment": "depart" }),
        ));
    };
    let l = transitionner(
        &etat,
        id,
        Filtre::Agence(a.agence_id),
        "en_cours",
        Box::new(|q| {
            q.push(", depart_le = now()");
        }),
        None,
    )
    .await?;
    sqlx::query(
        "UPDATE vehicules SET statut = 'loue', kilometrage = greatest(kilometrage, $2)
         WHERE id = $1",
    )
    .bind(r.vehicule_id)
    .bind(km)
    .execute(&etat.db)
    .await?;
    journal::reservation(&etat.db, "reservation.depart", id, a.agence_id, moi.id, json!({}))
        .await?;
    Ok(Json(l.json))
}

/// Schéma `retourVehicule`.
struct Retour {
    frais_dommages: i64,
}

impl Valider for Retour {
    fn valider(c: &mut Champs) -> Option<Self> {
        let frais_dommages = c.montant_optionnel("fraisDommages");
        let _restitution = c.booleen("restitutionCaution", true);
        Some(Retour { frais_dommages: frais_dommages?.unwrap_or(0) })
    }
}

/// Prix journalier figé : celui du détail de prix, sinon prix total / jours.
fn prix_jour_fige(r: &super::Resa) -> i64 {
    r.detail_prix.as_ref().and_then(|d| d["prixJourApplique"].as_i64()).unwrap_or_else(|| {
        let jours = jours_factures(r.debut, r.fin).unwrap_or(1);
        arrondi_js(r.prix_total as f64 / jours as f64)
    })
}

/// Retour du véhicule : comparaison départ / retour et calcul des frais (4.6).
async fn retour(
    State(etat): State<Etat>,
    Agence(moi, a): Agence,
    Path(id): Path<String>,
    Corps(c): Corps<Retour>,
) -> Result<Json<Value>, ErreurApi> {
    a.exiger("reservations.depart_retour")?;
    let id = uuid_chemin(&id)?;
    let r = charger(&etat, id, Filtre::Agence(a.agence_id)).await?.r;
    let edl = etats_des_lieux(&etat, id).await?;
    let trouver = |m: &str| edl.iter().find(|e| e.0 == m);
    let (Some(dep), Some(ret)) = (trouver("depart"), trouver("retour")) else {
        let manquant = if trouver("depart").is_some() { "retour" } else { "depart" };
        return Err(ErreurApi::avec_details(
            Code::EtatDesLieuxManquant,
            json!({ "moment": manquant }),
        ));
    };
    let (prix_km, prix_huitieme): (i32, i32) = sqlx::query_as(
        "SELECT prix_km_supplementaire, prix_huitieme_carburant FROM agences WHERE id = $1",
    )
    .bind(a.agence_id)
    .fetch_one(&etat.db)
    .await?;
    let maintenant = Utc::now();
    let frais = calculer_frais_retour(&ParametresRetour {
        depart: (dep.1.into(), dep.2.into()),
        retour: (ret.1.into(), ret.2.into()),
        debut: r.debut,
        fin_prevue: r.fin,
        retour_reel: maintenant,
        km_inclus_par_jour: r.conditions.as_ref().and_then(|c| c["kmInclusParJour"].as_i64()),
        prix_jour_applique: prix_jour_fige(&r),
        prix_km_supplementaire: prix_km.into(),
        prix_huitieme_carburant: prix_huitieme.into(),
        montant_dommages: c.frais_dommages,
    });
    let frais = serde_json::to_value(frais).map_err(ErreurApi::interne)?;
    let frais_maj = frais.clone();
    let l = transitionner(
        &etat,
        id,
        Filtre::Agence(a.agence_id),
        "terminee",
        Box::new(move |q| {
            q.push(", retour_le = ").push_bind(maintenant);
            q.push(", frais_retour = ").push_bind(frais_maj);
        }),
        None,
    )
    .await?;
    sqlx::query(
        "UPDATE vehicules SET statut = 'disponible', kilometrage = greatest(kilometrage, $2)
         WHERE id = $1",
    )
    .bind(r.vehicule_id)
    .bind(ret.1)
    .execute(&etat.db)
    .await?;
    journal::reservation(
        &etat.db,
        "reservation.retour",
        id,
        a.agence_id,
        moi.id,
        json!({ "frais": frais }),
    )
    .await?;
    Ok(Json(l.json))
}

// ---- Modifications ----------------------------------------------------------------------------

/// Schéma `reservationProlonger`.
struct Prolonger {
    fin: DateTime<Utc>,
}

impl Valider for Prolonger {
    fn valider(c: &mut Champs) -> Option<Self> {
        Some(Prolonger { fin: c.instant("fin")? })
    }
}

/// Prolongation par l'agence : jours supplémentaires au prix journalier figé.
async fn prolonger(
    State(etat): State<Etat>,
    Agence(moi, a): Agence,
    Path(id): Path<String>,
    Corps(c): Corps<Prolonger>,
) -> Result<Json<Value>, ErreurApi> {
    a.exiger("reservations.creer")?;
    let id = uuid_chemin(&id)?;
    let r = charger(&etat, id, Filtre::Agence(a.agence_id)).await?.r;
    if !["confirmee", "en_cours"].contains(&r.statut.as_str()) || r.origine == "blocage" {
        return Err(Code::TransitionInterdite.into());
    }
    let Some(jours) = jours_factures(r.debut, c.fin) else {
        return Err(Code::DatesInvalides.into());
    };
    let ancien = r.detail_prix.clone().unwrap_or(Value::Null);
    let prix_jour = prix_jour_fige(&r);
    let anciens_jours =
        ancien["jours"].as_i64().unwrap_or_else(|| jours_factures(r.debut, r.fin).unwrap_or(1));
    // Options : montant réparti proportionnellement à la nouvelle durée.
    let options: Vec<Value> = ancien["options"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .map(|mut o| {
            let montant = o["montant"].as_f64().unwrap_or(0.0);
            o["montant"] = json!(arrondi_js(montant * jours as f64 / anciens_jours as f64));
            o
        })
        .collect();
    let livraison = ancien["fraisLivraison"].as_i64().unwrap_or(0);
    let remise = ancien["remise"].as_i64().unwrap_or(0);
    let sous_total = prix_jour * jours;
    let total = sous_total
        + options.iter().map(|o| o["montant"].as_i64().unwrap_or(0)).sum::<i64>()
        + livraison
        - remise;
    let mut detail = json!({
        "jours": jours,
        "prixJourApplique": prix_jour,
        "sousTotalLocation": sous_total,
        "options": options,
        "fraisLivraison": livraison,
        "remise": remise,
        "total": total.max(0),
        "caution": r.caution,
    });
    if let Some(t) = ancien["tarifId"].as_str() {
        detail["tarifId"] = json!(t);
    }
    let maj = deplacer(&etat, id, None, Some(c.fin), None, &detail).await?;
    journal::reservation(
        &etat.db,
        "reservation.prolonger",
        id,
        a.agence_id,
        moi.id,
        json!({ "finAvant": iso(&r.fin), "finApres": iso(&c.fin), "prixApres": maj.r.prix_total }),
    )
    .await?;
    Ok(Json(maj.json))
}

/// Schéma `reservationReaffecter`.
struct Reaffecter {
    vehicule_id: Uuid,
}

impl Valider for Reaffecter {
    fn valider(c: &mut Champs) -> Option<Self> {
        Some(Reaffecter { vehicule_id: c.uuid("vehiculeId")? })
    }
}

/// Changement de véhicule (même catégorie) — glisser-déposer du planning (4.4).
async fn reaffecter(
    State(etat): State<Etat>,
    Agence(moi, a): Agence,
    Path(id): Path<String>,
    Corps(c): Corps<Reaffecter>,
) -> Result<Json<Value>, ErreurApi> {
    a.exiger("reservations.creer")?;
    let id = uuid_chemin(&id)?;
    let r = charger(&etat, id, Filtre::Agence(a.agence_id)).await?.r;
    let blocage = r.origine == "blocage";
    if !["en_attente_agence", "confirmee", "en_cours"].contains(&r.statut.as_str()) && !blocage {
        return Err(Code::TransitionInterdite.into());
    }
    let ancienne_categorie: Uuid =
        sqlx::query_scalar("SELECT categorie_id FROM vehicules WHERE id = $1")
            .bind(r.vehicule_id)
            .fetch_one(&etat.db)
            .await?;
    let nouvelle_categorie: Option<Uuid> =
        sqlx::query_scalar("SELECT categorie_id FROM vehicules WHERE id = $1 AND agence_id = $2")
            .bind(c.vehicule_id)
            .bind(a.agence_id)
            .fetch_optional(&etat.db)
            .await?;
    let Some(nouvelle_categorie) = nouvelle_categorie else {
        return Err(Code::Introuvable.into());
    };
    if !blocage && nouvelle_categorie != ancienne_categorie {
        return Err(Code::CategorieDifferente.into());
    }
    let detail = r.detail_prix.clone().unwrap_or_else(|| {
        json!({
            "jours": 0,
            "prixJourApplique": 0,
            "sousTotalLocation": 0,
            "options": [],
            "fraisLivraison": 0,
            "remise": 0,
            "total": r.prix_total,
            "caution": r.caution,
        })
    });
    let maj = deplacer(&etat, id, None, None, Some(c.vehicule_id), &detail).await?;
    if r.statut == "en_cours" {
        sqlx::query(
            "UPDATE vehicules SET statut = CASE WHEN id = $1 THEN 'disponible' ELSE 'loue' END::statut_vehicule
             WHERE id IN ($1, $2)",
        )
        .bind(r.vehicule_id)
        .bind(c.vehicule_id)
        .execute(&etat.db)
        .await?;
    }
    journal::reservation(
        &etat.db,
        "reservation.reaffecter",
        id,
        a.agence_id,
        moi.id,
        json!({ "de": r.vehicule_id, "vers": c.vehicule_id }),
    )
    .await?;
    Ok(Json(maj.json))
}

// ---- Paiements --------------------------------------------------------------------------------

/// Schéma `paiementEnregistrer`.
struct Paiement {
    type_: String,
    moyen: String,
    montant: i64,
}

impl Valider for Paiement {
    fn valider(c: &mut Champs) -> Option<Self> {
        let type_ = c.choix(
            "type",
            &["acompte", "solde", "caution", "restitution_caution", "remboursement", "frais"],
        );
        let moyen =
            c.choix("moyen", &["especes", "cib", "edahabia", "virement", "baridimob", "cheque"]);
        let montant = c.montant("montant", true);
        Some(Paiement { type_: type_?, moyen: moyen?, montant: montant? })
    }
}

async fn encaisser(
    State(etat): State<Etat>,
    Agence(moi, a): Agence,
    Path(id): Path<String>,
    Corps(p): Corps<Paiement>,
) -> Result<(StatusCode, Json<Value>), ErreurApi> {
    a.exiger("encaissements")?;
    let id = uuid_chemin(&id)?;
    charger(&etat, id, Filtre::Agence(a.agence_id)).await?; // vérifie l'appartenance
    let ligne: Value = sqlx::query_scalar(
        "INSERT INTO paiements AS p (type, moyen, montant, agence_id, reservation_id, statut,
                                     enregistre_par)
         VALUES ($1::type_paiement, $2::moyen_paiement, $3, $4, $5, 'reussi', $6)
         RETURNING to_jsonb(p)",
    )
    .bind(&p.type_)
    .bind(&p.moyen)
    .bind(p.montant as i32)
    .bind(a.agence_id)
    .bind(id)
    .bind(moi.id)
    .fetch_one(&etat.db)
    .await?;
    journal::reservation(
        &etat.db,
        &format!("paiement.{}", p.type_),
        id,
        a.agence_id,
        moi.id,
        json!({ "montant": p.montant, "moyen": p.moyen }),
    )
    .await?;
    Ok((StatusCode::CREATED, Json(ligne_json(ligne))))
}

// ---- Blocages manuels (4.4) -------------------------------------------------------------------

/// Schéma `blocageCreer`.
struct Blocage {
    periode: Periode,
    vehicule_id: Uuid,
    motif: String,
}

impl Valider for Blocage {
    fn valider(c: &mut Champs) -> Option<Self> {
        let debut = c.instant("debut");
        let fin = c.instant("fin");
        let vehicule_id = c.uuid("vehiculeId");
        let motif = c.texte_net("motif", 1, 200);
        let (debut, fin) = (debut?, fin?);
        c.verifier(fin > debut, "fin", "validation.fin_avant_debut");
        Some(Blocage { periode: Periode { debut, fin }, vehicule_id: vehicule_id?, motif: motif? })
    }
}

/// Blocage manuel d'une période (entretien, usage personnel — section 4.4, décision D12).
async fn bloquer(
    State(etat): State<Etat>,
    Agence(moi, a): Agence,
    Corps(b): Corps<Blocage>,
) -> Result<(StatusCode, Json<Value>), ErreurApi> {
    a.exiger("reservations.creer")?;
    let va = vehicule_et_agence(&etat, b.vehicule_id).await?;
    if va.agence_id != a.agence_id {
        return Err(Code::Introuvable.into());
    }
    let l = inserer(
        &etat,
        &Nouvelle {
            agence_id: a.agence_id,
            vehicule_id: va.vehicule_id,
            debut: b.periode.debut,
            fin: b.periode.fin,
            battement_minutes: 0,
            origine: "blocage",
            statut: "confirmee",
            politique_annulation: va.politique_annulation.clone(),
            motif_blocage: Some(b.motif),
            cree_par: Some(moi.id),
            ..Nouvelle::default()
        },
        va.wilaya.into(),
    )
    .await?;
    vers_agence(&etat, a.agence_id, "reservation.creee", l.json.clone());
    Ok((StatusCode::CREATED, Json(l.json)))
}

async fn debloquer(
    State(etat): State<Etat>,
    Agence(_, a): Agence,
    Path(id): Path<String>,
) -> Result<StatusCode, ErreurApi> {
    a.exiger("reservations.creer")?;
    let id = uuid_chemin(&id)?;
    let supprimee: Option<Uuid> = sqlx::query_scalar(
        "DELETE FROM reservations WHERE id = $1 AND agence_id = $2 AND origine = 'blocage'
         RETURNING id",
    )
    .bind(id)
    .bind(a.agence_id)
    .fetch_optional(&etat.db)
    .await?;
    supprimee.ok_or(ErreurApi::new(Code::Introuvable))?;
    vers_agence(
        &etat,
        a.agence_id,
        "reservation.statut_change",
        json!({ "id": id, "statut": "supprimee" }),
    );
    Ok(StatusCode::NO_CONTENT)
}
