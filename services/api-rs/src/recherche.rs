//! Recherche publique (3.2), fiche véhicule et prix (3.3), page publique d'une agence.
//! Même contrat que `recherche.controller.ts` et `recherche.service.ts`.

use axum::{
    Json, Router,
    extract::{Path, State},
    routing::get,
};
use chrono::{DateTime, Duration as DureeChrono, Utc};
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::{Postgres, QueryBuilder};
use std::collections::HashMap;
use std::time::Duration;
use uuid::Uuid;

use crate::erreurs::{Code, ErreurApi};
use crate::etat::Etat;
use crate::regles::{
    self, DetailPrix, OPTIONS_RESERVABLES, STATUTS_BLOQUANTS_SQL, VehiculeTarife, calculer_prix,
    tarif_de_base, tarifs_par_vehicule,
};
use crate::validation::{Champs, Parametres, Valider};

pub fn routes() -> Router<Etat> {
    Router::new()
        .route("/recherche", get(rechercher))
        .route("/agences/page/{slug}", get(page_agence))
        .route("/vehicules/{id}", get(fiche))
        .route("/vehicules/{id}/prix", get(prix))
}

/// Durée des URL de photos publiques (1 h).
const PHOTO: Duration = Duration::from_secs(3600);

/// Identifiant de chemin (`ParseUUIDPipe` : 400 si ce n'est pas un UUID).
fn uuid_chemin(id: &str) -> Result<Uuid, ErreurApi> {
    Uuid::try_parse(id).map_err(|_| ErreurApi::new(Code::RequeteInvalide))
}

/// Première photo (URL signée) de chaque véhicule, dans l'ordre choisi par l'agence.
async fn photos_de(etat: &Etat, ids: &[Uuid]) -> Result<HashMap<Uuid, Vec<String>>, ErreurApi> {
    let mut par_vehicule: HashMap<Uuid, Vec<String>> = HashMap::new();
    if ids.is_empty() {
        return Ok(par_vehicule);
    }
    let photos: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT vehicule_id, url FROM photos_vehicule WHERE vehicule_id = ANY($1) ORDER BY ordre",
    )
    .bind(ids)
    .fetch_all(&etat.db)
    .await?;
    for (vehicule, cle) in photos {
        par_vehicule.entry(vehicule).or_default().push(etat.stockage.url_lecture(&cle, PHOTO));
    }
    Ok(par_vehicule)
}

/// Note moyenne (arrondie à 0,1) et nombre des avis publiés d'une agence.
async fn notes(etat: &Etat, agence: Uuid) -> Result<(Option<f64>, i32), ErreurApi> {
    Ok(sqlx::query_as(
        "SELECT round(avg(note)::numeric, 1)::float8, count(*)::int
         FROM avis WHERE agence_id = $1 AND statut = 'publie'",
    )
    .bind(agence)
    .fetch_one(&etat.db)
    .await?)
}

// ---- Recherche --------------------------------------------------------------------------------

/// Schéma `rechercheParams`.
struct RechercheParams {
    wilaya: Option<i64>,
    commune: Option<String>,
    point_retrait_id: Option<Uuid>,
    agence_id: Option<Uuid>,
    debut: DateTime<Utc>,
    fin: DateTime<Utc>,
    categorie: Option<String>,
    boite: Option<String>,
    carburant: Option<String>,
    places_min: Option<i64>,
    climatisation: bool,
    avec_chauffeur: bool,
    prix_max: Option<i64>,
    note_min: Option<f64>,
    position: Option<(f64, f64)>,
    tri: String,
    page: usize,
    par_page: usize,
}

impl Valider for RechercheParams {
    fn valider(c: &mut Champs) -> Option<Self> {
        let wilaya = c.nombre_optionnel("wilaya", 1.0, 58.0, true);
        let commune = c.texte_net_optionnel("commune", 0, 100);
        let point_retrait_id = c.uuid_optionnel("pointRetraitId");
        let agence_id = c.uuid_optionnel("agenceId");
        let debut = c.instant("debut");
        let fin = c.instant("fin");
        let categorie = c
            .choix_optionnel("categorie", &["citadine", "berline", "suv", "utilitaire", "minibus"]);
        let boite = c.choix_optionnel("boite", &["manuelle", "automatique"]);
        let carburant =
            c.choix_optionnel("carburant", &["essence", "diesel", "gpl", "hybride", "electrique"]);
        let places_min = c.nombre_optionnel("placesMin", 1.0, 60.0, true);
        let climatisation = c.booleen_requete("climatisation");
        let avec_chauffeur = c.booleen_requete("avecChauffeur");
        let prix_max = c.nombre_optionnel("prixMax", 1.0, f64::MAX, true);
        let note_min = c.nombre_optionnel("noteMin", 1.0, 5.0, false);
        let lat = c.nombre_optionnel("lat", -90.0, 90.0, false);
        let lon = c.nombre_optionnel("lon", -180.0, 180.0, false);
        let tri = c.choix_optionnel("tri", &["prix", "note", "distance"]);
        let page = c.nombre_optionnel("page", 1.0, f64::MAX, true);
        let par_page = c.nombre_optionnel("parPage", 1.0, 100.0, true);
        let (debut, fin) = (debut?, fin?);
        c.verifier(fin > debut, "fin", "validation.fin_avant_debut");
        let (lat, lon) = (lat?, lon?);
        Some(RechercheParams {
            wilaya: wilaya?.map(|n| n as i64),
            commune: commune?.filter(|c| !c.is_empty()),
            point_retrait_id: point_retrait_id?,
            agence_id: agence_id?,
            debut,
            fin,
            categorie: categorie?,
            boite: boite?,
            carburant: carburant?,
            places_min: places_min?.map(|n| n as i64),
            climatisation: climatisation?,
            avec_chauffeur: avec_chauffeur?,
            prix_max: prix_max?.map(|n| n as i64),
            note_min: note_min?,
            position: lat.zip(lon),
            tri: tri?.unwrap_or_else(|| "prix".into()),
            page: page?.map_or(1, |n| n as usize),
            par_page: par_page?.map_or(20, |n| n as usize),
        })
    }
}

#[derive(sqlx::FromRow)]
struct LigneRecherche {
    id: Uuid,
    agence_id: Uuid,
    categorie_id: Uuid,
    categorie: String,
    marque: String,
    modele: String,
    annee: i16,
    boite: String,
    carburant: String,
    places: i16,
    options: Value,
    km_inclus_par_jour: Option<i32>,
    raison_sociale: String,
    score: i32,
    slug: Option<String>,
    note_moyenne: Option<f64>,
    nombre_avis: i32,
    politique_annulation: String,
    point_id: Uuid,
    point_nom: String,
    commune: String,
    point_adresse: String,
    lat: Option<f64>,
    lon: Option<f64>,
    distance_m: Option<f64>,
}

/// Recherche (3.2) : seuls les véhicules réellement disponibles sur toute la période (battement
/// de l'agence compris) et publiés par une agence validée s'affichent.
async fn rechercher(
    State(etat): State<Etat>,
    Parametres(p): Parametres<RechercheParams>,
) -> Result<Json<Value>, ErreurApi> {
    let mut q: QueryBuilder<Postgres> = QueryBuilder::new(
        "SELECT v.id, v.agence_id, v.categorie_id, c.code AS categorie, v.marque, v.modele, v.annee,
                v.boite::text AS boite, v.carburant::text AS carburant, v.places, v.options,
                v.km_inclus_par_jour, a.raison_sociale, a.score, a.slug,
                (SELECT round(avg(av.note)::numeric, 1)::float8 FROM avis av
                  WHERE av.agence_id = a.id AND av.statut = 'publie') AS note_moyenne,
                (SELECT count(*)::int FROM avis av
                  WHERE av.agence_id = a.id AND av.statut = 'publie') AS nombre_avis,
                a.politique_annulation::text AS politique_annulation,
                pr.id AS point_id, pr.nom AS point_nom, pr.commune, pr.adresse AS point_adresse,
                ST_Y(pr.position::geometry) AS lat, ST_X(pr.position::geometry) AS lon, ",
    );
    match p.position {
        Some((lat, lon)) => {
            q.push("ST_Distance(pr.position, ST_SetSRID(ST_MakePoint(")
                .push_bind(lon)
                .push(", ")
                .push_bind(lat)
                .push("), 4326)::geography)");
        }
        None => {
            q.push("NULL::float8");
        }
    }
    q.push(
        " AS distance_m
         FROM vehicules v
         JOIN agences a ON a.id = v.agence_id
         JOIN points_retrait pr ON pr.id = v.point_retrait_id
         JOIN categories_vehicule c ON c.id = v.categorie_id
         WHERE a.statut = 'validee' AND v.visible_plateforme
           AND v.statut IN ('disponible', 'loue') AND pr.actif",
    );
    if let Some(w) = p.wilaya {
        q.push(" AND pr.wilaya = ").push_bind(w as i16);
    }
    if let Some(commune) = &p.commune {
        q.push(" AND pr.commune ILIKE ").push_bind(commune.clone());
    }
    if let Some(id) = p.point_retrait_id {
        q.push(" AND pr.id = ").push_bind(id);
    }
    if let Some(id) = p.agence_id {
        q.push(" AND a.id = ").push_bind(id);
    }
    if let Some(cat) = &p.categorie {
        q.push(" AND c.code = ").push_bind(cat.clone());
    }
    if let Some(b) = &p.boite {
        q.push(" AND v.boite::text = ").push_bind(b.clone());
    }
    if let Some(cb) = &p.carburant {
        q.push(" AND v.carburant::text = ").push_bind(cb.clone());
    }
    if let Some(n) = p.places_min {
        q.push(" AND v.places >= ").push_bind(n as i16);
    }
    if p.climatisation {
        q.push(" AND coalesce((v.options->>'climatisation')::boolean, false)");
    }
    if p.avec_chauffeur {
        q.push(" AND coalesce((v.options->>'avecChauffeur')::boolean, false)");
    }
    q.push(format!(
        " AND NOT EXISTS (SELECT 1 FROM reservations r WHERE r.vehicule_id = v.id
            AND r.statut IN {STATUTS_BLOQUANTS_SQL} AND r.periode && tstzrange("
    ))
    .push_bind(p.debut)
    .push(", ")
    .push_bind(p.fin)
    .push(" + make_interval(mins => a.battement_minutes), '[)'))");
    let lignes: Vec<LigneRecherche> = q.build_query_as().fetch_all(&etat.db).await?;

    let vehicules: Vec<VehiculeTarife> = lignes
        .iter()
        .map(|l| VehiculeTarife { id: l.id, agence_id: l.agence_id, categorie_id: l.categorie_id })
        .collect();
    let tarifs = tarifs_par_vehicule(&etat.db, &vehicules).await?;
    let jours =
        regles::jours_factures(p.debut, p.fin).ok_or(ErreurApi::new(Code::DatesInvalides))?;
    let mut resultats: Vec<(LigneRecherche, DetailPrix)> = lignes
        .into_iter()
        .filter_map(|l| {
            // Véhicule sans tarif applicable : non réservable en ligne.
            let prix = calculer_prix(p.debut, p.fin, tarifs.get(&l.id)?, &[], false, 0).ok()?;
            if p.prix_max.is_some_and(|m| prix.total > m) {
                return None;
            }
            if p.note_min.is_some_and(|m| l.note_moyenne.unwrap_or(0.0) < m) {
                return None;
            }
            Some((l, prix))
        })
        .collect();

    match p.tri.as_str() {
        // Note des avis publiés, puis score de fiabilité de l'agence, puis prix.
        "note" => resultats.sort_by(|(x, px), (y, py)| {
            y.note_moyenne
                .unwrap_or(0.0)
                .total_cmp(&x.note_moyenne.unwrap_or(0.0))
                .then(y.score.cmp(&x.score))
                .then(px.total.cmp(&py.total))
        }),
        "distance" => resultats.sort_by(|(x, _), (y, _)| {
            x.distance_m.unwrap_or(f64::INFINITY).total_cmp(&y.distance_m.unwrap_or(f64::INFINITY))
        }),
        _ => resultats.sort_by_key(|(_, prix)| prix.total),
    }
    let total = resultats.len();
    let page: Vec<(LigneRecherche, DetailPrix)> =
        resultats.into_iter().skip((p.page - 1) * p.par_page).take(p.par_page).collect();
    let photos = photos_de(&etat, &page.iter().map(|(l, _)| l.id).collect::<Vec<_>>()).await?;

    Ok(Json(json!({
        "total": total,
        "page": p.page,
        "parPage": p.par_page,
        "jours": jours,
        "resultats": page.into_iter().map(|(l, prix)| json!({
            "id": l.id,
            "marque": l.marque,
            "modele": l.modele,
            "annee": l.annee,
            "categorie": l.categorie,
            "boite": l.boite,
            "carburant": l.carburant,
            "places": l.places,
            "options": l.options,
            "kmInclusParJour": l.km_inclus_par_jour,
            "photo": photos.get(&l.id).and_then(|p| p.first()),
            "prix": {
                "total": prix.total,
                "parJour": prix.prix_jour_applique,
                "jours": prix.jours,
                "caution": prix.caution,
            },
            "agence": {
                "id": l.agence_id,
                "raisonSociale": l.raison_sociale,
                "score": l.score,
                "slug": l.slug,
                "noteMoyenne": l.note_moyenne,
                "nombreAvis": l.nombre_avis,
                "politiqueAnnulation": l.politique_annulation,
            },
            "pointRetrait": {
                "id": l.point_id,
                "nom": l.point_nom,
                "commune": l.commune,
                "adresse": l.point_adresse,
                "lat": l.lat,
                "lon": l.lon,
                "distanceKm": l.distance_m.map(|d| (d / 100.0 + 0.5).floor() / 10.0),
            },
        })).collect::<Vec<_>>(),
    })))
}

// ---- Page publique d'une agence ---------------------------------------------------------------

#[derive(Serialize, sqlx::FromRow)]
struct PointPublic {
    id: Uuid,
    nom: String,
    adresse: String,
    commune: String,
    horaires: Value,
    lat: Option<f64>,
    lon: Option<f64>,
}

#[derive(sqlx::FromRow)]
struct AgencePublique {
    id: Uuid,
    slug: Option<String>,
    raison_sociale: String,
    adresse: String,
    wilaya: i16,
    telephone: String,
    logo_url: Option<String>,
    photos: Value,
    politique_annulation: String,
    confirmation_instantanee: bool,
}

#[derive(sqlx::FromRow)]
struct VehiculeFlotte {
    id: Uuid,
    categorie_id: Uuid,
    marque: String,
    modele: String,
    annee: i16,
    categorie: String,
    boite: String,
    carburant: String,
    places: i16,
    km_inclus_par_jour: Option<i32>,
}

/// Page publique d'une agence (lien à partager sur Facebook / WhatsApp).
async fn page_agence(
    State(etat): State<Etat>,
    Path(slug): Path<String>,
) -> Result<Json<Value>, ErreurApi> {
    let slug_valide = (3..=80).contains(&slug.len())
        && slug.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if !slug_valide {
        return Err(Code::Introuvable.into());
    }
    let a: AgencePublique = sqlx::query_as(
        "SELECT id, slug, raison_sociale, adresse, wilaya, telephone, logo_url, photos,
                politique_annulation::text AS politique_annulation, confirmation_instantanee
         FROM agences WHERE slug = $1 AND statut = 'validee'",
    )
    .bind(&slug)
    .fetch_optional(&etat.db)
    .await?
    .ok_or(ErreurApi::new(Code::Introuvable))?;
    let points: Vec<PointPublic> = sqlx::query_as(
        "SELECT id, nom, adresse, commune, horaires,
                ST_Y(position::geometry) AS lat, ST_X(position::geometry) AS lon
         FROM points_retrait WHERE agence_id = $1 AND actif ORDER BY created_at",
    )
    .bind(a.id)
    .fetch_all(&etat.db)
    .await?;
    let flotte: Vec<VehiculeFlotte> = sqlx::query_as(
        "SELECT v.id, v.categorie_id, v.marque, v.modele, v.annee, c.code AS categorie,
                v.boite::text AS boite, v.carburant::text AS carburant, v.places,
                v.km_inclus_par_jour
         FROM vehicules v JOIN categories_vehicule c ON c.id = v.categorie_id
         WHERE v.agence_id = $1 AND v.visible_plateforme AND v.statut <> 'hors_service'
         ORDER BY c.ordre",
    )
    .bind(a.id)
    .fetch_all(&etat.db)
    .await?;
    let ids: Vec<Uuid> = flotte.iter().map(|v| v.id).collect();
    let photos = photos_de(&etat, &ids).await?;
    let a_tarifer: Vec<VehiculeTarife> = flotte
        .iter()
        .map(|v| VehiculeTarife { id: v.id, agence_id: a.id, categorie_id: v.categorie_id })
        .collect();
    let tarifs = tarifs_par_vehicule(&etat.db, &a_tarifer).await?;
    let (note_moyenne, nombre_avis) = notes(&etat, a.id).await?;
    let premiere_photo = a.photos.get(0).and_then(Value::as_str).filter(|c| !c.is_empty());

    Ok(Json(json!({
        "id": a.id,
        "slug": a.slug,
        "raisonSociale": a.raison_sociale,
        "adresse": a.adresse,
        "wilaya": a.wilaya,
        "telephone": a.telephone,
        "logo": a.logo_url.filter(|c| !c.is_empty()).map(|c| etat.stockage.url_lecture(&c, PHOTO)),
        "photo": premiere_photo.map(|c| etat.stockage.url_lecture(c, PHOTO)),
        "politiqueAnnulation": a.politique_annulation,
        "confirmationInstantanee": a.confirmation_instantanee,
        "noteMoyenne": note_moyenne,
        "nombreAvis": nombre_avis,
        "points": points,
        "vehicules": flotte.iter().map(|v| json!({
            "id": v.id,
            "marque": v.marque,
            "modele": v.modele,
            "annee": v.annee,
            "categorie": v.categorie,
            "boite": v.boite,
            "carburant": v.carburant,
            "places": v.places,
            "kmInclusParJour": v.km_inclus_par_jour,
            "photo": photos.get(&v.id).and_then(|p| p.first()),
            "prixJour": tarifs.get(&v.id).and_then(|t| tarif_de_base(t)).map(|t| t.prix_jour),
        })).collect::<Vec<_>>(),
    })))
}

// ---- Fiche véhicule ---------------------------------------------------------------------------

#[derive(sqlx::FromRow)]
struct LigneFiche {
    id: Uuid,
    agence_id: Uuid,
    categorie_id: Uuid,
    marque: String,
    modele: String,
    annee: i16,
    categorie: String,
    boite: String,
    carburant: String,
    places: i16,
    options: Value,
    km_inclus_par_jour: Option<i32>,
    age_minimum: i16,
    anciennete_min_permis_annees: i16,
    politique_annulation: String,
    confirmation_instantanee: bool,
    battement_minutes: i32,
    raison_sociale: String,
    agence_adresse: String,
    wilaya: i16,
    telephone: String,
    score: i32,
    slug: Option<String>,
    point_id: Uuid,
    point_nom: String,
    point_adresse: String,
    commune: String,
    horaires: Value,
    lat: Option<f64>,
    lon: Option<f64>,
}

/// Véhicule visible d'une agence validée, avec son agence et son point de retrait.
async fn vehicule_public(etat: &Etat, id: Uuid) -> Result<LigneFiche, ErreurApi> {
    sqlx::query_as(
        "SELECT v.id, v.agence_id, v.categorie_id, v.marque, v.modele, v.annee, c.code AS categorie,
                v.boite::text AS boite, v.carburant::text AS carburant, v.places, v.options,
                v.km_inclus_par_jour, a.age_minimum, a.anciennete_min_permis_annees,
                a.politique_annulation::text AS politique_annulation, a.confirmation_instantanee,
                a.battement_minutes, a.raison_sociale, a.adresse AS agence_adresse, a.wilaya,
                a.telephone, a.score, a.slug,
                p.id AS point_id, p.nom AS point_nom, p.adresse AS point_adresse, p.commune,
                p.horaires, ST_Y(p.position::geometry) AS lat, ST_X(p.position::geometry) AS lon
         FROM vehicules v
         JOIN agences a ON a.id = v.agence_id
         JOIN points_retrait p ON p.id = v.point_retrait_id
         JOIN categories_vehicule c ON c.id = v.categorie_id
         WHERE v.id = $1 AND a.statut = 'validee' AND v.visible_plateforme",
    )
    .bind(id)
    .fetch_optional(&etat.db)
    .await?
    .ok_or(ErreurApi::new(Code::Introuvable))
}

/// Fiche véhicule publique (3.3).
async fn fiche(State(etat): State<Etat>, Path(id): Path<String>) -> Result<Json<Value>, ErreurApi> {
    let id = uuid_chemin(&id)?;
    let l = vehicule_public(&etat, id).await?;
    let tarifs = tarifs_par_vehicule(
        &etat.db,
        &[VehiculeTarife { id: l.id, agence_id: l.agence_id, categorie_id: l.categorie_id }],
    )
    .await?
    .remove(&l.id)
    .unwrap_or_default();
    let points: Vec<(Uuid, String, String, String)> = sqlx::query_as(
        "SELECT id, nom, adresse, commune FROM points_retrait
         WHERE agence_id = $1 AND actif ORDER BY created_at",
    )
    .bind(l.agence_id)
    .fetch_all(&etat.db)
    .await?;
    let (note_moyenne, nombre_avis) = notes(&etat, l.agence_id).await?;
    let photos = photos_de(&etat, &[l.id]).await?.remove(&l.id).unwrap_or_default();

    Ok(Json(json!({
        "id": l.id,
        "marque": l.marque,
        "modele": l.modele,
        "annee": l.annee,
        "categorie": l.categorie,
        "boite": l.boite,
        "carburant": l.carburant,
        "places": l.places,
        "options": l.options,
        "kmInclusParJour": l.km_inclus_par_jour,
        "photos": photos,
        "tarif": tarif_de_base(&tarifs).map(|t| json!({
            "prixJour": t.prix_jour,
            "paliers": t.paliers,
            "supplements": t.supplements,
            "caution": t.caution,
        })),
        "conditions": {
            "ageMinimum": l.age_minimum,
            "ancienneteMinPermisAnnees": l.anciennete_min_permis_annees,
            "politiqueAnnulation": l.politique_annulation,
            "confirmationInstantanee": l.confirmation_instantanee,
        },
        "agence": {
            "id": l.agence_id,
            "raisonSociale": l.raison_sociale,
            "adresse": l.agence_adresse,
            "wilaya": l.wilaya,
            "telephone": l.telephone,
            "score": l.score,
            "slug": l.slug,
            "noteMoyenne": note_moyenne,
            "nombreAvis": nombre_avis,
        },
        "pointRetrait": {
            "id": l.point_id,
            "nom": l.point_nom,
            "adresse": l.point_adresse,
            "commune": l.commune,
            "horaires": l.horaires,
            "lat": l.lat,
            "lon": l.lon,
        },
        "pointsRetraitAgence": points.into_iter().map(|(id, nom, adresse, commune)| json!({
            "id": id, "nom": nom, "adresse": adresse, "commune": commune,
        })).collect::<Vec<_>>(),
    })))
}

// ---- Prix et disponibilité --------------------------------------------------------------------

/// Période, options (liste ou texte séparé par des virgules) et livraison.
struct PrixParams {
    debut: DateTime<Utc>,
    fin: DateTime<Utc>,
    options: Vec<String>,
    livraison: bool,
}

impl Valider for PrixParams {
    fn valider(c: &mut Champs) -> Option<Self> {
        let debut = c.instant("debut");
        let fin = c.instant("fin");
        let options = c.liste_choix("options", OPTIONS_RESERVABLES);
        let livraison = c.choix_optionnel("livraison", &["true", "false"]);
        let (debut, fin) = (debut?, fin?);
        c.verifier(fin > debut, "fin", "validation.fin_avant_debut");
        Some(PrixParams {
            debut,
            fin,
            options: options?,
            livraison: livraison?.as_deref() == Some("true"),
        })
    }
}

/// Vrai si le véhicule est libre sur [debut, fin + battement) (même règle que la contrainte SQL).
pub async fn est_disponible(
    etat: &Etat,
    vehicule: Uuid,
    debut: DateTime<Utc>,
    fin: DateTime<Utc>,
    battement_minutes: i64,
) -> Result<bool, ErreurApi> {
    let conflit: Option<Uuid> = sqlx::query_scalar(&format!(
        "SELECT id FROM reservations
         WHERE vehicule_id = $1 AND statut IN {STATUTS_BLOQUANTS_SQL}
           AND periode && tstzrange($2, $3, '[)') LIMIT 1"
    ))
    .bind(vehicule)
    .bind(debut)
    .bind(fin + DureeChrono::minutes(battement_minutes))
    .fetch_optional(&etat.db)
    .await?;
    Ok(conflit.is_none())
}

/// Prix détaillé et disponibilité pour une période (3.3).
async fn prix(
    State(etat): State<Etat>,
    Path(id): Path<String>,
    Parametres(q): Parametres<PrixParams>,
) -> Result<Json<Value>, ErreurApi> {
    let id = uuid_chemin(&id)?;
    let l = vehicule_public(&etat, id).await?;
    let tarifs = tarifs_par_vehicule(
        &etat.db,
        &[VehiculeTarife { id: l.id, agence_id: l.agence_id, categorie_id: l.categorie_id }],
    )
    .await?
    .remove(&l.id)
    .unwrap_or_default();
    let detail = calculer_prix(q.debut, q.fin, &tarifs, &q.options, q.livraison, 0)?;
    let disponible =
        est_disponible(&etat, l.id, q.debut, q.fin, l.battement_minutes.into()).await?;
    let mut corps = serde_json::to_value(detail).map_err(ErreurApi::interne)?;
    corps["disponible"] = Value::Bool(disponible);
    Ok(Json(corps))
}
