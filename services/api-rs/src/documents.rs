//! Contrats, états des lieux et factures (4.6, 4.9), comme `documents.controller.ts` et la
//! facture de `finances.controller.ts` : saisie sur tablette, signature, PDF bilingue.

use axum::{
    Json, Router,
    extract::{Path, State},
    http::header,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use base64::Engine;
use chrono::{DateTime, NaiveDate, Utc};
use regex::Regex;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::sync::LazyLock;
use uuid::Uuid;

use crate::agence::noter;
use crate::auth::garde::{Agence, Connecte, UtilisateurConnecte};
use crate::erreurs::{Code, ErreurApi};
use crate::etat::{AdresseIp, Etat, ligne_json};
use crate::i18n::{Langue, traduire};
use crate::journal::{self, Entree};
use crate::pdf::{self, AgenceEntete, AgenceLegale, Client};
use crate::regles::date_alger;
use crate::reservations::{DTO, client::uuid_chemin};
use crate::schema::{self, C, T, brut, c, tableau};
use crate::stockage::cle_appartient;
use crate::validation::{Brut, Champs, Corps, instant_iso};

pub fn routes() -> Router<Etat> {
    Router::new()
        .route("/agence/reservations/{id}/etat-des-lieux", post(creer_etat_des_lieux))
        .route("/reservations/{id}/etat-des-lieux/{moment}/pdf", get(pdf_etat_des_lieux))
        .route("/agence/reservations/{id}/contrat/signer", post(signer))
        .route("/contrats/{id}/pdf", get(pdf_contrat))
        .route("/contrats/{id}", get(infos_contrat))
        .route("/agence/reservations/{id}/facture/pdf", get(facture))
}

fn envoyer_pdf(pdf: Vec<u8>, nom: &str) -> Response {
    (
        [
            (header::CONTENT_TYPE, "application/pdf".to_string()),
            (header::CONTENT_DISPOSITION, format!("inline; filename=\"{nom}\"")),
            (header::CACHE_CONTROL, "private, no-store".to_string()),
        ],
        pdf,
    )
        .into_response()
}

fn sha256(o: &[u8]) -> String {
    hex::encode(Sha256::digest(o))
}

/// Réservation (JSON en camelCase) ; INTROUVABLE si absente.
async fn reservation(etat: &Etat, id: Uuid, agence: Option<Uuid>) -> Result<Value, ErreurApi> {
    let r: Option<Value> = sqlx::query_scalar(&format!(
        "SELECT {DTO} FROM reservations r WHERE id = $1 AND ($2::uuid IS NULL OR agence_id = $2)"
    ))
    .bind(id)
    .bind(agence)
    .fetch_optional(&etat.db)
    .await?;
    r.map(ligne_json).ok_or(ErreurApi::new(Code::Introuvable))
}

fn uuid_de(v: &Value) -> Option<Uuid> {
    v.as_str().and_then(|s| Uuid::try_parse(s).ok())
}

/// La réservation est visible par le client concerné, un membre actif de son agence ou un admin.
async fn reservation_accessible(
    etat: &Etat,
    id: Uuid,
    moi: &UtilisateurConnecte,
) -> Result<Value, ErreurApi> {
    let r = reservation(etat, id, None).await?;
    if moi.admin || uuid_de(&r["clientId"]) == Some(moi.id) {
        return Ok(r);
    }
    let membre: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM membres_agence WHERE agence_id = $1 AND utilisateur_id = $2 AND actif",
    )
    .bind(uuid_de(&r["agenceId"]))
    .bind(moi.id)
    .fetch_optional(&etat.db)
    .await?;
    membre.map(|_| r).ok_or(ErreurApi::new(Code::Introuvable))
}

async fn lire_ou_rien(etat: &Etat, cle: Option<&str>) -> Option<Vec<u8>> {
    etat.stockage.lire(cle.filter(|c| !c.is_empty())?).await.ok()
}

static DATA_URL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^data:image/(png|jpeg);base64,([A-Za-z0-9+/=]+)$").unwrap());

/// Image de signature : (contenu, type MIME).
fn depuis_data_url(v: &str) -> Result<(Vec<u8>, &'static str), ErreurApi> {
    let m = DATA_URL.captures(v).ok_or(ErreurApi::new(Code::FichierInvalide))?;
    let mime = if &m[1] == "png" { "image/png" } else { "image/jpeg" };
    let contenu = base64::engine::general_purpose::STANDARD
        .decode(&m[2])
        .map_err(|_| ErreurApi::new(Code::FichierInvalide))?;
    Ok((contenu, mime))
}

async fn deposer_signature(
    etat: &Etat,
    data_url: &str,
    reservation: Uuid,
    nom: &str,
) -> Result<String, ErreurApi> {
    let (contenu, mime) = depuis_data_url(data_url)?;
    let ext = if mime == "image/png" { "png" } else { "jpg" };
    let cle = format!("signatures/{reservation}/{nom}-{}.{ext}", Utc::now().timestamp_millis());
    etat.stockage.deposer(&cle, contenu, mime).await.map_err(ErreurApi::interne)?;
    Ok(cle)
}

/// Image en data URL (`validation.image`, 700 000 caractères au plus).
fn image_data_url(c: &mut Champs, nom: &str) -> Option<Value> {
    let Some(Value::String(v)) = c.valeur(nom).cloned() else {
        c.erreur(nom, "Invalid input: expected string");
        return None;
    };
    let mut ok = true;
    if !DATA_URL.is_match(&v) {
        c.erreur(nom, "validation.image");
        ok = false;
    }
    if v.chars().count() > 700_000 {
        c.erreur(nom, "validation.image_trop_lourde");
        ok = false;
    }
    ok.then_some(Value::String(v))
}

/// Instant ISO avec décalage, gardé tel que saisi.
fn instant_tel_quel(c: &mut Champs, nom: &str) -> Option<Value> {
    let Some(Value::String(v)) = c.valeur(nom).cloned() else {
        c.erreur(nom, "Invalid input: expected string");
        return None;
    };
    c.controler(nom, v.clone(), instant_iso, "Invalid ISO datetime").map(|_| Value::String(v))
}

fn schema_dommage() -> Vec<C> {
    vec![
        c("id", brut(1, 50)),
        c("zone", brut(1, 50)),
        c("x", T::Nombre(0.0, 1.0)),
        c("y", T::Nombre(0.0, 1.0)),
        c("type", T::Choix(&["rayure", "bosse", "casse", "autre"])),
        c("description", brut(0, 300)).opt(),
        c("photo", brut(0, 300)).opt(),
    ]
}

fn schema_etat_des_lieux() -> Vec<C> {
    vec![
        c("moment", T::Choix(&["depart", "retour"])),
        c("kilometrage", T::Entier(0, 2_000_000)),
        c("carburant", T::Entier(0, 8)),
        c("dommages", tableau(T::Objet(schema_dommage()), 100)).defaut(json!([])),
        c(
            "photos",
            tableau(
                T::Objet(vec![
                    c("cle", brut(1, usize::MAX)),
                    c("prisLe", T::Perso(instant_tel_quel)),
                ]),
                40,
            ),
        )
        .defaut(json!([])),
        c("observations", brut(0, 2000)).opt(),
        c("signatureClient", T::Perso(image_data_url)),
    ]
}

// ---- États des lieux --------------------------------------------------------------------------

async fn creer_etat_des_lieux(
    State(etat): State<Etat>,
    Agence(moi, a): Agence,
    AdresseIp(ip): AdresseIp,
    Path(id): Path<String>,
    Corps(Brut(corps)): Corps<Brut>,
) -> Result<Json<Value>, ErreurApi> {
    a.exiger("etats_des_lieux")?;
    let id = uuid_chemin(&id)?;
    let c = schema::valider(corps, &schema_etat_des_lieux())?;
    let r = reservation(&etat, id, Some(a.agence_id)).await?;
    if r["origine"] == "blocage" {
        return Err(Code::Introuvable.into());
    }
    let moment = c["moment"].as_str().unwrap_or("depart").to_string();
    let attendu = if moment == "depart" { "confirmee" } else { "en_cours" };
    if r["statut"] != attendu {
        return Err(Code::TransitionInterdite.into());
    }
    let photos = c["photos"].as_array().cloned().unwrap_or_default();
    if photos.iter().any(|p| {
        !cle_appartient(p["cle"].as_str().unwrap_or(""), &["photo_etat_des_lieux"], moi.id)
    }) {
        return Err(Code::FichierInvalide.into());
    }
    let signature = deposer_signature(
        &etat,
        c["signatureClient"].as_str().unwrap_or(""),
        id,
        &format!("edl-{moment}"),
    )
    .await?;
    let mut signature_client = json!({ "image": signature });
    if let Some(ip) = &ip {
        signature_client["ip"] = json!(ip);
    }
    let valeurs = json!({
        "agence_id": a.agence_id, "reservation_id": id, "moment": moment,
        "kilometrage": c["kilometrage"], "carburant": c["carburant"], "dommages": c["dommages"],
        "photos": photos, "observations": c.get("observations").cloned().unwrap_or(Value::Null),
        "signe_par": moi.id, "signature_client": signature_client, "signe_le": Utc::now(),
    });
    let colonnes = valeurs.as_object().map(|o| o.keys().cloned().collect::<Vec<_>>()).unwrap();
    let maj: Vec<String> = colonnes.iter().map(|k| format!("{k} = excluded.{k}")).collect();
    let edl: Value = sqlx::query_scalar(&format!(
        "INSERT INTO etats_des_lieux AS t ({cols})
         SELECT {cols} FROM jsonb_populate_record(NULL::etats_des_lieux, $1)
         ON CONFLICT (reservation_id, moment) DO UPDATE SET {}
         RETURNING to_jsonb(t)",
        maj.join(", "),
        cols = colonnes.join(", "),
    ))
    .bind(&valeurs)
    .fetch_one(&etat.db)
    .await?;
    noter(
        &etat,
        &format!("etat_des_lieux.{moment}"),
        "reservation",
        id,
        a.agence_id,
        moi.id,
        json!({
            "kilometrage": c["kilometrage"],
            "dommages": c["dommages"].as_array().map_or(0, Vec::len),
        }),
    )
    .await?;
    crate::temps_reel::vers_agence(&etat, a.agence_id, "reservation.modifiee", json!({ "id": id }));
    Ok(Json(ligne_json(edl)))
}

/// Nom à afficher : prénom + nom, sinon le téléphone, sinon l'e-mail.
fn nom_de(u: &Value) -> String {
    let nom: Vec<&str> = [&u["prenom"], &u["nom"]]
        .iter()
        .filter_map(|v| v.as_str())
        .filter(|v| !v.is_empty())
        .collect();
    if !nom.is_empty() {
        return nom.join(" ");
    }
    telephone_de(u)
        .or_else(|| u["email"].as_str().filter(|e| !e.is_empty()).map(String::from))
        .unwrap_or_else(|| "—".into())
}

fn telephone_de(u: &Value) -> Option<String> {
    u["telephone"].as_str().or(u["telephoneContact"].as_str()).map(String::from)
}

/// Contexte d'un document : agence, véhicule, client, lieux.
struct Contexte {
    agence: Value,
    vehicule: Value,
    categorie: String,
    client: Client,
    lieu_depart: String,
    lieu_retour: String,
}

async fn contexte(etat: &Etat, r: &Value) -> Result<Contexte, ErreurApi> {
    let (agence, vehicule, categorie): (Value, Value, String) = sqlx::query_as(
        "SELECT to_jsonb(a), to_jsonb(v), c.code FROM vehicules v
         JOIN agences a ON a.id = v.agence_id
         JOIN categories_vehicule c ON c.id = v.categorie_id
         WHERE v.id = $1",
    )
    .bind(uuid_de(&r["vehiculeId"]))
    .fetch_one(&etat.db)
    .await?;
    let (agence, vehicule) = (ligne_json(agence), ligne_json(vehicule));
    let client_id = uuid_de(&r["clientId"]);
    let client: Option<Value> =
        sqlx::query_scalar("SELECT to_jsonb(u) FROM utilisateurs u WHERE id = $1")
            .bind(client_id)
            .fetch_optional(&etat.db)
            .await?;
    let client = client.map(ligne_json);
    let permis: Option<(Option<String>, Option<NaiveDate>)> = sqlx::query_as(
        "SELECT numero, date_delivrance FROM documents_identite
         WHERE utilisateur_id = $1 AND type = 'permis' ORDER BY created_at DESC LIMIT 1",
    )
    .bind(client_id)
    .fetch_optional(&etat.db)
    .await?;
    let points: Vec<(Uuid, String, String)> =
        sqlx::query_as("SELECT id, nom, adresse FROM points_retrait WHERE agence_id = $1")
            .bind(uuid_de(&r["agenceId"]))
            .fetch_all(&etat.db)
            .await?;
    let adresse_agence = agence["adresse"].as_str().unwrap_or("").to_string();
    let lieu = |pid: &Value| {
        points
            .iter()
            .find(|p| Some(p.0) == uuid_de(pid))
            .map(|p| format!("{} — {}", p.1, p.2))
            .unwrap_or_else(|| adresse_agence.clone())
    };
    let livraison = &r["livraison"];
    let adresse_livraison = || {
        format!(
            "{}, {}",
            livraison["adresse"].as_str().unwrap_or(""),
            livraison["commune"].as_str().unwrap_or("")
        )
    };
    let lieu_depart =
        if livraison.is_object() { adresse_livraison() } else { lieu(&r["pointRetraitDepartId"]) };
    let lieu_retour = if livraison["recuperation"] == true {
        adresse_livraison()
    } else {
        lieu(&r["pointRetraitRetourId"])
    };
    Ok(Contexte {
        client: Client {
            nom: client.as_ref().map(nom_de).unwrap_or_else(|| "—".into()),
            telephone: client.as_ref().and_then(telephone_de).unwrap_or_else(|| "—".into()),
            date_naissance: client
                .as_ref()
                .and_then(|c| c["dateNaissance"].as_str())
                .and_then(|d| d.parse().ok()),
            permis: permis.map(|(numero, delivrance)| {
                format!(
                    "{}{}",
                    numero.unwrap_or_default(),
                    delivrance.map(|d| format!(" ({})", pdf::date_courte(d))).unwrap_or_default()
                )
            }),
        },
        agence,
        vehicule,
        categorie,
        lieu_depart,
        lieu_retour,
    })
}

fn texte(v: &Value, cle: &str) -> String {
    v[cle].as_str().unwrap_or("").to_string()
}

fn instant(v: &Value) -> DateTime<Utc> {
    v.as_str().and_then(|d| d.parse().ok()).unwrap_or_default()
}

async fn entete(etat: &Etat, agence: &Value) -> AgenceEntete {
    AgenceEntete {
        raison_sociale: texte(agence, "raisonSociale"),
        adresse: texte(agence, "adresse"),
        telephone: texte(agence, "telephone"),
        logo: lire_ou_rien(etat, agence["logoUrl"].as_str()).await,
    }
}

async fn legale(etat: &Etat, agence: &Value) -> AgenceLegale {
    AgenceLegale {
        entete: entete(etat, agence).await,
        nif: texte(agence, "nif"),
        registre_commerce: texte(agence, "registreCommerce"),
        agrement: agence["agrement"].as_str().filter(|a| !a.is_empty()).map(String::from),
    }
}

async fn pdf_etat_des_lieux(
    State(etat): State<Etat>,
    Connecte(moi): Connecte,
    Path((id, moment)): Path<(String, String)>,
) -> Result<Response, ErreurApi> {
    let id = uuid_chemin(&id)?;
    if moment != "depart" && moment != "retour" {
        return Err(Code::RequeteInvalide.into());
    }
    let r = reservation_accessible(&etat, id, &moi).await?;
    let edl: Option<Value> = sqlx::query_scalar(
        "SELECT to_jsonb(e) FROM etats_des_lieux e
         WHERE reservation_id = $1 AND moment = $2::moment_etat_des_lieux",
    )
    .bind(id)
    .bind(&moment)
    .fetch_optional(&etat.db)
    .await?;
    let edl = edl.map(ligne_json).ok_or(ErreurApi::new(Code::Introuvable))?;
    let ctx = contexte(&etat, &r).await?;
    let mut photos = Vec::new();
    for p in edl["photos"].as_array().into_iter().flatten().take(9) {
        if let Some(image) = lire_ou_rien(&etat, p["cle"].as_str()).await {
            photos.push(pdf::Photo {
                image,
                pris_le: p["prisLe"].as_str().and_then(|d| d.parse().ok()),
            });
        }
    }
    let donnees = pdf::DonneesEtatDesLieux {
        numero_reservation: texte(&r, "code"),
        depart: moment == "depart",
        agence: entete(&etat, &ctx.agence).await,
        client: ctx.client,
        vehicule: format!(
            "{} {} {} — {}",
            texte(&ctx.vehicule, "marque"),
            texte(&ctx.vehicule, "modele"),
            ctx.vehicule["annee"],
            texte(&ctx.vehicule, "immatriculation")
        ),
        kilometrage: edl["kilometrage"].as_i64().unwrap_or(0),
        carburant: edl["carburant"].as_i64().unwrap_or(0),
        dommages: edl["dommages"].as_array().cloned().unwrap_or_default(),
        observations: edl["observations"].as_str().map(String::from),
        photos,
        frais: if moment == "retour" { pdf::FraisRetour::depuis(&r["fraisRetour"]) } else { None },
        signature_client: lire_ou_rien(&etat, edl["signatureClient"]["image"].as_str()).await,
        signe_le: edl["signeLe"].as_str().and_then(|d| d.parse().ok()),
    };
    let octets = tokio::task::spawn_blocking(move || pdf::etat_des_lieux(&donnees))
        .await
        .map_err(ErreurApi::interne)?
        .map_err(ErreurApi::interne)?;
    Ok(envoyer_pdf(octets, &format!("etat-des-lieux-{moment}-{}.pdf", texte(&r, "code"))))
}

// ---- Contrats ---------------------------------------------------------------------------------

async fn generer_contrat(
    etat: &Etat,
    r: &Value,
    numero: String,
    signatures: pdf::Signatures,
) -> Result<Vec<u8>, ErreurApi> {
    let ctx = contexte(etat, r).await?;
    let depart: Option<(i32, i16, Value)> = sqlx::query_as(
        "SELECT kilometrage, carburant, dommages FROM etats_des_lieux
         WHERE reservation_id = $1 AND moment = 'depart'",
    )
    .bind(uuid_de(&r["id"]))
    .fetch_optional(&etat.db)
    .await?;
    let km_conditions = r["conditions"]["kmInclusParJour"].as_i64();
    let donnees = pdf::DonneesContrat {
        numero,
        agence: legale(etat, &ctx.agence).await,
        client: ctx.client,
        vehicule: pdf::VehiculeContrat {
            libelle: format!(
                "{} {} {}",
                texte(&ctx.vehicule, "marque"),
                texte(&ctx.vehicule, "modele"),
                ctx.vehicule["annee"]
            ),
            immatriculation: texte(&ctx.vehicule, "immatriculation"),
            categorie: ctx.categorie,
            km_inclus_par_jour: km_conditions.or(ctx.vehicule["kmInclusParJour"].as_i64()),
        },
        debut: instant(&r["debut"]),
        fin: instant(&r["fin"]),
        lieu_depart: ctx.lieu_depart,
        lieu_retour: ctx.lieu_retour,
        detail_prix: r["detailPrix"].clone(),
        prix_total: r["prixTotal"].as_i64().unwrap_or(0),
        caution: r["caution"].as_i64().unwrap_or(0),
        politique: texte(r, "politiqueAnnulation"),
        etat_depart: depart.map(|(km, carburant, dommages)| pdf::EtatDepart {
            kilometrage: i64::from(km),
            carburant: i64::from(carburant),
            dommages: dommages.as_array().cloned().unwrap_or_default(),
        }),
        signatures,
    };
    tokio::task::spawn_blocking(move || pdf::contrat(&donnees))
        .await
        .map_err(ErreurApi::interne)?
        .map_err(ErreurApi::interne)
}

/// Signature du contrat sur tablette : numérotation, PDF figé et empreinte SHA-256 (D5).
async fn signer(
    State(etat): State<Etat>,
    Agence(moi, a): Agence,
    AdresseIp(ip): AdresseIp,
    Path(id): Path<String>,
    Corps(Brut(corps)): Corps<Brut>,
) -> Result<Json<Value>, ErreurApi> {
    a.exiger("etats_des_lieux")?;
    let id = uuid_chemin(&id)?;
    let c: Map<String, Value> = schema::valider(
        corps,
        &[
            c("signatureClient", T::Perso(image_data_url)),
            c("signatureAgence", T::Perso(image_data_url)).opt(),
        ],
    )?;
    let r = reservation(&etat, id, Some(a.agence_id)).await?;
    if r["origine"] == "blocage" {
        return Err(Code::Introuvable.into());
    }
    if r["statut"] != "confirmee" && r["statut"] != "en_cours" {
        return Err(Code::TransitionInterdite.into());
    }
    let existant: Option<String> =
        sqlx::query_scalar("SELECT numero FROM contrats WHERE reservation_id = $1")
            .bind(id)
            .fetch_optional(&etat.db)
            .await?;
    let numero = match existant {
        Some(n) => n,
        None => {
            let annee = date_alger(Utc::now()).format("%Y").to_string();
            let n: i32 = sqlx::query_scalar(
                "SELECT count(*)::int FROM contrats WHERE agence_id = $1 AND numero LIKE $2",
            )
            .bind(a.agence_id)
            .bind(format!("{annee}-%"))
            .fetch_one(&etat.db)
            .await?;
            format!("{annee}-{:05}", n + 1)
        }
    };
    let image_client = c["signatureClient"].as_str().unwrap_or("");
    let image_agence = c.get("signatureAgence").and_then(Value::as_str);
    let cle_client = deposer_signature(&etat, image_client, id, "contrat-client").await?;
    let cle_agence = match image_agence {
        Some(i) => Some(deposer_signature(&etat, i, id, "contrat-agence").await?),
        None => None,
    };
    let signe_le = Utc::now();
    let pdf = generer_contrat(
        &etat,
        &r,
        numero.clone(),
        pdf::Signatures {
            client: Some(depuis_data_url(image_client)?.0),
            agence: image_agence.map(depuis_data_url).transpose()?.map(|x| x.0),
            signe_le: Some(signe_le),
        },
    )
    .await?;
    let cle_pdf = format!("contrats/{}/{numero}.pdf", a.agence_id);
    let empreinte = sha256(&pdf);
    etat.stockage.deposer(&cle_pdf, pdf, "application/pdf").await.map_err(ErreurApi::interne)?;
    let mut signature_client = json!({ "image": cle_client });
    if let Some(ip) = &ip {
        signature_client["ip"] = json!(ip);
    }
    let signature_agence =
        cle_agence.map(|cle| json!({ "image": cle, "parUtilisateurId": moi.id }));
    let contrat: Value = sqlx::query_scalar(
        "INSERT INTO contrats AS t (agence_id, reservation_id, numero, pdf_url, empreinte_pdf,
                                    signe_le, signature_client, signature_agence)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
         ON CONFLICT (reservation_id) DO UPDATE SET agence_id = excluded.agence_id,
           numero = excluded.numero, pdf_url = excluded.pdf_url,
           empreinte_pdf = excluded.empreinte_pdf, signe_le = excluded.signe_le,
           signature_client = excluded.signature_client,
           signature_agence = excluded.signature_agence
         RETURNING to_jsonb(t)",
    )
    .bind(a.agence_id)
    .bind(id)
    .bind(&numero)
    .bind(&cle_pdf)
    .bind(&empreinte)
    .bind(signe_le)
    .bind(signature_client)
    .bind(signature_agence)
    .fetch_one(&etat.db)
    .await?;
    journal::noter_avec_ip(
        &etat.db,
        Entree {
            action: "contrat.signer",
            entite: "reservation",
            entite_id: Some(id),
            agence_id: Some(a.agence_id),
            utilisateur_id: Some(moi.id),
            details: json!({ "numero": numero, "empreinte": empreinte }),
        },
        ip.as_deref(),
    )
    .await?;
    crate::temps_reel::vers_agence(&etat, a.agence_id, "reservation.modifiee", json!({ "id": id }));
    Ok(Json(ligne_json(contrat)))
}

/// PDF du contrat : version signée si elle existe, sinon brouillon généré à la volée.
async fn pdf_contrat(
    State(etat): State<Etat>,
    Connecte(moi): Connecte,
    Path(id): Path<String>,
) -> Result<Response, ErreurApi> {
    let id = uuid_chemin(&id)?;
    let r = reservation_accessible(&etat, id, &moi).await?;
    if r["origine"] == "blocage" {
        return Err(Code::Introuvable.into());
    }
    let contrat: Option<(String, Option<String>)> =
        sqlx::query_as("SELECT numero, pdf_url FROM contrats WHERE reservation_id = $1")
            .bind(id)
            .fetch_optional(&etat.db)
            .await?;
    let code = texte(&r, "code");
    let (pdf, nom) = match &contrat {
        Some((numero, Some(cle))) => {
            (etat.stockage.lire(cle).await.map_err(ErreurApi::interne)?, numero.clone())
        }
        _ => {
            let brouillon = format!("{code} (brouillon)");
            let pdf = generer_contrat(
                &etat,
                &r,
                brouillon,
                pdf::Signatures { client: None, agence: None, signe_le: None },
            )
            .await?;
            (pdf, contrat.map(|c| c.0).unwrap_or(code))
        }
    };
    Ok(envoyer_pdf(pdf, &format!("contrat-{nom}.pdf")))
}

async fn infos_contrat(
    State(etat): State<Etat>,
    Connecte(moi): Connecte,
    Path(id): Path<String>,
) -> Result<Json<Value>, ErreurApi> {
    let id = uuid_chemin(&id)?;
    reservation_accessible(&etat, id, &moi).await?;
    let contrat: Option<Value> =
        sqlx::query_scalar("SELECT to_jsonb(t) FROM contrats t WHERE reservation_id = $1")
            .bind(id)
            .fetch_optional(&etat.db)
            .await?;
    Ok(Json(contrat.map(ligne_json).unwrap_or(Value::Null)))
}

// ---- Factures ---------------------------------------------------------------------------------

/// Facture PDF d'une réservation, numérotée à la première émission (F-AAAA-00001).
async fn facture(
    State(etat): State<Etat>,
    Agence(moi, a): Agence,
    Path(id): Path<String>,
) -> Result<Response, ErreurApi> {
    let id = uuid_chemin(&id)?;
    let r = reservation(&etat, id, Some(a.agence_id)).await?;
    if r["origine"] == "blocage" {
        return Err(Code::Introuvable.into());
    }
    if !["confirmee", "en_cours", "terminee", "litige"]
        .contains(&r["statut"].as_str().unwrap_or(""))
    {
        return Err(Code::TransitionInterdite.into());
    }
    let frais_retour = r["fraisRetour"]["total"].as_i64().unwrap_or(0);
    let total = r["prixTotal"].as_i64().unwrap_or(0) + frais_retour;

    let lire = || {
        sqlx::query_as::<_, (String, DateTime<Utc>)>(
            "SELECT numero, emise_le FROM factures WHERE reservation_id = $1",
        )
        .bind(id)
    };
    let (numero, emise_le) = match lire().fetch_optional(&etat.db).await? {
        Some(f) => f,
        None => {
            let mut tx = etat.db.begin().await?;
            // Verrou par agence : deux factures simultanées ne reçoivent pas le même numéro.
            sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1::text))")
                .bind(a.agence_id)
                .execute(&mut *tx)
                .await?;
            let annee = date_alger(Utc::now()).format("%Y").to_string();
            let n: i32 = sqlx::query_scalar(
                "SELECT count(*)::int FROM factures WHERE agence_id = $1 AND numero LIKE $2",
            )
            .bind(a.agence_id)
            .bind(format!("F-{annee}-%"))
            .fetch_one(&mut *tx)
            .await?;
            let cree: Option<(String, DateTime<Utc>)> = sqlx::query_as(
                "INSERT INTO factures (agence_id, reservation_id, numero, montant)
                 VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING RETURNING numero, emise_le",
            )
            .bind(a.agence_id)
            .bind(id)
            .bind(format!("F-{annee}-{:05}", n + 1))
            .bind(total as i32)
            .fetch_optional(&mut *tx)
            .await?;
            let f = match cree {
                Some(f) => f,
                None => lire().fetch_one(&mut *tx).await?,
            };
            tx.commit().await?;
            noter(
                &etat,
                "facture.emettre",
                "reservation",
                id,
                a.agence_id,
                moi.id,
                json!({
                    "numero": f.0,
                    "montant": total,
                }),
            )
            .await?;
            f
        }
    };

    let ctx = contexte(&etat, &r).await?;
    let paye: i32 = sqlx::query_scalar(
        "SELECT coalesce(sum(CASE WHEN type IN ('acompte', 'solde', 'frais') THEN montant
                                  WHEN type = 'remboursement' THEN -montant ELSE 0 END), 0)::int
         FROM paiements WHERE reservation_id = $1 AND statut = 'reussi'",
    )
    .bind(id)
    .fetch_one(&etat.db)
    .await?;
    let d = &r["detailPrix"];
    let mut lignes = Vec::new();
    if d.is_object() {
        let jours = traduire(
            Langue::Fr,
            "commun.jours",
            &[("n", &d["jours"].as_i64().unwrap_or(0).to_string())],
        );
        lignes.push(pdf::LigneFacture {
            cle: "pdf.location".into(),
            detail: format!("{jours} × {} DA", d["prixJourApplique"].as_i64().unwrap_or(0)),
            montant: d["sousTotalLocation"].as_i64().unwrap_or(0),
        });
        for o in d["options"].as_array().into_iter().flatten() {
            lignes.push(pdf::LigneFacture {
                cle: format!("options.{}", o["code"].as_str().unwrap_or("")),
                detail: String::new(),
                montant: o["montant"].as_i64().unwrap_or(0),
            });
        }
        let livraison = d["fraisLivraison"].as_i64().unwrap_or(0);
        if livraison != 0 {
            let l = &r["livraison"];
            lignes.push(pdf::LigneFacture {
                cle: "pdf.livraison".into(),
                detail: if l.is_object() {
                    format!("{}, {}", texte(l, "adresse"), texte(l, "commune"))
                } else {
                    String::new()
                },
                montant: livraison,
            });
        }
    } else {
        lignes.push(pdf::LigneFacture {
            cle: "pdf.location".into(),
            detail: String::new(),
            montant: r["prixTotal"].as_i64().unwrap_or(0),
        });
    }
    if frais_retour != 0 {
        lignes.push(pdf::LigneFacture {
            cle: "pdf.fraisRetour".into(),
            detail: String::new(),
            montant: frais_retour,
        });
    }
    let entreprise: Option<pdf::Entreprise> = match uuid_de(&r["entrepriseId"]) {
        None => None,
        Some(e) => sqlx::query_as::<
            _,
            (
                String,
                Option<String>,
                Option<String>,
                Option<String>,
                Option<String>,
                Option<String>,
            ),
        >(
            "SELECT raison_sociale, adresse, nif, nis, registre_commerce, article_imposition
             FROM entreprises WHERE id = $1",
        )
        .bind(e)
        .fetch_optional(&etat.db)
        .await?
        .map(|e| pdf::Entreprise {
            raison_sociale: e.0,
            adresse: e.1,
            nif: e.2,
            nis: e.3,
            registre_commerce: e.4,
            article_imposition: e.5,
        }),
    };
    let fin = if r["retourLe"].is_string() { instant(&r["retourLe"]) } else { instant(&r["fin"]) };
    let donnees = pdf::DonneesFacture {
        numero: numero.clone(),
        emise_le,
        code_reservation: texte(&r, "code"),
        agence: legale(&etat, &ctx.agence).await,
        client: ctx.client,
        entreprise,
        vehicule: format!(
            "{} {} ({})",
            texte(&ctx.vehicule, "marque"),
            texte(&ctx.vehicule, "modele"),
            texte(&ctx.vehicule, "immatriculation")
        ),
        debut: instant(&r["debut"]),
        fin,
        lignes,
        total,
        deja_paye: i64::from(paye),
    };
    let octets = tokio::task::spawn_blocking(move || pdf::facture(&donnees))
        .await
        .map_err(ErreurApi::interne)?
        .map_err(ErreurApi::interne)?;
    Ok(envoyer_pdf(octets, &format!("{numero}.pdf")))
}
