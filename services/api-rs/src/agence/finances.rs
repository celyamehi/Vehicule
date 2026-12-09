//! Amendes et export comptable Excel (section 4.9), comme `finances.controller.ts`. La facture
//! PDF est dans `documents` (partie 7).

use axum::{
    Json, Router,
    extract::{Path, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use chrono::{DateTime, NaiveDate, Utc};
use rust_xlsxwriter::{Color, Format, Workbook, Worksheet};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::noter;
use crate::auth::garde::Agence;
use crate::erreurs::{Code, ErreurApi};
use crate::etat::{Etat, LangueRequete, iso, ligne_json};
use crate::i18n::{Langue, traduire};
use crate::regles::{date_alger, fuseau_alger};
use crate::reservations::client::{Periode, uuid_chemin};
use crate::schema::{self, C, T, brut, c, texte};
use crate::table::{self, Cible};
use crate::validation::{Brut, Champs, Corps, Parametres, Valider};

pub fn routes() -> Router<Etat> {
    Router::new()
        .route("/agence/amendes", get(lister).post(creer))
        .route("/agence/amendes/responsable", get(apercu_responsable))
        .route("/agence/amendes/{id}", axum::routing::patch(modifier))
        .route("/agence/export.xlsx", get(exporter))
}

// ---- Amendes : retrouver le conducteur responsable --------------------------------------------

/// Location en cours à la date de l'infraction : (réservation, client).
async fn responsable(
    etat: &Etat,
    agence: Uuid,
    vehicule: Uuid,
    date: DateTime<Utc>,
) -> Result<Option<(Uuid, Uuid)>, ErreurApi> {
    Ok(sqlx::query_as(
        "SELECT id, client_id FROM reservations
         WHERE agence_id = $1 AND vehicule_id = $2 AND origine <> 'blocage'
           AND client_id IS NOT NULL AND statut IN ('en_cours', 'terminee', 'litige')
           -- Fenêtre large : le retour réel peut dépasser la fin prévue.
           AND debut <= $3 + interval '1 day'
           AND coalesce(retour_le, fin) >= $3 - interval '1 day'
           AND coalesce(depart_le, debut) <= $3
           AND CASE WHEN retour_le IS NOT NULL THEN retour_le >= $3
                    WHEN statut = 'en_cours' THEN true
                    ELSE fin >= $3 END
         ORDER BY coalesce(depart_le, debut) DESC LIMIT 1",
    )
    .bind(agence)
    .bind(vehicule)
    .bind(date)
    .fetch_optional(&etat.db)
    .await?)
}

async fn lister(State(etat): State<Etat>, Agence(_, a): Agence) -> Result<Json<Value>, ErreurApi> {
    let lignes: Vec<(Value, String, String, Option<String>, Option<String>, Option<String>)> =
        sqlx::query_as(
            "SELECT to_jsonb(m), v.marque || ' ' || v.modele, v.immatriculation,
                    nullif(trim(coalesce(u.prenom, '') || ' ' || coalesce(u.nom, '')), ''),
                    coalesce(u.telephone, u.telephone_contact), r.code
             FROM amendes m
             JOIN vehicules v ON v.id = m.vehicule_id
             LEFT JOIN utilisateurs u ON u.id = m.client_id
             LEFT JOIN reservations r ON r.id = m.reservation_id
             WHERE m.agence_id = $1 ORDER BY m.date_infraction DESC LIMIT 300",
        )
        .bind(a.agence_id)
        .fetch_all(&etat.db)
        .await?;
    Ok(Json(Value::Array(
        lignes
            .into_iter()
            .map(|(m, vehicule, immatriculation, client, telephone, code)| {
                let mut m = ligne_json(m);
                m["vehicule"] = json!(vehicule);
                m["immatriculation"] = json!(immatriculation);
                m["client"] = json!(client);
                m["telephone"] = json!(telephone);
                m["code"] = json!(code);
                m
            })
            .collect(),
    )))
}

struct Infraction {
    vehicule: Uuid,
    date: DateTime<Utc>,
}

impl Valider for Infraction {
    fn valider(c: &mut Champs) -> Option<Self> {
        let vehicule = c.uuid("vehiculeId");
        let date = c.instant("dateInfraction");
        Some(Infraction { vehicule: vehicule?, date: date? })
    }
}

/// Aperçu avant enregistrement : qui conduisait à cette date ?
async fn apercu_responsable(
    State(etat): State<Etat>,
    Agence(_, a): Agence,
    Parametres(q): Parametres<Infraction>,
) -> Result<Json<Value>, ErreurApi> {
    let Some((reservation, client)) = responsable(&etat, a.agence_id, q.vehicule, q.date).await?
    else {
        return Ok(Json(Value::Null));
    };
    let (nom, prenom, telephone): (Option<String>, Option<String>, Option<String>) =
        sqlx::query_as(
            "SELECT nom, prenom, coalesce(telephone, telephone_contact) FROM utilisateurs
             WHERE id = $1",
        )
        .bind(client)
        .fetch_one(&etat.db)
        .await?;
    Ok(Json(json!({
        "reservationId": reservation, "clientId": client, "nom": nom, "prenom": prenom,
        "telephone": telephone,
    })))
}

fn schema_amende() -> Vec<C> {
    vec![
        c("vehiculeId", T::Uuid),
        c("dateInfraction", T::Instant),
        c("montant", T::Montant(false)),
        c("motif", texte(2, 200)),
        c("lieu", texte(0, 200)).nul(),
        c("reference", texte(0, 100)).nul(),
    ]
}

async fn creer(
    State(etat): State<Etat>,
    Agence(moi, a): Agence,
    Corps(Brut(corps)): Corps<Brut>,
) -> Result<(StatusCode, Json<Value>), ErreurApi> {
    a.exiger("encaissements")?;
    let mut m: Map<String, Value> = schema::valider(corps, &schema_amende())?;
    let vehicule = Uuid::try_parse(m["vehiculeId"].as_str().unwrap_or_default())
        .map_err(|_| ErreurApi::new(Code::RequeteInvalide))?;
    super::flotte::vehicule_de_l_agence(&etat, a.agence_id, vehicule).await?;
    let date: DateTime<Utc> = m["dateInfraction"]
        .as_str()
        .and_then(|d| d.parse().ok())
        .ok_or(ErreurApi::new(Code::RequeteInvalide))?;
    let r = responsable(&etat, a.agence_id, vehicule, date).await?;
    for k in ["lieu", "reference"] {
        m.entry(k).or_insert(Value::Null);
    }
    m.insert("agenceId".into(), json!(a.agence_id));
    m.insert("reservationId".into(), json!(r.map(|x| x.0)));
    m.insert("clientId".into(), json!(r.map(|x| x.1)));
    m.insert("creePar".into(), json!(moi.id));
    let ligne = table::inserer(&etat.db, "amendes", &m).await?;
    let id = ligne["id"].as_str().and_then(|i| Uuid::try_parse(i).ok()).unwrap_or_default();
    noter(
        &etat,
        "amende.creer",
        "amende",
        id,
        a.agence_id,
        moi.id,
        json!({
            "montant": m["montant"],
            "reservation": r.map(|x| x.0),
        }),
    )
    .await?;
    Ok((StatusCode::CREATED, Json(ligne)))
}

async fn modifier(
    State(etat): State<Etat>,
    Agence(_, a): Agence,
    Path(id): Path<String>,
    Corps(Brut(corps)): Corps<Brut>,
) -> Result<Json<Value>, ErreurApi> {
    a.exiger("encaissements")?;
    let id = uuid_chemin(&id)?;
    let champs = [
        c("statut", T::Choix(&["a_traiter", "refacturee", "payee", "contestee"])).opt(),
        c("notes", brut(0, 2000)).nul(),
    ];
    let m = schema::valider(corps, &champs)?;
    table::modifier(&etat.db, "amendes", &Cible::de_agence(id, a.agence_id), &m)
        .await?
        .map(Json)
        .ok_or(ErreurApi::new(Code::Introuvable))
}

// ---- Export comptable Excel -------------------------------------------------------------------

/// Instant en numéro de série Excel, à l'heure d'Alger (Excel ne gère pas les fuseaux).
fn serie_excel(d: DateTime<Utc>) -> f64 {
    let local = d.with_timezone(&fuseau_alger()).naive_local();
    let origine = NaiveDate::from_ymd_opt(1899, 12, 30).unwrap().and_hms_opt(0, 0, 0).unwrap();
    (local - origine).num_milliseconds() as f64 / 86_400_000.0
}

struct Colonne {
    titre: &'static str,
    largeur: f64,
}

fn col(titre: &'static str, largeur: f64) -> Colonne {
    Colonne { titre, largeur }
}

/// Feuille avec ligne d'en-tête en gras, figée, et sens de lecture de la langue.
fn feuille(
    classeur: &mut Workbook,
    nom: &str,
    colonnes: &[Colonne],
    langue: Langue,
) -> Result<Worksheet, ErreurApi> {
    let _ = classeur;
    let mut f = Worksheet::new();
    // Excel limite le nom d'une feuille à 31 caractères, sans certains signes.
    let nom: String = nom.chars().filter(|c| !"[]:*?/\\".contains(*c)).take(31).collect();
    f.set_name(nom).map_err(ErreurApi::interne)?;
    let entete = Format::new().set_bold().set_background_color(Color::RGB(0xE4E8FF));
    for (i, c) in colonnes.iter().enumerate() {
        let i = i as u16;
        f.set_column_width(i, c.largeur).map_err(ErreurApi::interne)?;
        f.write_string_with_format(0, i, traduire(langue, c.titre, &[]), &entete)
            .map_err(ErreurApi::interne)?;
    }
    f.set_freeze_panes(1, 0).map_err(ErreurApi::interne)?;
    if langue == Langue::Ar {
        f.set_right_to_left(true);
    }
    Ok(f)
}

/// Valeur d'une cellule.
enum Cellule {
    Texte(String),
    Montant(i64),
    Instant(DateTime<Utc>),
}

fn ecrire_ligne(f: &mut Worksheet, ligne: u32, cellules: Vec<Cellule>) -> Result<(), ErreurApi> {
    let montant = Format::new().set_num_format("#,##0 \"DA\"");
    let date = Format::new().set_num_format("dd/mm/yyyy hh:mm");
    for (i, c) in cellules.into_iter().enumerate() {
        let i = i as u16;
        match c {
            Cellule::Texte(t) => f.write_string(ligne, i, t),
            Cellule::Montant(m) => f.write_number_with_format(ligne, i, m as f64, &montant),
            Cellule::Instant(d) => f.write_number_with_format(ligne, i, serie_excel(d), &date),
        }
        .map_err(ErreurApi::interne)?;
    }
    Ok(())
}

async fn exporter(
    State(etat): State<Etat>,
    Agence(moi, a): Agence,
    LangueRequete(langue): LangueRequete,
    Parametres(p): Parametres<Periode>,
) -> Result<Response, ErreurApi> {
    a.exiger("encaissements")?;
    let t = |cle: &str| traduire(langue, cle, &[]);
    let mut classeur = Workbook::new();

    type LigneResa = (
        String,
        Option<String>,
        String,
        String,
        DateTime<Utc>,
        DateTime<Utc>,
        String,
        String,
        Option<String>,
        Option<String>,
        i32,
        i32,
        i32,
    );
    let reservations: Vec<LigneResa> = sqlx::query_as(
        "SELECT r.code, f.numero, r.origine::text, r.statut::text, r.debut, r.fin,
                v.marque || ' ' || v.modele, v.immatriculation,
                coalesce(u.telephone, u.telephone_contact), e.raison_sociale, r.prix_total,
                coalesce((r.frais_retour->>'total')::int, 0), r.caution
         FROM reservations r
         JOIN vehicules v ON v.id = r.vehicule_id
         JOIN categories_vehicule c ON c.id = v.categorie_id
         LEFT JOIN utilisateurs u ON u.id = r.client_id
         LEFT JOIN entreprises e ON e.id = r.entreprise_id
         LEFT JOIN factures f ON f.reservation_id = r.id
         WHERE r.agence_id = $1 AND r.origine <> 'blocage' AND r.debut >= $2 AND r.debut < $3
         ORDER BY r.debut",
    )
    .bind(a.agence_id)
    .bind(p.debut)
    .bind(p.fin)
    .fetch_all(&etat.db)
    .await?;
    let mut f1 = feuille(
        &mut classeur,
        &t("loueur.nav.reservations"),
        &[
            col("loueur.reservations.code", 14.0),
            col("factures.facture", 15.0),
            col("loueur.reservations.origine", 12.0),
            col("commun.statut", 20.0),
            col("pdf.depart", 18.0),
            col("pdf.retour", 18.0),
            col("loueur.reservations.vehicule", 22.0),
            col("pdf.immatriculation", 16.0),
            col("loueur.reservations.client", 16.0),
            col("entreprises.facturee", 24.0),
            col("loueur.reservations.montant", 14.0),
            col("pdf.fraisRetour", 14.0),
            col("pdf.caution", 14.0),
        ],
        langue,
    )?;
    for (i, r) in reservations.into_iter().enumerate() {
        ecrire_ligne(
            &mut f1,
            i as u32 + 1,
            vec![
                Cellule::Texte(r.0),
                Cellule::Texte(r.1.unwrap_or_default()),
                Cellule::Texte(t(&format!("origines.{}", r.2))),
                Cellule::Texte(t(&format!("statutsReservation.{}", r.3))),
                Cellule::Instant(r.4),
                Cellule::Instant(r.5),
                Cellule::Texte(r.6),
                Cellule::Texte(r.7),
                Cellule::Texte(r.8.unwrap_or_default()),
                Cellule::Texte(r.9.unwrap_or_default()),
                Cellule::Montant(i64::from(r.10)),
                Cellule::Montant(i64::from(r.11)),
                Cellule::Montant(i64::from(r.12)),
            ],
        )?;
    }

    let paiements: Vec<(DateTime<Utc>, String, String, String, i32)> = sqlx::query_as(
        "SELECT p.created_at, r.code, p.type::text, p.moyen::text, p.montant
         FROM paiements p JOIN reservations r ON r.id = p.reservation_id
         WHERE p.agence_id = $1 AND p.created_at >= $2 AND p.created_at < $3
         ORDER BY p.created_at",
    )
    .bind(a.agence_id)
    .bind(p.debut)
    .bind(p.fin)
    .fetch_all(&etat.db)
    .await?;
    let mut f2 = feuille(
        &mut classeur,
        &t("loueur.reservations.paiements"),
        &[
            col("ui.date", 18.0),
            col("loueur.reservations.code", 14.0),
            col("loueur.entretien.type", 20.0),
            col("factures.moyen", 16.0),
            col("loueur.reservations.montant", 14.0),
        ],
        langue,
    )?;
    for (i, (le, code, type_, moyen, montant)) in paiements.into_iter().enumerate() {
        ecrire_ligne(
            &mut f2,
            i as u32 + 1,
            vec![
                Cellule::Instant(le),
                Cellule::Texte(code),
                Cellule::Texte(t(&format!("typesPaiement.{type_}"))),
                Cellule::Texte(t(&format!("moyensPaiement.{moyen}"))),
                Cellule::Montant(i64::from(montant)),
            ],
        )?;
    }

    let entretiens: Vec<(NaiveDate, String, String, String, Option<String>, i32)> = sqlx::query_as(
        "SELECT e.date, e.type::text, v.marque || ' ' || v.modele, v.immatriculation,
                    e.prestataire, e.cout
             FROM entretiens e JOIN vehicules v ON v.id = e.vehicule_id
             WHERE e.agence_id = $1 AND e.date >= $2 AND e.date < $3
             ORDER BY e.date",
    )
    .bind(a.agence_id)
    .bind(date_alger(p.debut))
    .bind(date_alger(p.fin))
    .fetch_all(&etat.db)
    .await?;
    let mut f3 = feuille(
        &mut classeur,
        &t("loueur.entretien.titre"),
        &[
            col("loueur.entretien.date", 14.0),
            col("loueur.entretien.type", 20.0),
            col("loueur.reservations.vehicule", 22.0),
            col("pdf.immatriculation", 16.0),
            col("loueur.entretien.prestataire", 20.0),
            col("loueur.entretien.cout", 14.0),
        ],
        langue,
    )?;
    for (i, (date, type_, vehicule, immatriculation, prestataire, cout)) in
        entretiens.into_iter().enumerate()
    {
        ecrire_ligne(
            &mut f3,
            i as u32 + 1,
            vec![
                Cellule::Texte(date.to_string()),
                Cellule::Texte(t(&format!("loueur.entretien.types.{type_}"))),
                Cellule::Texte(vehicule),
                Cellule::Texte(immatriculation),
                Cellule::Texte(prestataire.unwrap_or_default()),
                Cellule::Montant(i64::from(cout)),
            ],
        )?;
    }
    classeur.push_worksheet(f1);
    classeur.push_worksheet(f2);
    classeur.push_worksheet(f3);

    noter(
        &etat,
        "export.comptable",
        "agence",
        a.agence_id,
        a.agence_id,
        moi.id,
        json!({
            "debut": iso(&p.debut),
            "fin": iso(&p.fin),
        }),
    )
    .await?;
    let contenu = classeur.save_to_buffer().map_err(ErreurApi::interne)?;
    let nom = format!("export-{}-{}.xlsx", date_alger(p.debut), date_alger(p.fin));
    Ok((
        [
            (
                header::CONTENT_TYPE,
                "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet".to_string(),
            ),
            (header::CONTENT_DISPOSITION, format!("attachment; filename=\"{nom}\"")),
        ],
        contenu,
    )
        .into_response())
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    #[test]
    fn serie_excel_a_l_heure_d_alger() {
        // 1er janvier 2026 à 23 h UTC = 2 janvier minuit à Alger = série 46024.
        let d = chrono::Utc.with_ymd_and_hms(2026, 1, 1, 23, 0, 0).unwrap();
        assert_eq!(super::serie_excel(d), 46024.0);
    }
}
