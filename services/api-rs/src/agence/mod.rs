//! Agence (partie 5) : inscription, paramètres, tableau de bord, planning, points de retrait,
//! équipe, journal et clients, comme `agence.controller.ts`. Flotte, tarifs et entretiens sont
//! dans les sous-modules.

pub mod caisse;
pub mod entreprises;
pub mod entretiens;
pub mod finances;
pub mod flotte;

use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::{get, patch, post},
};
use chrono::{Datelike, Duration, NaiveDate, Utc};
use rand::Rng;
use regex::Regex;
use serde_json::{Map, Value, json};
use std::sync::LazyLock;
use uuid::Uuid;

use crate::auth::garde::{Agence, Connecte};
use crate::erreurs::{Code, ErreurApi};
use crate::etat::{Etat, ligne_json};
use crate::journal::{self, Entree};
use crate::regles::{date_alger, fuseau_alger};
use crate::reservations::client::{Periode, uuid_chemin};
use crate::schema::{self, C, T, brut, c, partiel, tableau, texte};
use crate::stockage::{LECTURE_COURTE, cle_appartient};
use crate::table::{self, Cible};
use crate::validation::{Brut, Champs, Corps, Parametres, Valider};

pub fn routes() -> Router<Etat> {
    Router::new()
        .route("/agences", post(inscrire))
        .route("/agence", get(infos))
        .route("/agence/parametres", patch(parametres))
        .route("/agence/tableau-de-bord", get(tableau_de_bord))
        .route("/agence/planning", get(planning))
        .route("/agence/points-retrait", get(points).post(creer_point))
        .route("/agence/points-retrait/{id}", patch(modifier_point).delete(desactiver_point))
        .route("/agence/membres", get(membres).post(ajouter_membre))
        .route("/agence/membres/{id}", patch(modifier_membre))
        .route("/agence/journal", get(journal_agence))
        .route("/agence/clients", get(clients))
        .route("/agence/clients/{id}", get(client).patch(modifier_client))
        .route("/agence/reservations/{id}/documents-client", get(documents_client))
        .merge(flotte::routes())
        .merge(entretiens::routes())
        .merge(caisse::routes())
        .merge(finances::routes())
        .merge(entreprises::routes())
}

/// Journalise une action de l'agence.
pub async fn noter(
    etat: &Etat,
    action: &str,
    entite: &str,
    entite_id: Uuid,
    agence: Uuid,
    auteur: Uuid,
    details: Value,
) -> Result<(), ErreurApi> {
    journal::noter(
        &etat.db,
        Entree {
            action,
            entite,
            entite_id: Some(entite_id),
            agence_id: Some(agence),
            utilisateur_id: Some(auteur),
            details,
        },
    )
    .await
}

/// Ligne JSON d'une requête qui renvoie une colonne jsonb, ou INTROUVABLE.
pub fn ou_introuvable(v: Option<Value>) -> Result<Json<Value>, ErreurApi> {
    v.map(Json).ok_or(ErreurApi::new(Code::Introuvable))
}

// ---- Inscription et paramètres ----------------------------------------------------------------

static NIF: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\d{15,20}$").unwrap());

pub fn nif() -> T {
    T::Texte {
        min: 0,
        max: 20,
        net: true,
        majuscules: false,
        vide_nul: false,
        motif: Some((&NIF, "validation.nif")),
    }
}

fn schema_inscription() -> Vec<C> {
    vec![
        c("raisonSociale", texte(2, 200)),
        c("nif", nif()),
        c("registreCommerce", texte(5, 50)),
        c("agrement", texte(0, 50)).opt(),
        c("wilaya", T::Entier(1, 58)),
        c("adresse", texte(5, 300)),
        c("telephone", T::Telephone),
        c("email", T::Email).opt(),
        c("justificatifs", tableau(brut(1, usize::MAX), 10)).defaut(json!([])),
        c("photos", tableau(brut(1, usize::MAX), 10)).defaut(json!([])),
    ]
}

/// Slug d'URL lisible (`creerSlug`) : « Yemma Gouraya » → « yemma-gouraya-3fa2 ».
pub fn creer_slug(nom: &str, suffixe: &str) -> String {
    let sans_accents: String = nom
        .chars()
        .map(|ch| match ch {
            'à' | 'â' | 'ä' | 'á' | 'ã' | 'À' | 'Â' | 'Ä' | 'Á' => 'a',
            'é' | 'è' | 'ê' | 'ë' | 'É' | 'È' | 'Ê' | 'Ë' => 'e',
            'î' | 'ï' | 'í' | 'Î' | 'Ï' => 'i',
            'ô' | 'ö' | 'ó' | 'Ô' | 'Ö' => 'o',
            'ù' | 'û' | 'ü' | 'ú' | 'Ù' | 'Û' | 'Ü' => 'u',
            'ç' | 'Ç' => 'c',
            'ñ' => 'n',
            _ => ch,
        })
        .collect::<String>()
        .to_lowercase();
    let mut base = String::new();
    for ch in sans_accents.chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() {
            base.push(ch);
        } else if !base.ends_with('-') {
            base.push('-');
        }
    }
    let base: String = base.trim_matches('-').chars().take(60).collect();
    let base = if base.is_empty() { "agence".to_string() } else { base };
    if suffixe.is_empty() { base } else { format!("{base}-{suffixe}") }
}

/// Inscription d'une agence (4.1) : l'utilisateur devient gérant ; l'agence n'apparaît sur la
/// marketplace qu'après validation par l'admin.
async fn inscrire(
    State(etat): State<Etat>,
    Connecte(moi): Connecte,
    Corps(Brut(corps)): Corps<Brut>,
) -> Result<(StatusCode, Json<Value>), ErreurApi> {
    let mut v = schema::valider(corps, &schema_inscription())?;
    let cles = |champ: &str| -> Vec<String> {
        v[champ]
            .as_array()
            .map(|l| l.iter().filter_map(|x| x.as_str().map(String::from)).collect())
            .unwrap_or_default()
    };
    // Le gérant ne peut référencer que ses propres fichiers.
    if !cles("justificatifs").iter().all(|k| cle_appartient(k, &["justificatif_agence"], moi.id))
        || !cles("photos").iter().all(|k| cle_appartient(k, &["photo_vehicule", "logo"], moi.id))
    {
        return Err(Code::FichierInvalide.into());
    }
    let suffixe = hex::encode(rand::thread_rng().r#gen::<[u8; 2]>());
    let slug = creer_slug(v["raisonSociale"].as_str().unwrap_or(""), &suffixe);
    v.insert("statut".into(), json!("en_attente"));
    v.insert("slug".into(), json!(slug));
    let mut tx = etat.db.begin().await?;
    let cols: Vec<String> = v.keys().map(|k| format!("\"{}\"", table::colonne(k))).collect();
    let cols = cols.join(", ");
    let agence: Value = sqlx::query_scalar(&format!(
        "INSERT INTO agences AS t ({cols}) SELECT {cols} FROM jsonb_populate_record(NULL::agences, $1)
         RETURNING to_jsonb(t)"
    ))
    .bind(Value::Object(v.iter().map(|(k, x)| (table::colonne(k), x.clone())).collect()))
    .fetch_one(&mut *tx)
    .await?;
    let agence = ligne_json(agence);
    let id: Uuid = serde_json::from_value(agence["id"].clone()).map_err(ErreurApi::interne)?;
    sqlx::query(
        "INSERT INTO membres_agence (agence_id, utilisateur_id, role) VALUES ($1, $2, 'gerant')",
    )
    .bind(id)
    .bind(moi.id)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO points_retrait (agence_id, nom, adresse, wilaya, commune)
         VALUES ($1, 'Agence principale', $2, $3, '')",
    )
    .bind(id)
    .bind(v["adresse"].as_str())
    .bind(v["wilaya"].as_i64().map(|w| w as i16))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(agence)))
}

async fn infos(State(etat): State<Etat>, Agence(_, a): Agence) -> Result<Json<Value>, ErreurApi> {
    let brut: Value = sqlx::query_scalar("SELECT to_jsonb(t) FROM agences t WHERE id = $1")
        .bind(a.agence_id)
        .fetch_one(&etat.db)
        .await?;
    let mut agence = ligne_json(brut);
    agence["monRole"] = json!(a.role);
    agence["mesPermissions"] = json!(a.permissions);
    Ok(Json(agence))
}

fn schema_parametres() -> Vec<C> {
    vec![
        c("battementMinutes", T::Entier(0, 1440)).opt(),
        c("confirmationInstantanee", T::Booleen).opt(),
        c("politiqueAnnulation", T::Choix(&["souple", "moderee", "stricte"])).opt(),
        c("ageMinimum", T::Entier(18, 99)).opt(),
        c("ancienneteMinPermisAnnees", T::Entier(0, 20)).opt(),
        c("prixKmSupplementaire", T::Montant(false)).opt(),
        c("prixHuitiemeCarburant", T::Montant(false)).opt(),
        c("logoUrl", brut(0, 300)).nul(),
        c("telephone", T::Telephone).opt(),
        c("adresse", texte(5, 300)).opt(),
    ]
}

async fn parametres(
    State(etat): State<Etat>,
    Agence(moi, a): Agence,
    Corps(Brut(corps)): Corps<Brut>,
) -> Result<Json<Value>, ErreurApi> {
    a.exiger("gerant")?;
    let v = schema::valider(corps, &schema_parametres())?;
    // Nouveau logo : uniquement un fichier téléversé par ce gérant (garder l'actuel est permis).
    if let Some(logo) = v.get("logoUrl").and_then(Value::as_str).filter(|l| !l.is_empty())
        && !cle_appartient(logo, &["logo"], moi.id)
    {
        let actuel: Option<String> =
            sqlx::query_scalar("SELECT logo_url FROM agences WHERE id = $1")
                .bind(a.agence_id)
                .fetch_one(&etat.db)
                .await?;
        if actuel.as_deref() != Some(logo) {
            return Err(Code::FichierInvalide.into());
        }
    }
    let agence =
        table::modifier(&etat.db, "agences", &Cible { id: a.agence_id, agence: None }, &v).await?;
    noter(&etat, "agence.parametres", "agence", a.agence_id, a.agence_id, moi.id, Value::Object(v))
        .await?;
    ou_introuvable(agence)
}

// ---- Tableau de bord et planning --------------------------------------------------------------

/// Minuit à Alger le jour donné.
pub fn minuit_alger(d: NaiveDate) -> chrono::DateTime<Utc> {
    d.and_hms_opt(0, 0, 0).unwrap().and_local_timezone(fuseau_alger()).unwrap().to_utc()
}

const LIGNE_DU_JOUR: &str = "SELECT jsonb_build_object(
        'id', r.id, 'code', r.code, 'statut', r.statut, 'origine', r.origine,
        'debut', r.debut, 'fin', r.fin, 'expireLe', r.expire_le,
        'vehicule', v.marque || ' ' || v.modele, 'immatriculation', v.immatriculation,
        'client', nullif(trim(coalesce(u.prenom, '') || ' ' || coalesce(u.nom, '')), ''),
        'telephone', coalesce(u.telephone, u.telephone_contact))
     FROM reservations r
     JOIN vehicules v ON v.id = r.vehicule_id
     LEFT JOIN utilisateurs u ON u.id = r.client_id
     WHERE r.agence_id = $1 AND r.origine <> 'blocage' AND ";

/// Tableau de bord du jour (4.2).
async fn tableau_de_bord(
    State(etat): State<Etat>,
    Agence(_, a): Agence,
) -> Result<Json<Value>, ErreurApi> {
    let maintenant = Utc::now();
    let aujourdhui = date_alger(maintenant);
    let debut_jour = minuit_alger(aujourdhui);
    let fin_jour = debut_jour + Duration::days(1);
    let premier = aujourdhui.with_day(1).unwrap();
    let debut_mois = minuit_alger(premier);
    let fin_mois = minuit_alger(crate::regles_entretien::ajouter_mois(premier, 1));

    let liste = |condition: &str| {
        let requete = format!("{LIGNE_DU_JOUR}{condition} ORDER BY r.debut");
        let db = etat.db.clone();
        async move {
            let lignes: Vec<Value> = sqlx::query_scalar(&requete)
                .bind(a.agence_id)
                .bind(debut_jour)
                .bind(fin_jour)
                .bind(maintenant)
                .fetch_all(&db)
                .await?;
            Ok::<Value, ErreurApi>(Value::Array(lignes.into_iter().map(ligne_json).collect()))
        }
    };
    let (departs, retours, en_attente, retards) = tokio::try_join!(
        liste("r.statut = 'confirmee' AND r.debut >= $2 AND r.debut < $3 AND $4 IS NOT NULL"),
        liste("r.statut = 'en_cours' AND r.fin >= $2 AND r.fin < $3 AND $4 IS NOT NULL"),
        liste(
            "r.statut = 'en_attente_agence' AND $2::timestamptz IS NOT NULL AND $3::timestamptz IS NOT NULL AND $4::timestamptz IS NOT NULL"
        ),
        liste(
            "r.statut = 'en_cours' AND r.fin < $4 AND $2::timestamptz IS NOT NULL AND $3::timestamptz IS NOT NULL"
        ),
    )?;

    let (vehicules, secondes): (i32, f64) = sqlx::query_as(
        "SELECT count(*)::int,
                coalesce(sum(extract(epoch FROM (
                  SELECT sum(upper(r.periode * tstzrange($2, $3)) - lower(r.periode * tstzrange($2, $3)))
                  FROM reservations r
                  WHERE r.vehicule_id = v.id AND r.origine <> 'blocage'
                    AND r.statut IN ('confirmee', 'en_cours', 'terminee')
                    AND r.periode && tstzrange($2, $3)
                ))), 0)::float8
         FROM vehicules v WHERE v.agence_id = $1 AND v.statut <> 'hors_service'",
    )
    .bind(a.agence_id)
    .bind(debut_mois)
    .bind(fin_mois)
    .fetch_one(&etat.db)
    .await?;
    let secondes_mois = (fin_mois - debut_mois).num_seconds() as f64;
    let ca: Vec<(String, i32, i32)> = sqlx::query_as(
        "SELECT origine::text, coalesce(sum(prix_total), 0)::int, count(*)::int FROM reservations
         WHERE agence_id = $1 AND statut IN ('confirmee', 'en_cours', 'terminee')
           AND debut >= $2 AND debut < $3
         GROUP BY origine",
    )
    .bind(a.agence_id)
    .bind(debut_mois)
    .bind(fin_mois)
    .fetch_all(&etat.db)
    .await?;
    let total: i64 = ca.iter().map(|l| i64::from(l.1)).sum();
    let en_ligne = ca.iter().find(|l| l.0 == "plateforme").map_or(0, |l| i64::from(l.1));
    let pourmille = |x: f64| (x * 1000.0 + 0.5).floor() / 10.0;
    Ok(Json(json!({
        "date": aujourdhui,
        "departs": departs,
        "retours": retours,
        "enAttente": en_attente,
        "retards": retards,
        "tauxOccupation": if vehicules > 0 {
            pourmille(secondes / (f64::from(vehicules) * secondes_mois))
        } else { 0.0 },
        "chiffreAffairesMois": total,
        "partEnLigne": if total > 0 { pourmille(en_ligne as f64 / total as f64) } else { 0.0 },
        "reservationsMois": ca.iter().map(|l| i64::from(l.2)).sum::<i64>(),
    })))
}

/// Planning type Gantt (4.4) : une ligne par véhicule, réservations et blocages de la période.
async fn planning(
    State(etat): State<Etat>,
    Agence(_, a): Agence,
    Parametres(p): Parametres<Periode>,
) -> Result<Json<Value>, ErreurApi> {
    let vehicules: Vec<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object('id', id, 'marque', marque, 'modele', modele,
                'immatriculation', immatriculation, 'categorieId', categorie_id, 'statut', statut)
         FROM vehicules WHERE agence_id = $1 ORDER BY categorie_id, marque",
    )
    .bind(a.agence_id)
    .fetch_all(&etat.db)
    .await?;
    let lignes: Vec<(Value, Option<String>)> = sqlx::query_as(
        "SELECT to_jsonb(r) - 'periode',
                nullif(trim(coalesce(u.prenom, '') || ' ' || coalesce(u.nom, '')), '')
         FROM reservations r LEFT JOIN utilisateurs u ON u.id = r.client_id
         WHERE r.agence_id = $1
           AND r.statut IN ('en_attente_paiement', 'en_attente_agence', 'confirmee', 'en_cours',
                            'terminee')
           AND r.periode && tstzrange($2, $3)",
    )
    .bind(a.agence_id)
    .bind(p.debut)
    .bind(p.fin)
    .fetch_all(&etat.db)
    .await?;
    Ok(Json(json!({
        "vehicules": vehicules,
        "reservations": lignes.into_iter().map(|(r, client)| {
            let mut r = ligne_json(r);
            r["client"] = json!(client);
            r
        }).collect::<Vec<_>>(),
    })))
}

// ---- Points de retrait ------------------------------------------------------------------------

static HEURE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\d{2}:\d{2}$").unwrap());

/// Horaires : { jour: [["08:00", "12:00"], …] } (jours sam…ven).
fn horaires(c: &mut Champs, nom: &str) -> Option<Value> {
    let v = c.valeur(nom).cloned()?;
    let Value::Object(jours) = v else {
        c.erreur(nom, "Invalid input: expected record");
        return None;
    };
    let mut ok = true;
    for (jour, plages) in &jours {
        if !["sam", "dim", "lun", "mar", "mer", "jeu", "ven"].contains(&jour.as_str()) {
            c.erreur(&format!("{nom}.{jour}"), "Invalid key in record");
            ok = false;
            continue;
        }
        let valide = plages.as_array().is_some_and(|l| {
            l.iter().all(|p| {
                p.as_array().is_some_and(|t| {
                    t.len() == 2 && t.iter().all(|h| h.as_str().is_some_and(|h| HEURE.is_match(h)))
                })
            })
        });
        if !valide {
            c.erreur(&format!("{nom}.{jour}"), "Invalid input");
            ok = false;
        }
    }
    ok.then_some(Value::Object(jours))
}

fn schema_point() -> Vec<C> {
    vec![
        c("nom", texte(2, 100)),
        c("adresse", texte(3, 300)),
        c("wilaya", T::Entier(1, 58)),
        c("commune", texte(2, 100)),
        c("lat", T::Nombre(-90.0, 90.0)).opt(),
        c("lon", T::Nombre(-180.0, 180.0)).opt(),
        c("horaires", T::Perso(horaires)).defaut(json!({})),
    ]
}

/// Enregistre un point (création ou modification), position comprise.
async fn ecrire_point(
    etat: &Etat,
    agence: Uuid,
    id: Option<Uuid>,
    mut v: Map<String, Value>,
) -> Result<Option<Value>, ErreurApi> {
    let lat = v.remove("lat").and_then(|x| x.as_f64());
    let lon = v.remove("lon").and_then(|x| x.as_f64());
    let ligne = match id {
        None => {
            v.insert("agenceId".into(), json!(agence));
            Some(table::inserer(&etat.db, "points_retrait", &v).await?)
        }
        Some(id) => {
            table::modifier(&etat.db, "points_retrait", &Cible::de_agence(id, agence), &v).await?
        }
    };
    let Some(ligne) = ligne else { return Ok(None) };
    let (Some(lat), Some(lon)) = (lat, lon) else { return Ok(Some(ligne)) };
    let brut: Value = sqlx::query_scalar(
        "UPDATE points_retrait AS t SET position = ST_SetSRID(ST_MakePoint($2, $3), 4326)::geography
         WHERE id = $1 RETURNING to_jsonb(t)",
    )
    .bind(ligne["id"].as_str().and_then(|i| Uuid::try_parse(i).ok()))
    .bind(lon)
    .bind(lat)
    .fetch_one(&etat.db)
    .await?;
    Ok(Some(ligne_json(brut)))
}

async fn points(State(etat): State<Etat>, Agence(_, a): Agence) -> Result<Json<Value>, ErreurApi> {
    let lignes: Vec<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object('id', id, 'nom', nom, 'adresse', adresse, 'wilaya', wilaya,
                'commune', commune, 'horaires', horaires, 'actif', actif,
                'lat', ST_Y(position::geometry), 'lon', ST_X(position::geometry))
         FROM points_retrait WHERE agence_id = $1 ORDER BY created_at",
    )
    .bind(a.agence_id)
    .fetch_all(&etat.db)
    .await?;
    Ok(Json(Value::Array(lignes)))
}

async fn creer_point(
    State(etat): State<Etat>,
    Agence(_, a): Agence,
    Corps(Brut(corps)): Corps<Brut>,
) -> Result<(StatusCode, Json<Value>), ErreurApi> {
    a.exiger("gerant")?;
    let v = schema::valider(corps, &schema_point())?;
    let p = ecrire_point(&etat, a.agence_id, None, v).await?;
    Ok((StatusCode::CREATED, ou_introuvable(p)?))
}

async fn modifier_point(
    State(etat): State<Etat>,
    Agence(_, a): Agence,
    Path(id): Path<String>,
    Corps(Brut(corps)): Corps<Brut>,
) -> Result<Json<Value>, ErreurApi> {
    a.exiger("gerant")?;
    let id = uuid_chemin(&id)?;
    let mut champs = partiel(&schema_point());
    champs.push(c("actif", T::Booleen).opt());
    let v = schema::valider(corps, &champs)?;
    ou_introuvable(ecrire_point(&etat, a.agence_id, Some(id), v).await?)
}

async fn desactiver_point(
    State(etat): State<Etat>,
    Agence(_, a): Agence,
    Path(id): Path<String>,
) -> Result<StatusCode, ErreurApi> {
    a.exiger("gerant")?;
    let id = uuid_chemin(&id)?;
    let mut v = Map::new();
    v.insert("actif".into(), json!(false));
    table::modifier(&etat.db, "points_retrait", &Cible::de_agence(id, a.agence_id), &v)
        .await?
        .ok_or(ErreurApi::new(Code::Introuvable))?;
    Ok(StatusCode::NO_CONTENT)
}

// ---- Équipe (4.11) ----------------------------------------------------------------------------

pub const PERMISSIONS_EMPLOYE: &[&str] = &[
    "reservations.creer",
    "reservations.accepter",
    "reservations.depart_retour",
    "etats_des_lieux",
    "encaissements",
    "flotte.modifier",
    "tarifs.modifier",
];

async fn membres(State(etat): State<Etat>, Agence(_, a): Agence) -> Result<Json<Value>, ErreurApi> {
    let lignes: Vec<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object('id', m.id, 'utilisateurId', u.id, 'nom', u.nom,
                'prenom', u.prenom, 'telephone', coalesce(u.telephone, u.telephone_contact),
                'email', u.email, 'role', m.role, 'permissions', m.permissions, 'actif', m.actif)
         FROM membres_agence m JOIN utilisateurs u ON u.id = m.utilisateur_id
         WHERE m.agence_id = $1",
    )
    .bind(a.agence_id)
    .fetch_all(&etat.db)
    .await?;
    Ok(Json(Value::Array(lignes)))
}

fn schema_membre() -> Vec<C> {
    vec![
        c("email", T::Email).opt(),
        c("telephone", T::Telephone).opt(),
        c("nom", texte(1, 100)),
        c("prenom", texte(1, 100)),
        c("role", T::Choix(&["gerant", "employe"])).defaut(json!("employe")),
        c("permissions", tableau(T::Choix(PERMISSIONS_EMPLOYE), usize::MAX)).defaut(json!([])),
    ]
}

/// L'employé se connectera avec cet e-mail (ou ce numéro) : son compte est retrouvé s'il existe.
async fn ajouter_membre(
    State(etat): State<Etat>,
    Agence(moi, a): Agence,
    Corps(Brut(corps)): Corps<Brut>,
) -> Result<(StatusCode, Json<Value>), ErreurApi> {
    a.exiger("gerant")?;
    let v = crate::validation::valider_avec(corps, |ch| {
        let v = schema::objet(ch, &schema_membre())?;
        if !v.contains_key("email") && !v.contains_key("telephone") {
            ch.erreur("email", "validation.identifiant_membre");
        }
        Some(v)
    })?;
    let nom = v["nom"].as_str();
    let prenom = v["prenom"].as_str();
    let utilisateur: Uuid = match v.get("email").and_then(Value::as_str) {
        Some(email) => crate::auth::service::compte_par_email(&etat, email, prenom, nom).await?,
        None => {
            sqlx::query_scalar(
                "INSERT INTO utilisateurs (telephone, nom, prenom) VALUES ($1, $2, $3)
                 ON CONFLICT (telephone) DO UPDATE SET updated_at = now() RETURNING id",
            )
            .bind(v["telephone"].as_str())
            .bind(nom)
            .bind(prenom)
            .fetch_one(&etat.db)
            .await?
        }
    };
    let membre: Value = sqlx::query_scalar(
        "INSERT INTO membres_agence AS t (agence_id, utilisateur_id, role, permissions)
         VALUES ($1, $2, $3::role_membre, $4)
         ON CONFLICT (agence_id, utilisateur_id)
         DO UPDATE SET role = excluded.role, permissions = excluded.permissions, actif = true
         RETURNING to_jsonb(t)",
    )
    .bind(a.agence_id)
    .bind(utilisateur)
    .bind(v["role"].as_str())
    .bind(&v["permissions"])
    .fetch_one(&etat.db)
    .await?;
    let membre = ligne_json(membre);
    let id = membre["id"].as_str().and_then(|i| Uuid::try_parse(i).ok()).unwrap_or_default();
    noter(
        &etat,
        "equipe.ajouter",
        "membre",
        id,
        a.agence_id,
        moi.id,
        json!({
            "role": v["role"],
            "permissions": v["permissions"],
        }),
    )
    .await?;
    Ok((StatusCode::CREATED, Json(membre)))
}

async fn modifier_membre(
    State(etat): State<Etat>,
    Agence(moi, a): Agence,
    Path(id): Path<String>,
    Corps(Brut(corps)): Corps<Brut>,
) -> Result<Json<Value>, ErreurApi> {
    a.exiger("gerant")?;
    let id = uuid_chemin(&id)?;
    let champs = vec![
        c("role", T::Choix(&["gerant", "employe"])).opt(),
        c("permissions", tableau(T::Choix(PERMISSIONS_EMPLOYE), usize::MAX)).opt(),
        c("actif", T::Booleen).opt(),
    ];
    let v = schema::valider(corps, &champs)?;
    let m = table::modifier(&etat.db, "membres_agence", &Cible::de_agence(id, a.agence_id), &v)
        .await?
        .ok_or(ErreurApi::new(Code::Introuvable))?;
    noter(&etat, "equipe.modifier", "membre", id, a.agence_id, moi.id, Value::Object(v)).await?;
    Ok(Json(m))
}

/// Journal des actions de l'agence (qui a fait quoi), 200 dernières.
async fn journal_agence(
    State(etat): State<Etat>,
    Agence(_, a): Agence,
) -> Result<Json<Value>, ErreurApi> {
    a.exiger("gerant")?;
    let lignes: Vec<(Value, Option<String>)> = sqlx::query_as(
        "SELECT to_jsonb(j), u.prenom || ' ' || u.nom
         FROM journal_actions j LEFT JOIN utilisateurs u ON u.id = j.utilisateur_id
         WHERE j.agence_id = $1 ORDER BY j.created_at DESC LIMIT 200",
    )
    .bind(a.agence_id)
    .fetch_all(&etat.db)
    .await?;
    Ok(Json(Value::Array(
        lignes
            .into_iter()
            .map(|(j, auteur)| json!({ "j": ligne_json(j), "auteur": auteur }))
            .collect(),
    )))
}

// ---- Clients (4.7) ----------------------------------------------------------------------------

struct Recherche(Option<String>);

impl Valider for Recherche {
    fn valider(c: &mut Champs) -> Option<Self> {
        Some(Recherche(c.texte_net_optionnel("recherche", 0, 100)?.filter(|r| !r.is_empty())))
    }
}

async fn clients(
    State(etat): State<Etat>,
    Agence(_, a): Agence,
    Parametres(Recherche(recherche)): Parametres<Recherche>,
) -> Result<Json<Value>, ErreurApi> {
    let lignes: Vec<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object('utilisateurId', u.id, 'nom', u.nom, 'prenom', u.prenom,
                'telephone', coalesce(u.telephone, u.telephone_contact),
                'listeNoire', c.liste_noire, 'notesInternes', c.notes_internes,
                'reservations', (SELECT count(*)::int FROM reservations r
                                 WHERE r.client_id = u.id AND r.agence_id = $1))
         FROM clients_agence c JOIN utilisateurs u ON u.id = c.utilisateur_id
         WHERE c.agence_id = $1
           AND ($2::text IS NULL OR u.nom ILIKE $2 OR u.prenom ILIKE $2 OR u.telephone ILIKE $2
                OR u.telephone_contact ILIKE $2 OR u.email ILIKE $2)
         ORDER BY u.nom LIMIT 200",
    )
    .bind(a.agence_id)
    .bind(recherche.map(|r| format!("%{r}%")))
    .fetch_all(&etat.db)
    .await?;
    Ok(Json(Value::Array(lignes)))
}

async fn client(
    State(etat): State<Etat>,
    Agence(_, a): Agence,
    Path(id): Path<String>,
) -> Result<Json<Value>, ErreurApi> {
    let id = uuid_chemin(&id)?;
    let fiche: Option<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object('utilisateurId', u.id, 'nom', u.nom, 'prenom', u.prenom,
                'telephone', coalesce(u.telephone, u.telephone_contact), 'email', u.email,
                'dateNaissance', u.date_naissance, 'notesInternes', c.notes_internes,
                'listeNoire', c.liste_noire, 'motifListeNoire', c.motif_liste_noire)
         FROM clients_agence c JOIN utilisateurs u ON u.id = c.utilisateur_id
         WHERE c.agence_id = $1 AND c.utilisateur_id = $2",
    )
    .bind(a.agence_id)
    .bind(id)
    .fetch_optional(&etat.db)
    .await?;
    let mut fiche = fiche.ok_or(ErreurApi::new(Code::Introuvable))?;
    let historique: Vec<Value> = sqlx::query_scalar(
        "SELECT to_jsonb(r) - 'periode' FROM reservations r
         WHERE r.agence_id = $1 AND r.client_id = $2 ORDER BY r.debut DESC",
    )
    .bind(a.agence_id)
    .bind(id)
    .fetch_all(&etat.db)
    .await?;
    fiche["historique"] = table::lignes(historique);
    Ok(Json(fiche))
}

async fn modifier_client(
    State(etat): State<Etat>,
    Agence(moi, a): Agence,
    Path(id): Path<String>,
    Corps(Brut(corps)): Corps<Brut>,
) -> Result<Json<Value>, ErreurApi> {
    let id = uuid_chemin(&id)?;
    let champs = vec![
        c("notesInternes", brut(0, 5000)).nul(),
        c("listeNoire", T::Booleen).opt(),
        c("motifListeNoire", brut(0, 500)).nul(),
    ];
    let v = schema::valider(corps, &champs)?;
    if v.contains_key("listeNoire") && a.role != "gerant" {
        return Err(Code::AccesRefuse.into());
    }
    let fiche: Option<Value> = if v.is_empty() {
        sqlx::query_scalar(
            "SELECT to_jsonb(t) FROM clients_agence t WHERE agence_id = $1 AND utilisateur_id = $2",
        )
        .bind(a.agence_id)
        .bind(id)
        .fetch_optional(&etat.db)
        .await?
    } else {
        let affectations: Vec<String> = v
            .keys()
            .map(|k| {
                let col = table::colonne(k);
                format!("\"{col}\" = n.\"{col}\"")
            })
            .collect();
        sqlx::query_scalar(&format!(
            "UPDATE clients_agence AS t SET {} FROM jsonb_populate_record(NULL::clients_agence, $3) n
             WHERE t.agence_id = $1 AND t.utilisateur_id = $2 RETURNING to_jsonb(t)",
            affectations.join(", ")
        ))
        .bind(a.agence_id)
        .bind(id)
        .bind(Value::Object(v.iter().map(|(k, x)| (table::colonne(k), x.clone())).collect()))
        .fetch_optional(&etat.db)
        .await?
    };
    let fiche = fiche.map(ligne_json).ok_or(ErreurApi::new(Code::Introuvable))?;
    if let Some(liste_noire) = v.get("listeNoire") {
        noter(
            &etat,
            "client.liste_noire",
            "utilisateur",
            id,
            a.agence_id,
            moi.id,
            json!({
                "listeNoire": liste_noire,
            }),
        )
        .await?;
    }
    Ok(Json(fiche))
}

/// Documents d'identité d'un client : visibles seulement par une agence concernée par une de
/// ses réservations (section 11), via URL signée courte ; chaque accès est journalisé.
async fn documents_client(
    State(etat): State<Etat>,
    Agence(moi, a): Agence,
    Path(id): Path<String>,
) -> Result<Json<Value>, ErreurApi> {
    let id = uuid_chemin(&id)?;
    let client: Option<Option<Uuid>> =
        sqlx::query_scalar("SELECT client_id FROM reservations WHERE id = $1 AND agence_id = $2")
            .bind(id)
            .bind(a.agence_id)
            .fetch_optional(&etat.db)
            .await?;
    let Some(Some(client)) = client else { return Err(Code::Introuvable.into()) };
    let docs: Vec<(
        Uuid,
        String,
        Option<String>,
        Option<NaiveDate>,
        Option<NaiveDate>,
        String,
        Value,
    )> = sqlx::query_as(
        "SELECT id, type::text, numero, date_delivrance, date_expiration,
                    statut_verification::text, fichiers
             FROM documents_identite WHERE utilisateur_id = $1",
    )
    .bind(client)
    .fetch_all(&etat.db)
    .await?;
    noter(
        &etat,
        "document.consulter",
        "reservation",
        id,
        a.agence_id,
        moi.id,
        json!({
            "client": client,
            "documents": docs.len(),
        }),
    )
    .await?;
    let url = |cle: &Value| {
        cle.as_str().filter(|c| !c.is_empty()).map(|c| etat.stockage.url_lecture(c, LECTURE_COURTE))
    };
    Ok(Json(Value::Array(
        docs.into_iter()
            .map(|(id, type_, numero, delivrance, expiration, statut, fichiers)| {
                json!({
                    "id": id,
                    "type": type_,
                    "numero": numero,
                    "dateDelivrance": delivrance,
                    "dateExpiration": expiration,
                    "statutVerification": statut,
                    "urls": { "recto": url(&fichiers["recto"]), "verso": url(&fichiers["verso"]) },
                })
            })
            .collect(),
    )))
}

#[cfg(test)]
mod tests {
    #[test]
    fn slugs() {
        assert_eq!(
            super::creer_slug("Yemma Gouraya Location", "3fa2"),
            "yemma-gouraya-location-3fa2"
        );
        assert_eq!(super::creer_slug("Béjaïa Auto — Élite", ""), "bejaia-auto-elite");
        assert_eq!(super::creer_slug("!!!", "ab12"), "agence-ab12");
    }
}
