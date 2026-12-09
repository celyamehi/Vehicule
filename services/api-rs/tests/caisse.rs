//! Tests de contrat de la partie 6 : dépenses, caisse, statistiques, amendes (conducteur
//! responsable), export Excel et clients entreprises, avec l'isolation par agence.

mod commun;

use chrono::{DateTime, Duration, Utc};
use commun::*;
use reqwest::StatusCode;
use serde_json::{Value, json};
use uuid::Uuid;

impl Contexte {
    async fn modifier(&self, chemin: &str, jeton: &str, corps: Value) -> Reponse {
        self.appeler("PATCH", chemin, jeton, Some(corps)).await
    }

    /// Location terminée (au comptoir) d'un client, sur [debut, fin).
    async fn location(
        &self,
        a: &Agence,
        vehicule: Uuid,
        client: Uuid,
        debut: DateTime<Utc>,
        fin: DateTime<Utc>,
        prix: i32,
    ) -> Uuid {
        sqlx::query_scalar(
            "INSERT INTO reservations (code, agence_id, vehicule_id, client_id, debut, fin,
                                       origine, statut, politique_annulation, prix_total,
                                       depart_le, retour_le)
             VALUES ($1, $2, $3, $4, $5, $6, 'comptoir', 'terminee', 'moderee', $7, $5, $6)
             RETURNING id",
        )
        .bind(format!("T-{}", &aleatoire()[..10]))
        .bind(a.id)
        .bind(vehicule)
        .bind(client)
        .bind(debut)
        .bind(fin)
        .bind(prix)
        .fetch_one(&self.db)
        .await
        .unwrap()
    }

    async fn paiement(&self, a: &Agence, r: Uuid, type_: &str, moyen: &str, montant: i32) {
        sqlx::query(
            "INSERT INTO paiements (agence_id, reservation_id, type, moyen, montant, statut)
             VALUES ($1, $2, $3::type_paiement, $4::moyen_paiement, $5, 'reussi')",
        )
        .bind(a.id)
        .bind(r)
        .bind(type_)
        .bind(moyen)
        .bind(montant)
        .execute(&self.db)
        .await
        .unwrap();
    }
}

fn aujourdhui() -> String {
    (Utc::now() + Duration::hours(1)).date_naive().to_string()
}

#[tokio::test]
async fn depenses_caisse_et_statistiques() {
    let ctx = contexte!();
    let a = ctx.agence("validee").await;
    let gerant = ctx.membre(&a, "gerant", json!([])).await;
    let employe = ctx.membre(&a, "employe", json!([])).await;
    let v = ctx.vehicule(&a, Some(5000), true).await;
    let client = ctx.compte().await;
    let r = ctx.location(&a, v, client.id, jour(-3, 10), jour(-1, 10), 10_000).await;
    ctx.paiement(&a, r, "acompte", "especes", 6000).await;
    ctx.paiement(&a, r, "solde", "cib", 4000).await;
    ctx.paiement(&a, r, "caution", "especes", 30000).await;
    ctx.paiement(&a, r, "remboursement", "especes", 1000).await;

    let jour_ = aujourdhui();
    let debut = (Utc::now() + Duration::hours(1) - Duration::days(10)).date_naive();
    let periode = format!("du={debut}&au={jour_}");
    let r = ctx
        .ecrire(
            "/agence/depenses",
            &employe.jeton,
            json!({
                "categorie": "lavage", "libelle": "Lavage", "montant": 500, "date": jour_,
            }),
        )
        .await;
    assert_eq!(r.statut, StatusCode::FORBIDDEN);
    let r = ctx
        .ecrire(
            "/agence/depenses",
            &gerant.jeton,
            json!({
                "categorie": "carburant", "libelle": "Plein", "montant": 2000.5, "date": jour_,
            }),
        )
        .await;
    assert_eq!(r.corps["details"][0]["message"], "validation.entier");
    let r = ctx
        .ecrire(
            "/agence/depenses",
            &gerant.jeton,
            json!({
                "categorie": "carburant", "libelle": "Plein", "montant": 2000, "date": jour_,
                "vehiculeId": v, "moyen": "especes",
            }),
        )
        .await;
    assert_eq!(r.statut, StatusCode::CREATED, "{:?}", r.corps);
    let depense = r.corps["id"].as_str().unwrap().to_string();
    ctx.ecrire("/agence/entretiens", &gerant.jeton, json!({
        "vehiculeId": v, "type": "reparation", "date": jour_, "cout": 3000, "prestataire": "Garage",
    }))
    .await;

    let liste = ctx.lire(&format!("/agence/depenses?{periode}"), &gerant.jeton).await;
    let origines: Vec<&str> =
        liste.corps.as_array().unwrap().iter().map(|d| d["origine"].as_str().unwrap()).collect();
    assert_eq!(origines.len(), 2, "{:?}", liste.corps);
    assert!(origines.contains(&"depense") && origines.contains(&"entretien"));

    let caisse = ctx.lire(&format!("/agence/caisse?{periode}"), &gerant.jeton).await;
    assert_eq!(caisse.statut, StatusCode::OK, "{:?}", caisse.corps);
    assert_eq!(caisse.corps["entrees"], 10_000);
    assert_eq!(caisse.corps["sorties"], 1000 + 2000 + 3000);
    assert_eq!(caisse.corps["solde"], 4000);
    assert_eq!(caisse.corps["cautionsDetenues"], 30_000);
    let especes = caisse.corps["parMoyen"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["moyen"] == "especes")
        .unwrap()
        .clone();
    assert_eq!(
        especes,
        json!({ "moyen": "especes", "entrees": 6000, "sorties": 3000, "solde": 3000 })
    );
    assert_eq!(caisse.corps["mouvements"].as_array().unwrap().len(), 6);

    let stats = ctx.lire(&format!("/agence/statistiques/vehicules?{periode}"), &gerant.jeton).await;
    assert_eq!(stats.statut, StatusCode::OK, "{:?}", stats.corps);
    assert_eq!(stats.corps["jours"], 11);
    assert_eq!(stats.corps["plusRentables"][0]["revenus"], 10_000);
    assert_eq!(stats.corps["plusRentables"][0]["couts"], 5000);
    assert_eq!(stats.corps["plusRentables"][0]["joursLoues"], 2.0);
    assert_eq!(stats.corps["totaux"]["marge"], 5000);

    let r = ctx.lire("/agence/caisse?du=2026-02-10&au=2026-02-01", &gerant.jeton).await;
    assert_eq!(r.corps["details"][0]["message"], "validation.fin_avant_debut");

    // Une autre agence ne peut ni modifier ni supprimer la dépense.
    let b = ctx.agence("validee").await;
    let intrus = ctx.membre(&b, "gerant", json!([])).await;
    let r =
        ctx.appeler("DELETE", &format!("/agence/depenses/{depense}"), &intrus.jeton, None).await;
    assert_eq!(r.statut, StatusCode::NOT_FOUND);
    let r =
        ctx.appeler("DELETE", &format!("/agence/depenses/{depense}"), &gerant.jeton, None).await;
    assert_eq!(r.statut, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn amendes_et_export_excel() {
    let ctx = contexte!();
    let a = ctx.agence("validee").await;
    let gerant = ctx.membre(&a, "gerant", json!([])).await;
    let v = ctx.vehicule(&a, Some(5000), true).await;
    let client = ctx.compte().await;
    let r = ctx.location(&a, v, client.id, jour(-5, 10), jour(-2, 10), 15_000).await;

    let infraction = iso(jour(-4, 14));
    let apercu = ctx
        .lire(
            &format!(
                "/agence/amendes/responsable?vehiculeId={v}&dateInfraction={}",
                q(&infraction)
            ),
            &gerant.jeton,
        )
        .await;
    assert_eq!(apercu.corps["reservationId"], json!(r));
    assert_eq!(apercu.corps["clientId"], json!(client.id));
    let personne = ctx
        .lire(
            &format!(
                "/agence/amendes/responsable?vehiculeId={v}&dateInfraction={}",
                q(&iso(jour(-20, 10)))
            ),
            &gerant.jeton,
        )
        .await;
    assert_eq!(personne.corps, Value::Null);

    let m = ctx
        .ecrire("/agence/amendes", &gerant.jeton, json!({
            "vehiculeId": v, "dateInfraction": infraction, "montant": 2000, "motif": "Excès de vitesse",
        }))
        .await;
    assert_eq!(m.statut, StatusCode::CREATED, "{:?}", m.corps);
    assert_eq!(m.corps["reservationId"], json!(r));
    assert_eq!(m.corps["statut"], "a_traiter");
    let id = m.corps["id"].as_str().unwrap().to_string();
    let m = ctx
        .modifier(
            &format!("/agence/amendes/{id}"),
            &gerant.jeton,
            json!({ "statut": "refacturee" }),
        )
        .await;
    assert_eq!(m.corps["statut"], "refacturee");
    let liste = ctx.lire("/agence/amendes", &gerant.jeton).await;
    assert_eq!(liste.corps[0]["vehicule"], "Renault Clio");

    let chemin = format!(
        "{}/agence/export.xlsx?debut={}&fin={}",
        ctx.url,
        q(&iso(jour(-10, 10))),
        q(&iso(jour(1, 10)))
    );
    let rep = ctx.http.get(&chemin).bearer_auth(&gerant.jeton).send().await.unwrap();
    assert_eq!(rep.status(), StatusCode::OK);
    assert!(rep.headers()["content-disposition"].to_str().unwrap().starts_with("attachment;"));
    let octets = rep.bytes().await.unwrap();
    assert_eq!(&octets[..2], b"PK");
}

#[tokio::test]
async fn entreprises_et_rattachement() {
    let ctx = contexte!();
    let a = ctx.agence("validee").await;
    let gerant = ctx.membre(&a, "gerant", json!([])).await;
    let employe = ctx.membre(&a, "employe", json!(["reservations.creer"])).await;
    let r = ctx
        .ecrire(
            "/agence/entreprises",
            &employe.jeton,
            json!({ "raisonSociale": "Sonatrach", "nif": "12" }),
        )
        .await;
    assert_eq!(r.corps["details"][0]["message"], "validation.nif");
    let r = ctx
        .ecrire("/agence/entreprises", &employe.jeton, json!({
            "raisonSociale": " Cevital ", "nif": "", "telephone": "", "email": "contact@cevital.dz",
        }))
        .await;
    assert_eq!(r.statut, StatusCode::CREATED, "{:?}", r.corps);
    assert_eq!(
        (r.corps["raisonSociale"].clone(), r.corps["nif"].clone()),
        (json!("Cevital"), Value::Null)
    );
    let id = r.corps["id"].as_str().unwrap().to_string();

    let v = ctx.vehicule(&a, Some(5000), true).await;
    let client = ctx.compte().await;
    let resa = ctx.location(&a, v, client.id, jour(-3, 10), jour(-1, 10), 9000).await;
    ctx.paiement(&a, resa, "acompte", "virement", 4000).await;
    let rattache = ctx
        .modifier(
            &format!("/agence/reservations/{resa}/entreprise"),
            &employe.jeton,
            json!({ "entrepriseId": id }),
        )
        .await;
    assert_eq!(rattache.corps["entrepriseId"], id.as_str());

    let fiche = ctx.lire(&format!("/agence/entreprises/{id}"), &gerant.jeton).await;
    assert_eq!(fiche.corps["chiffreAffaires"], 9000);
    assert_eq!(fiche.corps["resteAPayer"], 5000);
    assert_eq!(fiche.corps["historique"][0]["vehicule"], "Renault Clio");
    let liste = ctx.lire("/agence/entreprises?recherche=cevi", &gerant.jeton).await;
    assert_eq!(liste.corps[0]["locations"], 1);

    let chemin = format!("/agence/entreprises/{id}");
    let r = ctx
        .modifier(
            &chemin,
            &employe.jeton,
            json!({ "raisonSociale": "Cevital", "listeNoire": true }),
        )
        .await;
    assert_eq!(r.statut, StatusCode::FORBIDDEN);
    let r = ctx
        .modifier(&chemin, &gerant.jeton, json!({ "raisonSociale": "Cevital", "listeNoire": true }))
        .await;
    assert_eq!(r.corps["listeNoire"], true);
    let r = ctx
        .modifier(
            &format!("/agence/reservations/{resa}/entreprise"),
            &employe.jeton,
            json!({ "entrepriseId": id }),
        )
        .await;
    assert_eq!(r.corps["code"], "CLIENT_LISTE_NOIRE");
    let r = ctx.appeler("DELETE", &chemin, &gerant.jeton, None).await;
    assert_eq!(r.corps["code"], "CONFLIT");

    let b = ctx.agence("validee").await;
    let intrus = ctx.membre(&b, "gerant", json!([])).await;
    assert_eq!(ctx.lire(&chemin, &intrus.jeton).await.statut, StatusCode::NOT_FOUND);
    let r = ctx
        .modifier(
            &format!("/agence/reservations/{resa}/entreprise"),
            &intrus.jeton,
            json!({ "entrepriseId": null }),
        )
        .await;
    assert_eq!(r.statut, StatusCode::NOT_FOUND);
}
