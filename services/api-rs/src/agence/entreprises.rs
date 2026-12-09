//! Clients entreprises, comme `entreprises.controller.ts` : la location est facturée à la
//! société, le conducteur reste un particulier.

use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::{get, patch},
};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::{nif, noter};
use crate::auth::garde::Agence;
use crate::erreurs::{Code, ErreurApi};
use crate::etat::{Etat, ligne_json};
use crate::reservations::{DTO, client::uuid_chemin};
use crate::schema::{self, C, T, c, texte, texte_ou_nul};
use crate::table::{self, Cible};
use crate::validation::{
    Brut, Champs, Corps, Parametres, Valider, normaliser_email, normaliser_telephone,
};

pub fn routes() -> Router<Etat> {
    Router::new()
        .route("/agence/entreprises", get(lister).post(creer))
        .route("/agence/entreprises/{id}", get(fiche).patch(modifier).delete(supprimer))
        .route("/agence/reservations/{id}/entreprise", patch(rattacher))
}

/// Locations facturables (hors demandes, annulations, blocages).
const FACTURABLES: &str = "('confirmee', 'en_cours', 'terminee', 'litige')";

/// Colonnes : ligne, nombre de locations, chiffre d'affaires et montant payé
/// (acomptes + soldes + frais − remboursements ; les cautions ne comptent pas).
fn select_totaux() -> String {
    format!(
        "SELECT to_jsonb(e),
           (SELECT count(*)::int FROM reservations r
             WHERE r.entreprise_id = e.id AND r.agence_id = $1 AND r.statut IN {FACTURABLES}),
           (SELECT coalesce(sum(r.prix_total + coalesce((r.frais_retour->>'total')::int, 0)), 0)::int
              FROM reservations r
             WHERE r.entreprise_id = e.id AND r.agence_id = $1 AND r.statut IN {FACTURABLES}),
           (SELECT coalesce(sum(CASE WHEN p.type IN ('acompte', 'solde', 'frais') THEN p.montant
                                     WHEN p.type = 'remboursement' THEN -p.montant ELSE 0 END), 0)::int
              FROM paiements p JOIN reservations r ON r.id = p.reservation_id
             WHERE r.entreprise_id = e.id AND r.agence_id = $1
               AND r.statut IN {FACTURABLES} AND p.statut = 'reussi')
         FROM entreprises e"
    )
}

fn avec_totaux((e, locations, ca, paye): (Value, i32, i32, i32)) -> Value {
    let mut e = ligne_json(e);
    e["locations"] = json!(locations);
    e["chiffreAffaires"] = json!(ca);
    e["resteAPayer"] = json!((ca - paye).max(0));
    e
}

struct Recherche(Option<String>);

impl Valider for Recherche {
    fn valider(c: &mut Champs) -> Option<Self> {
        Some(Recherche(c.texte_net_optionnel("recherche", 0, 100)?.filter(|r| !r.is_empty())))
    }
}

async fn lister(
    State(etat): State<Etat>,
    Agence(_, a): Agence,
    Parametres(Recherche(recherche)): Parametres<Recherche>,
) -> Result<Json<Value>, ErreurApi> {
    let lignes: Vec<(Value, i32, i32, i32)> = sqlx::query_as(&format!(
        "{} WHERE e.agence_id = $1
           AND ($2::text IS NULL OR e.raison_sociale ILIKE $2 OR e.nif ILIKE $2
                OR e.telephone ILIKE $2 OR e.contact_nom ILIKE $2)
         ORDER BY e.raison_sociale LIMIT 300",
        select_totaux()
    ))
    .bind(a.agence_id)
    .bind(recherche.map(|r| format!("%{r}%")))
    .fetch_all(&etat.db)
    .await?;
    Ok(Json(Value::Array(lignes.into_iter().map(avec_totaux).collect())))
}

async fn fiche(
    State(etat): State<Etat>,
    Agence(_, a): Agence,
    Path(id): Path<String>,
) -> Result<Json<Value>, ErreurApi> {
    let id = uuid_chemin(&id)?;
    let ligne: Option<(Value, i32, i32, i32)> =
        sqlx::query_as(&format!("{} WHERE e.id = $2 AND e.agence_id = $1", select_totaux()))
            .bind(a.agence_id)
            .bind(id)
            .fetch_optional(&etat.db)
            .await?;
    let mut e = avec_totaux(ligne.ok_or(ErreurApi::new(Code::Introuvable))?);
    let historique: Vec<(Value, String, Option<String>, Option<String>)> =
        sqlx::query_as(&format!(
            "SELECT {DTO}, v.marque || ' ' || v.modele,
                    nullif(trim(coalesce(u.prenom, '') || ' ' || coalesce(u.nom, '')), ''),
                    coalesce(u.telephone, u.telephone_contact)
             FROM reservations r
             JOIN vehicules v ON v.id = r.vehicule_id
             LEFT JOIN utilisateurs u ON u.id = r.client_id
             WHERE r.agence_id = $1 AND r.entreprise_id = $2
             ORDER BY r.debut DESC LIMIT 300"
        ))
        .bind(a.agence_id)
        .bind(id)
        .fetch_all(&etat.db)
        .await?;
    // Conducteurs : les particuliers qui ont conduit pour cette entreprise.
    let mut conducteurs: Vec<Value> = Vec::new();
    let historique: Vec<Value> = historique
        .into_iter()
        .map(|(r, vehicule, conducteur, telephone)| {
            let mut r = ligne_json(r);
            if let (Some(client), Some(tel)) = (r["clientId"].as_str(), &telephone) {
                match conducteurs.iter_mut().find(|c| c["utilisateurId"] == client) {
                    Some(c) => c["locations"] = json!(c["locations"].as_i64().unwrap_or(0) + 1),
                    None => conducteurs.push(json!({
                        "utilisateurId": client, "nom": conducteur, "telephone": tel,
                        "locations": 1,
                    })),
                }
            }
            r["vehicule"] = json!(vehicule);
            r["conducteur"] = json!(conducteur);
            r["telephone"] = json!(telephone);
            r
        })
        .collect();
    conducteurs.sort_by_key(|c| std::cmp::Reverse(c["locations"].as_i64().unwrap_or(0)));
    e["conducteurs"] = json!(conducteurs);
    e["historique"] = json!(historique);
    Ok(Json(e))
}

/// Téléphone ou chaîne vide (→ null).
fn telephone_ou_vide(c: &mut Champs, nom: &str) -> Option<Value> {
    match c.valeur(nom).cloned()? {
        Value::String(s) if s.is_empty() => Some(Value::Null),
        Value::String(s) => {
            c.controler(nom, s, normaliser_telephone, "validation.telephone").map(Value::String)
        }
        _ => {
            c.erreur(nom, "Invalid input");
            None
        }
    }
}

/// E-mail ou chaîne vide (→ null).
fn email_ou_vide(c: &mut Champs, nom: &str) -> Option<Value> {
    match c.valeur(nom).cloned()? {
        Value::String(s) if s.is_empty() => Some(Value::Null),
        Value::String(s) => {
            c.controler(nom, s, normaliser_email, "validation.email").map(Value::String)
        }
        _ => {
            c.erreur(nom, "Invalid input");
            None
        }
    }
}

fn schema_entreprise() -> Vec<C> {
    let mut nif = match nif() {
        T::Texte { max, net, majuscules, motif, .. } => {
            T::Texte { min: 0, max, net, majuscules, vide_nul: true, motif }
        }
        t => t,
    };
    // Le NIF est facultatif ici : chaîne vide permise (→ null).
    if let T::Texte { motif, .. } = &mut nif {
        *motif = Some((&NIF_OU_VIDE, "validation.nif"));
    }
    vec![
        c("raisonSociale", texte(2, 200)),
        c("nif", nif).nul(),
        c("nis", texte_ou_nul(30)).nul(),
        c("registreCommerce", texte_ou_nul(50)).nul(),
        c("articleImposition", texte_ou_nul(30)).nul(),
        c("adresse", texte_ou_nul(300)).nul(),
        c("telephone", T::Perso(telephone_ou_vide)).nul(),
        c("email", T::Perso(email_ou_vide)).nul(),
        c("contactNom", texte_ou_nul(150)).nul(),
        c("delaiPaiementJours", T::Entier(0, 365)).defaut(json!(0)),
        c("notesInternes", texte_ou_nul(5000)).nul(),
    ]
}

static NIF_OU_VIDE: std::sync::LazyLock<regex::Regex> =
    std::sync::LazyLock::new(|| regex::Regex::new(r"^(\d{15,20})?$").unwrap());

async fn entreprise_de_l_agence(etat: &Etat, agence: Uuid, id: Uuid) -> Result<bool, ErreurApi> {
    let liste_noire: Option<bool> =
        sqlx::query_scalar("SELECT liste_noire FROM entreprises WHERE id = $1 AND agence_id = $2")
            .bind(id)
            .bind(agence)
            .fetch_optional(&etat.db)
            .await?;
    liste_noire.ok_or(ErreurApi::new(Code::Introuvable))
}

fn id_de(v: &Value) -> Uuid {
    v["id"].as_str().and_then(|s| Uuid::try_parse(s).ok()).unwrap_or_default()
}

async fn creer(
    State(etat): State<Etat>,
    Agence(moi, a): Agence,
    Corps(Brut(corps)): Corps<Brut>,
) -> Result<(StatusCode, Json<Value>), ErreurApi> {
    a.exiger("reservations.creer")?;
    let mut e: Map<String, Value> = schema::valider(corps, &schema_entreprise())?;
    e.insert("agenceId".into(), json!(a.agence_id));
    let ligne = table::inserer(&etat.db, "entreprises", &e).await?;
    noter(
        &etat,
        "entreprise.creer",
        "entreprise",
        id_de(&ligne),
        a.agence_id,
        moi.id,
        json!({
            "raisonSociale": e["raisonSociale"],
        }),
    )
    .await?;
    Ok((StatusCode::CREATED, Json(ligne)))
}

async fn modifier(
    State(etat): State<Etat>,
    Agence(moi, a): Agence,
    Path(id): Path<String>,
    Corps(Brut(corps)): Corps<Brut>,
) -> Result<Json<Value>, ErreurApi> {
    a.exiger("reservations.creer")?;
    let id = uuid_chemin(&id)?;
    let mut champs = schema_entreprise();
    champs.push(c("listeNoire", T::Booleen).opt());
    let e = schema::valider(corps, &champs)?;
    // Comme pour les particuliers, seule la gérance décide de la liste noire.
    let liste_noire = e.get("listeNoire").cloned();
    if liste_noire.is_some() && a.role != "gerant" {
        return Err(Code::AccesRefuse.into());
    }
    let ligne = table::modifier(&etat.db, "entreprises", &Cible::de_agence(id, a.agence_id), &e)
        .await?
        .ok_or(ErreurApi::new(Code::Introuvable))?;
    let (action, details) = match liste_noire {
        Some(l) => ("entreprise.liste_noire", json!({ "listeNoire": l })),
        None => ("entreprise.modifier", json!({})),
    };
    noter(&etat, action, "entreprise", id, a.agence_id, moi.id, details).await?;
    Ok(Json(ligne))
}

/// Suppression seulement sans location rattachée (l'historique de facturation est gardé).
async fn supprimer(
    State(etat): State<Etat>,
    Agence(_, a): Agence,
    Path(id): Path<String>,
) -> Result<StatusCode, ErreurApi> {
    a.exiger("reservations.creer")?;
    let id = uuid_chemin(&id)?;
    entreprise_de_l_agence(&etat, a.agence_id, id).await?;
    let n: i32 =
        sqlx::query_scalar("SELECT count(*)::int FROM reservations WHERE entreprise_id = $1")
            .bind(id)
            .fetch_one(&etat.db)
            .await?;
    if n > 0 {
        return Err(ErreurApi::avec_details(Code::Conflit, json!({ "raison": "historique" })));
    }
    table::supprimer(&etat.db, "entreprises", &Cible::de_agence(id, a.agence_id)).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Facturer une réservation existante à une entreprise (ou la rendre à un particulier).
async fn rattacher(
    State(etat): State<Etat>,
    Agence(moi, a): Agence,
    Path(id): Path<String>,
    Corps(Brut(corps)): Corps<Brut>,
) -> Result<Json<Value>, ErreurApi> {
    a.exiger("reservations.creer")?;
    let id = uuid_chemin(&id)?;
    let v = valider_rattachement(corps)?;
    if let Some(e) = v
        && entreprise_de_l_agence(&etat, a.agence_id, e).await?
    {
        return Err(Code::ClientListeNoire.into());
    }
    let r: Option<Value> = sqlx::query_scalar(&format!(
        "UPDATE reservations r SET entreprise_id = $3 WHERE id = $1 AND agence_id = $2
         RETURNING {DTO}"
    ))
    .bind(id)
    .bind(a.agence_id)
    .bind(v)
    .fetch_optional(&etat.db)
    .await?;
    let r = r.map(ligne_json).ok_or(ErreurApi::new(Code::Introuvable))?;
    noter(
        &etat,
        "reservation.entreprise",
        "reservation",
        id,
        a.agence_id,
        moi.id,
        json!({
            "entrepriseId": v,
        }),
    )
    .await?;
    Ok(Json(r))
}

/// `{ entrepriseId: uuid | null }` (le champ est requis).
fn valider_rattachement(corps: Value) -> Result<Option<Uuid>, ErreurApi> {
    let v = schema::valider(corps, &[c("entrepriseId", T::Uuid).nul()])?;
    match v.get("entrepriseId") {
        None => Err(ErreurApi::avec_details(
            Code::RequeteInvalide,
            json!([{ "champ": "entrepriseId", "message": "Invalid input: expected string, received undefined" }]),
        )),
        Some(Value::Null) => Ok(None),
        Some(s) => Ok(s.as_str().and_then(|s| Uuid::try_parse(s).ok())),
    }
}
