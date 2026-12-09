//! Flotte et tarifs de l'agence (4.3, 4.8), comme `flotte.controller.ts`. Toutes les requêtes
//! sont filtrées par agence.

use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::{delete, get, post},
};
use chrono::Datelike;
use serde_json::{Map, Value, json};
use std::time::Duration;
use uuid::Uuid;

use super::{noter, ou_introuvable};
use crate::auth::garde::Agence;
use crate::erreurs::{Code, ErreurApi};
use crate::etat::{Etat, ligne_json};
use crate::regles::OPTIONS_RESERVABLES;
use crate::reservations::client::uuid_chemin;
use crate::schema::{self, C, T, brut, c, partiel, tableau, texte};
use crate::stockage::cle_appartient;
use crate::table::{self, Cible};
use crate::validation::{Brut, Corps, valider_avec};

const UNE_HEURE: Duration = Duration::from_secs(3600);

pub const CATEGORIES_VEHICULE: &[&str] = &["citadine", "berline", "suv", "utilitaire", "minibus"];

pub fn routes() -> Router<Etat> {
    Router::new()
        .route("/agence/vehicules", get(lister).post(creer))
        .route("/agence/vehicules/{id}", get(detail).patch(modifier).delete(supprimer))
        .route("/agence/vehicules/{id}/photos", post(ajouter_photo))
        .route("/agence/vehicules/{id}/photos/{photo}", delete(supprimer_photo))
        .route("/agence/tarifs", get(tarifs).post(creer_tarif))
        .route("/agence/tarifs/{id}", axum::routing::patch(modifier_tarif).delete(supprimer_tarif))
}

async fn id_categorie(etat: &Etat, code: &str) -> Result<Uuid, ErreurApi> {
    sqlx::query_scalar("SELECT id FROM categories_vehicule WHERE code = $1")
        .bind(code)
        .fetch_optional(&etat.db)
        .await?
        .ok_or_else(|| ErreurApi::avec_details(Code::RequeteInvalide, json!({ "categorie": code })))
}

async fn verifier_point(etat: &Etat, agence: Uuid, point: &Value) -> Result<(), ErreurApi> {
    let id = point.as_str().and_then(|p| Uuid::try_parse(p).ok());
    let existe: Option<Uuid> =
        sqlx::query_scalar("SELECT id FROM points_retrait WHERE id = $1 AND agence_id = $2")
            .bind(id)
            .bind(agence)
            .fetch_optional(&etat.db)
            .await?;
    if existe.is_none() {
        return Err(ErreurApi::avec_details(
            Code::RequeteInvalide,
            json!({ "pointRetraitId": point }),
        ));
    }
    Ok(())
}

/// Le véhicule de l'agence (ligne JSON), ou INTROUVABLE.
pub async fn vehicule_de_l_agence(etat: &Etat, agence: Uuid, id: Uuid) -> Result<Value, ErreurApi> {
    let v: Option<Value> =
        sqlx::query_scalar("SELECT to_jsonb(t) FROM vehicules t WHERE id = $1 AND agence_id = $2")
            .bind(id)
            .bind(agence)
            .fetch_optional(&etat.db)
            .await?;
    v.map(ligne_json).ok_or(ErreurApi::new(Code::Introuvable))
}

// ---- Véhicules --------------------------------------------------------------------------------

async fn lister(State(etat): State<Etat>, Agence(_, a): Agence) -> Result<Json<Value>, ErreurApi> {
    let lignes: Vec<(Value, String, String, i32, Option<String>)> = sqlx::query_as(
        "SELECT to_jsonb(v), c.code, p.nom,
                (SELECT count(*)::int FROM photos_vehicule f WHERE f.vehicule_id = v.id),
                (SELECT f.url FROM photos_vehicule f WHERE f.vehicule_id = v.id
                 ORDER BY f.ordre LIMIT 1)
         FROM vehicules v
         JOIN categories_vehicule c ON c.id = v.categorie_id
         JOIN points_retrait p ON p.id = v.point_retrait_id
         WHERE v.agence_id = $1
         ORDER BY c.ordre, v.marque",
    )
    .bind(a.agence_id)
    .fetch_all(&etat.db)
    .await?;
    Ok(Json(Value::Array(
        lignes
            .into_iter()
            .map(|(v, categorie, point, n, photo)| {
                let mut v = ligne_json(v);
                v["categorie"] = json!(categorie);
                v["pointRetrait"] = json!(point);
                v["nbPhotos"] = json!(n);
                v["photo"] = json!(photo.map(|p| etat.stockage.url_lecture(&p, UNE_HEURE)));
                v
            })
            .collect(),
    )))
}

async fn photos(etat: &Etat, vehicule: Uuid) -> Result<Value, ErreurApi> {
    let photos: Vec<(Uuid, i32, String)> = sqlx::query_as(
        "SELECT id, ordre, url FROM photos_vehicule WHERE vehicule_id = $1 ORDER BY ordre",
    )
    .bind(vehicule)
    .fetch_all(&etat.db)
    .await?;
    Ok(Value::Array(
        photos
            .into_iter()
            .map(|(id, ordre, url)| {
                json!({ "id": id, "ordre": ordre, "url": etat.stockage.url_lecture(&url, UNE_HEURE) })
            })
            .collect(),
    ))
}

async fn detail(
    State(etat): State<Etat>,
    Agence(_, a): Agence,
    Path(id): Path<String>,
) -> Result<Json<Value>, ErreurApi> {
    let id = uuid_chemin(&id)?;
    let mut v = vehicule_de_l_agence(&etat, a.agence_id, id).await?;
    let categorie: Option<String> = sqlx::query_scalar(
        "SELECT c.code FROM categories_vehicule c JOIN vehicules v ON v.categorie_id = c.id
         WHERE v.id = $1",
    )
    .bind(id)
    .fetch_optional(&etat.db)
    .await?;
    let tarifs: Vec<Value> = sqlx::query_scalar(
        "SELECT to_jsonb(t) FROM tarifs t WHERE agence_id = $1 AND vehicule_id = $2",
    )
    .bind(a.agence_id)
    .bind(id)
    .fetch_all(&etat.db)
    .await?;
    v["categorie"] = json!(categorie);
    v["photos"] = photos(&etat, id).await?;
    v["tarifs"] = table::lignes(tarifs);
    Ok(Json(v))
}

fn schema_vehicule() -> Vec<C> {
    let annee_max = i64::from(chrono::Utc::now().year()) + 1;
    let option = |nom| c(nom, T::Booleen).opt();
    vec![
        c("pointRetraitId", T::Uuid),
        c("categorie", T::Choix(CATEGORIES_VEHICULE)),
        c("marque", texte(1, 50)),
        c("modele", texte(1, 50)),
        c("annee", T::Entier(1990, annee_max)),
        c(
            "immatriculation",
            T::Texte { min: 4, max: 20, net: true, majuscules: true, vide_nul: false, motif: None },
        ),
        c("boite", T::Choix(&["manuelle", "automatique"])),
        c("carburant", T::Choix(&["essence", "diesel", "gpl", "hybride", "electrique"])),
        c("places", T::Entier(1, 60)),
        c(
            "options",
            T::Objet(vec![
                option("climatisation"),
                option("siegeBebe"),
                option("gps"),
                option("conducteurAdditionnel"),
                option("avecChauffeur"),
            ]),
        )
        .defaut(json!({})),
        c("kilometrage", T::Entier(0, i64::from(i32::MAX))).defaut(json!(0)),
        c("kmInclusParJour", T::Entier(1, i64::from(i32::MAX))).defaut(Value::Null),
        c("visiblePlateforme", T::Booleen).defaut(json!(true)),
        c("statut", T::Choix(&["disponible", "loue", "en_entretien", "hors_service"]))
            .defaut(json!("disponible")),
    ]
}

/// Remplace le code de catégorie par son identifiant.
async fn avec_categorie(etat: &Etat, v: &mut Map<String, Value>) -> Result<(), ErreurApi> {
    if let Some(code) = v.remove("categorie") {
        let id = id_categorie(etat, code.as_str().unwrap_or("")).await?;
        v.insert("categorieId".into(), json!(id));
    }
    Ok(())
}

async fn creer(
    State(etat): State<Etat>,
    Agence(_, a): Agence,
    Corps(Brut(corps)): Corps<Brut>,
) -> Result<(StatusCode, Json<Value>), ErreurApi> {
    a.exiger("flotte.modifier")?;
    let mut v = schema::valider(corps, &schema_vehicule())?;
    verifier_point(&etat, a.agence_id, &v["pointRetraitId"]).await?;
    avec_categorie(&etat, &mut v).await?;
    v.insert("agenceId".into(), json!(a.agence_id));
    Ok((StatusCode::CREATED, Json(table::inserer(&etat.db, "vehicules", &v).await?)))
}

async fn modifier(
    State(etat): State<Etat>,
    Agence(_, a): Agence,
    Path(id): Path<String>,
    Corps(Brut(corps)): Corps<Brut>,
) -> Result<Json<Value>, ErreurApi> {
    a.exiger("flotte.modifier")?;
    let id = uuid_chemin(&id)?;
    let mut v = schema::valider(corps, &partiel(&schema_vehicule()))?;
    vehicule_de_l_agence(&etat, a.agence_id, id).await?;
    if let Some(p) = v.get("pointRetraitId") {
        verifier_point(&etat, a.agence_id, p).await?;
    }
    avec_categorie(&etat, &mut v).await?;
    ou_introuvable(
        table::modifier(&etat.db, "vehicules", &Cible::de_agence(id, a.agence_id), &v).await?,
    )
}

/// Suppression possible seulement si le véhicule n'a aucun historique ; sinon le passer
/// « hors service ».
async fn supprimer(
    State(etat): State<Etat>,
    Agence(_, a): Agence,
    Path(id): Path<String>,
) -> Result<StatusCode, ErreurApi> {
    a.exiger("flotte.modifier")?;
    let id = uuid_chemin(&id)?;
    vehicule_de_l_agence(&etat, a.agence_id, id).await?;
    let historique: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM reservations WHERE vehicule_id = $1)
             OR EXISTS (SELECT 1 FROM depenses WHERE vehicule_id = $1)",
    )
    .bind(id)
    .fetch_one(&etat.db)
    .await?;
    if historique {
        return Err(ErreurApi::avec_details(Code::Conflit, json!({ "raison": "historique" })));
    }
    table::supprimer(&etat.db, "vehicules", &Cible::de_agence(id, a.agence_id)).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn ajouter_photo(
    State(etat): State<Etat>,
    Agence(moi, a): Agence,
    Path(id): Path<String>,
    Corps(Brut(corps)): Corps<Brut>,
) -> Result<(StatusCode, Json<Value>), ErreurApi> {
    a.exiger("flotte.modifier")?;
    let id = uuid_chemin(&id)?;
    let v = schema::valider(corps, &[c("cle", brut(1, 300))])?;
    vehicule_de_l_agence(&etat, a.agence_id, id).await?;
    let cle = v["cle"].as_str().unwrap_or_default();
    if !cle_appartient(cle, &["photo_vehicule"], moi.id) {
        return Err(Code::FichierInvalide.into());
    }
    let n: i32 =
        sqlx::query_scalar("SELECT count(*)::int FROM photos_vehicule WHERE vehicule_id = $1")
            .bind(id)
            .fetch_one(&etat.db)
            .await?;
    if n >= 12 {
        return Err(ErreurApi::avec_details(
            Code::RequeteInvalide,
            json!({ "raison": "12 photos maximum" }),
        ));
    }
    let (pid, ordre): (Uuid, i32) = sqlx::query_as(
        "INSERT INTO photos_vehicule (vehicule_id, url, ordre) VALUES ($1, $2, $3)
         RETURNING id, ordre",
    )
    .bind(id)
    .bind(cle)
    .bind(n)
    .fetch_one(&etat.db)
    .await?;
    Ok((
        StatusCode::CREATED,
        Json(
            json!({ "id": pid, "ordre": ordre, "url": etat.stockage.url_lecture(cle, UNE_HEURE) }),
        ),
    ))
}

async fn supprimer_photo(
    State(etat): State<Etat>,
    Agence(_, a): Agence,
    Path((id, photo)): Path<(String, String)>,
) -> Result<StatusCode, ErreurApi> {
    a.exiger("flotte.modifier")?;
    let (id, photo) = (uuid_chemin(&id)?, uuid_chemin(&photo)?);
    vehicule_de_l_agence(&etat, a.agence_id, id).await?;
    sqlx::query("DELETE FROM photos_vehicule WHERE id = $1 AND vehicule_id = $2")
        .bind(photo)
        .bind(id)
        .execute(&etat.db)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

// ---- Tarifs -----------------------------------------------------------------------------------

async fn tarifs(State(etat): State<Etat>, Agence(_, a): Agence) -> Result<Json<Value>, ErreurApi> {
    let lignes: Vec<(Value, Option<String>)> = sqlx::query_as(
        "SELECT to_jsonb(t), c.code FROM tarifs t
         LEFT JOIN categories_vehicule c ON c.id = t.categorie_id
         WHERE t.agence_id = $1",
    )
    .bind(a.agence_id)
    .fetch_all(&etat.db)
    .await?;
    Ok(Json(Value::Array(
        lignes
            .into_iter()
            .map(|(t, categorie)| {
                let mut t = ligne_json(t);
                t["categorie"] = json!(categorie);
                t
            })
            .collect(),
    )))
}

fn cles_supplements() -> &'static [&'static str] {
    static CLES: std::sync::LazyLock<Vec<&'static str>> = std::sync::LazyLock::new(|| {
        OPTIONS_RESERVABLES.iter().copied().chain(["livraison"]).collect()
    });
    &CLES
}

/// Supplément : `{ parJour?, forfait? }`, au moins l'un des deux.
fn supplement(ch: &mut crate::validation::Champs, nom: &str) -> Option<Value> {
    let v = ch.valeur(nom).cloned()?;
    let mut sous = crate::validation::Champs::avec_prefixe(v, format!("{}{nom}.", ch.prefixe()));
    let r = if sous.erreurs.is_empty() {
        schema::objet(
            &mut sous,
            &[c("parJour", T::Montant(false)).opt(), c("forfait", T::Montant(false)).opt()],
        )
    } else {
        None
    };
    if let Some(o) = &r
        && o.is_empty()
        && sous.erreurs.is_empty()
    {
        sous.erreurs.push(crate::validation::Detail {
            champ: format!("{}{nom}", ch.prefixe()),
            message: "validation.supplement".into(),
        });
    }
    let ok = sous.erreurs.is_empty();
    ch.erreurs.append(&mut sous.erreurs);
    if ok { r.map(Value::Object) } else { None }
}

fn schema_tarif() -> Vec<C> {
    vec![
        c("vehiculeId", T::Uuid).opt(),
        c("categorie", T::Choix(CATEGORIES_VEHICULE)).opt(),
        c("libelle", texte(0, 100)).opt(),
        c("prixJour", T::Montant(true)),
        c(
            "paliers",
            tableau(
                T::Objet(vec![
                    c("aPartirDeJours", T::Entier(2, 365)),
                    c("prixJour", T::Montant(true)),
                ]),
                10,
            ),
        )
        .defaut(json!([])),
        c("supplements", T::Dictionnaire(cles_supplements(), Box::new(T::Perso(supplement))))
            .defaut(json!({})),
        c("saisonDebut", T::Date).nul(),
        c("saisonFin", T::Date).nul(),
        c("caution", T::Montant(false)).defaut(json!(0)),
        c("actif", T::Booleen).defaut(json!(true)),
    ]
}

fn valider_tarif(corps: Value) -> Result<Map<String, Value>, ErreurApi> {
    valider_avec(corps, |ch| {
        let t = schema::objet(ch, &schema_tarif())?;
        let present = |k: &str| t.get(k).is_some_and(|v| !v.is_null());
        if present("vehiculeId") == present("categorie") {
            ch.erreur("vehiculeId", "validation.tarif_cible");
        }
        let (debut, fin) = (
            t.get("saisonDebut").and_then(Value::as_str),
            t.get("saisonFin").and_then(Value::as_str),
        );
        let saison_ok = match (debut, fin) {
            (None, None) => true,
            (Some(d), Some(f)) => f >= d,
            _ => false,
        };
        if !saison_ok {
            ch.erreur("saisonFin", "validation.saison");
        }
        Some(t)
    })
}

/// Valeurs à écrire : cible (véhicule ou catégorie) résolue, saison explicite.
async fn valeurs_tarif(
    etat: &Etat,
    agence: Uuid,
    mut t: Map<String, Value>,
) -> Result<Map<String, Value>, ErreurApi> {
    let vehicule = t.remove("vehiculeId").unwrap_or(Value::Null);
    if let Some(id) = vehicule.as_str().and_then(|v| Uuid::try_parse(v).ok()) {
        vehicule_de_l_agence(etat, agence, id).await?;
    }
    let categorie = match t.remove("categorie").as_ref().and_then(Value::as_str) {
        Some(code) => json!(id_categorie(etat, code).await?),
        None => Value::Null,
    };
    t.insert("agenceId".into(), json!(agence));
    t.insert("vehiculeId".into(), vehicule);
    t.insert("categorieId".into(), categorie);
    for k in ["saisonDebut", "saisonFin"] {
        t.entry(k).or_insert(Value::Null);
    }
    Ok(t)
}

async fn creer_tarif(
    State(etat): State<Etat>,
    Agence(moi, a): Agence,
    Corps(Brut(corps)): Corps<Brut>,
) -> Result<(StatusCode, Json<Value>), ErreurApi> {
    a.exiger("tarifs.modifier")?;
    let t = valider_tarif(corps)?;
    let v = valeurs_tarif(&etat, a.agence_id, t).await?;
    let tarif = table::inserer(&etat.db, "tarifs", &v).await?;
    let id = Uuid::try_parse(tarif["id"].as_str().unwrap_or_default()).unwrap_or_default();
    noter(
        &etat,
        "tarif.creer",
        "tarif",
        id,
        a.agence_id,
        moi.id,
        json!({
            "prixJour": tarif["prixJour"],
        }),
    )
    .await?;
    Ok((StatusCode::CREATED, Json(tarif)))
}

/// Modifier un tarif n'affecte jamais les réservations existantes (prix figé, règle 6.3.6).
async fn modifier_tarif(
    State(etat): State<Etat>,
    Agence(moi, a): Agence,
    Path(id): Path<String>,
    Corps(Brut(corps)): Corps<Brut>,
) -> Result<Json<Value>, ErreurApi> {
    a.exiger("tarifs.modifier")?;
    let id = uuid_chemin(&id)?;
    let t = valider_tarif(corps)?;
    let avant: Option<i32> =
        sqlx::query_scalar("SELECT prix_jour FROM tarifs WHERE id = $1 AND agence_id = $2")
            .bind(id)
            .bind(a.agence_id)
            .fetch_optional(&etat.db)
            .await?;
    let avant = avant.ok_or(ErreurApi::new(Code::Introuvable))?;
    let v = valeurs_tarif(&etat, a.agence_id, t).await?;
    let tarif = table::modifier(&etat.db, "tarifs", &Cible::de_agence(id, a.agence_id), &v)
        .await?
        .ok_or(ErreurApi::new(Code::Introuvable))?;
    noter(
        &etat,
        "tarif.modifier",
        "tarif",
        id,
        a.agence_id,
        moi.id,
        json!({
            "prixJourAvant": avant,
            "prixJourApres": tarif["prixJour"],
        }),
    )
    .await?;
    Ok(Json(tarif))
}

async fn supprimer_tarif(
    State(etat): State<Etat>,
    Agence(moi, a): Agence,
    Path(id): Path<String>,
) -> Result<StatusCode, ErreurApi> {
    a.exiger("tarifs.modifier")?;
    let id = uuid_chemin(&id)?;
    if !table::supprimer(&etat.db, "tarifs", &Cible::de_agence(id, a.agence_id)).await? {
        return Err(Code::Introuvable.into());
    }
    noter(&etat, "tarif.supprimer", "tarif", id, a.agence_id, moi.id, Value::Null).await?;
    Ok(StatusCode::NO_CONTENT)
}
