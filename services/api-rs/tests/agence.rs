//! Tests de contrat de la partie 5 : inscription d'une agence, paramètres, points de retrait,
//! équipe, clients, flotte, tarifs, entretiens, tableau de bord et isolation par agence.

mod commun;

use commun::*;
use reqwest::StatusCode;
use serde_json::{Value, json};
use uuid::Uuid;

impl Contexte {
    async fn modifier(&self, chemin: &str, jeton: &str, corps: Value) -> Reponse {
        self.appeler("PATCH", chemin, jeton, Some(corps)).await
    }

    async fn supprimer(&self, chemin: &str, jeton: &str) -> Reponse {
        self.appeler("DELETE", chemin, jeton, None).await
    }

    async fn actions(&self, action: &str, agence: Uuid) -> i64 {
        sqlx::query_scalar(
            "SELECT count(*) FROM journal_actions WHERE action = $1 AND agence_id = $2",
        )
        .bind(action)
        .bind(agence)
        .fetch_one(&self.db)
        .await
        .unwrap()
    }
}

fn nif() -> String {
    let n: String = aleatoire().bytes().filter(u8::is_ascii_digit).map(char::from).collect();
    format!("1{n}00000000000000000")[..16].to_string()
}

#[tokio::test]
async fn inscription_d_une_agence() {
    let ctx = contexte!();
    let c = ctx.compte().await;
    let corps = |justificatifs: Value| {
        json!({
            "raisonSociale": "Béjaïa Auto Élite",
            "nif": nif(),
            "registreCommerce": "RC-06/00-12345",
            "wilaya": 6,
            "adresse": "Boulevard Krim Belkacem",
            "telephone": "0550 11 22 33",
            "justificatifs": justificatifs,
        })
    };
    // Fichier d'un autre utilisateur : refusé.
    let autre = format!("justificatif_agence/{}/{}.pdf", Uuid::new_v4(), Uuid::new_v4());
    let r = ctx.ecrire("/agences", &c.jeton, corps(json!([autre]))).await;
    assert_eq!(r.corps["code"], "FICHIER_INVALIDE");
    let r = ctx.ecrire("/agences", &c.jeton, json!({ "raisonSociale": "AB", "nif": "12" })).await;
    assert_eq!(r.statut, StatusCode::BAD_REQUEST);

    let mien = format!("justificatif_agence/{}/{}.pdf", c.id, Uuid::new_v4());
    let r = ctx.ecrire("/agences", &c.jeton, corps(json!([mien]))).await;
    assert_eq!(r.statut, StatusCode::CREATED, "{:?}", r.corps);
    assert_eq!(r.corps["statut"], "en_attente");
    assert_eq!(r.corps["telephone"], "+213550112233");
    assert!(r.corps["slug"].as_str().unwrap().starts_with("bejaia-auto-elite-"));
    assert_eq!(r.corps["justificatifs"], json!([mien]));

    let infos = ctx.lire("/agence", &c.jeton).await;
    assert_eq!(infos.statut, StatusCode::OK);
    assert_eq!(infos.corps["monRole"], "gerant");
    let points = ctx.lire("/agence/points-retrait", &c.jeton).await;
    assert_eq!(points.corps[0]["nom"], "Agence principale");
}

#[tokio::test]
async fn parametres_points_de_retrait_et_isolation() {
    let ctx = contexte!();
    let a = ctx.agence("validee").await;
    let gerant = ctx.membre(&a, "gerant", json!([])).await;
    let employe = ctx.membre(&a, "employe", json!([])).await;

    let r = ctx.modifier("/agence/parametres", &employe.jeton, json!({ "ageMinimum": 25 })).await;
    assert_eq!(r.statut, StatusCode::FORBIDDEN);
    let r = ctx
        .modifier(
            "/agence/parametres",
            &gerant.jeton,
            json!({ "battementMinutes": 60, "ageMinimum": 23 }),
        )
        .await;
    assert_eq!(r.statut, StatusCode::OK, "{:?}", r.corps);
    assert_eq!(
        (r.corps["battementMinutes"].clone(), r.corps["ageMinimum"].clone()),
        (json!(60), json!(23))
    );
    assert_eq!(ctx.actions("agence.parametres", a.id).await, 1);
    let logo = format!("logo/{}/{}.png", Uuid::new_v4(), Uuid::new_v4());
    let r = ctx.modifier("/agence/parametres", &gerant.jeton, json!({ "logoUrl": logo })).await;
    assert_eq!(r.corps["code"], "FICHIER_INVALIDE");

    let r = ctx
        .ecrire(
            "/agence/points-retrait",
            &gerant.jeton,
            json!({
                "nom": "Aéroport Abane Ramdane", "adresse": "Aéroport", "wilaya": 6,
                "commune": "Béjaïa", "lat": 36.712, "lon": 5.069,
                "horaires": { "sam": [["08:00", "18:00"]] },
            }),
        )
        .await;
    assert_eq!(r.statut, StatusCode::CREATED, "{:?}", r.corps);
    let id = r.corps["id"].as_str().unwrap().to_string();
    let r = ctx
        .ecrire(
            "/agence/points-retrait",
            &gerant.jeton,
            json!({
                "nom": "X1", "adresse": "Rue", "wilaya": 6, "commune": "Béjaïa",
                "horaires": { "lundi": [] },
            }),
        )
        .await;
    assert_eq!(r.statut, StatusCode::BAD_REQUEST);

    // Modification partielle : les horaires ne sont pas effacés (D48).
    let r = ctx
        .modifier(
            &format!("/agence/points-retrait/{id}"),
            &gerant.jeton,
            json!({ "nom": "Aéroport" }),
        )
        .await;
    assert_eq!(r.corps["nom"], "Aéroport");
    assert_eq!(r.corps["horaires"]["sam"], json!([["08:00", "18:00"]]));
    let liste = ctx.lire("/agence/points-retrait", &gerant.jeton).await;
    let point = liste.corps.as_array().unwrap().iter().find(|p| p["id"] == id.as_str()).unwrap();
    assert!((point["lat"].as_f64().unwrap() - 36.712).abs() < 1e-6);

    // Une autre agence ne voit ni ne modifie ce point.
    let b = ctx.agence("validee").await;
    let intrus = ctx.membre(&b, "gerant", json!([])).await;
    let r = ctx
        .modifier(
            &format!("/agence/points-retrait/{id}"),
            &intrus.jeton,
            json!({ "nom": "Pirate" }),
        )
        .await;
    assert_eq!(r.statut, StatusCode::NOT_FOUND);
    let r = ctx.supprimer(&format!("/agence/points-retrait/{id}"), &gerant.jeton).await;
    assert_eq!(r.statut, StatusCode::NO_CONTENT);
    let actif: bool = sqlx::query_scalar("SELECT actif FROM points_retrait WHERE id = $1")
        .bind(Uuid::parse_str(&id).unwrap())
        .fetch_one(&ctx.db)
        .await
        .unwrap();
    assert!(!actif);
}

#[tokio::test]
async fn equipe_journal_et_clients() {
    let ctx = contexte!();
    let a = ctx.agence("validee").await;
    let gerant = ctx.membre(&a, "gerant", json!([])).await;
    let r = ctx
        .ecrire("/agence/membres", &gerant.jeton, json!({ "nom": "Amrani", "prenom": "Lina" }))
        .await;
    assert_eq!(r.corps["details"][0]["message"], "validation.identifiant_membre");

    let email = nouvel_email();
    let r = ctx
        .ecrire(
            "/agence/membres",
            &gerant.jeton,
            json!({
                "email": email, "nom": "Amrani", "prenom": "Lina",
                "permissions": ["encaissements", "flotte.modifier"],
            }),
        )
        .await;
    assert_eq!(r.statut, StatusCode::CREATED, "{:?}", r.corps);
    let id = r.corps["id"].as_str().unwrap().to_string();
    // Désactiver ne touche ni au rôle ni aux permissions (D48).
    let r = ctx
        .modifier(&format!("/agence/membres/{id}"), &gerant.jeton, json!({ "actif": false }))
        .await;
    assert_eq!(r.corps["actif"], false);
    assert_eq!(r.corps["permissions"], json!(["encaissements", "flotte.modifier"]));
    let membres = ctx.lire("/agence/membres", &gerant.jeton).await;
    assert!(membres.corps.as_array().unwrap().iter().any(|m| m["email"] == email.as_str()));

    let journal = ctx.lire("/agence/journal", &gerant.jeton).await;
    assert_eq!(journal.corps[0]["j"]["action"], "equipe.modifier");
    let employe = ctx.membre(&a, "employe", json!([])).await;
    assert_eq!(ctx.lire("/agence/journal", &employe.jeton).await.statut, StatusCode::FORBIDDEN);

    // Fiche client : la liste noire est réservée au gérant.
    let client = ctx.compte().await;
    sqlx::query("INSERT INTO clients_agence (agence_id, utilisateur_id) VALUES ($1, $2)")
        .bind(a.id)
        .bind(client.id)
        .execute(&ctx.db)
        .await
        .unwrap();
    let chemin = format!("/agence/clients/{}", client.id);
    let r = ctx.modifier(&chemin, &employe.jeton, json!({ "listeNoire": true })).await;
    assert_eq!(r.statut, StatusCode::FORBIDDEN);
    let r =
        ctx.modifier(&chemin, &employe.jeton, json!({ "notesInternes": "Client fidèle" })).await;
    assert_eq!(r.corps["notesInternes"], "Client fidèle");
    let r = ctx
        .modifier(
            &chemin,
            &gerant.jeton,
            json!({ "listeNoire": true, "motifListeNoire": "Impayé" }),
        )
        .await;
    assert_eq!(r.corps["listeNoire"], true);
    assert_eq!(ctx.actions("client.liste_noire", a.id).await, 1);
    let fiche = ctx.lire(&chemin, &gerant.jeton).await;
    assert_eq!(fiche.corps["motifListeNoire"], "Impayé");
    assert_eq!(fiche.corps["historique"], json!([]));
    let liste = ctx.lire("/agence/clients?recherche=zzz-introuvable", &gerant.jeton).await;
    assert_eq!(liste.corps, json!([]));

    let b = ctx.agence("validee").await;
    let intrus = ctx.membre(&b, "gerant", json!([])).await;
    assert_eq!(ctx.lire(&chemin, &intrus.jeton).await.statut, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn flotte_et_tarifs() {
    let ctx = contexte!();
    let a = ctx.agence("validee").await;
    let gerant = ctx.membre(&a, "gerant", json!([])).await;
    let employe = ctx.membre(&a, "employe", json!([])).await;
    let vehicule = |immatriculation: &str| {
        json!({
            "pointRetraitId": a.point, "categorie": "citadine", "marque": "Dacia",
            "modele": "Sandero", "annee": 2023, "immatriculation": immatriculation,
            "boite": "manuelle", "carburant": "diesel", "places": 5,
            "options": { "climatisation": true },
        })
    };
    let immat = format!("{} 106 06", &aleatoire()[..6]);
    let r = ctx.ecrire("/agence/vehicules", &employe.jeton, vehicule(&immat)).await;
    assert_eq!(r.statut, StatusCode::FORBIDDEN);
    let r = ctx.ecrire("/agence/vehicules", &gerant.jeton, vehicule(&immat)).await;
    assert_eq!(r.statut, StatusCode::CREATED, "{:?}", r.corps);
    assert_eq!(r.corps["immatriculation"], immat.to_uppercase());
    assert_eq!(r.corps["statut"], "disponible");
    let id = r.corps["id"].as_str().unwrap().to_string();
    let r = ctx.ecrire("/agence/vehicules", &gerant.jeton, vehicule(&immat)).await;
    assert_eq!(r.corps["code"], "IMMATRICULATION_EXISTANTE");

    let r = ctx
        .modifier(
            &format!("/agence/vehicules/{id}"),
            &gerant.jeton,
            json!({ "kilometrage": 12000 }),
        )
        .await;
    assert_eq!(r.corps["kilometrage"], 12000);
    assert_eq!(r.corps["options"], json!({ "climatisation": true }));
    let liste = ctx.lire("/agence/vehicules", &gerant.jeton).await;
    let v = liste.corps.as_array().unwrap().iter().find(|v| v["id"] == id.as_str()).unwrap();
    assert_eq!(
        (v["categorie"].clone(), v["pointRetrait"].clone(), v["nbPhotos"].clone()),
        (json!("citadine"), json!("Agence centre"), json!(0))
    );

    let r = ctx
        .ecrire(
            "/agence/tarifs",
            &gerant.jeton,
            json!({ "prixJour": 5000, "vehiculeId": id, "categorie": "citadine" }),
        )
        .await;
    assert_eq!(r.corps["details"][0]["message"], "validation.tarif_cible");
    let r = ctx
        .ecrire(
            "/agence/tarifs",
            &gerant.jeton,
            json!({
                "categorie": "citadine", "prixJour": 5000,
                "paliers": [{ "aPartirDeJours": 7, "prixJour": 4500 }],
                "supplements": { "siegeBebe": { "parJour": 300 } },
            }),
        )
        .await;
    assert_eq!(r.statut, StatusCode::CREATED, "{:?}", r.corps);
    let tarif = r.corps["id"].as_str().unwrap().to_string();
    let r = ctx
        .modifier(
            &format!("/agence/tarifs/{tarif}"),
            &gerant.jeton,
            json!({ "categorie": "citadine", "prixJour": 5500 }),
        )
        .await;
    assert_eq!(r.corps["prixJour"], 5500);
    assert_eq!(ctx.actions("tarif.modifier", a.id).await, 1);
    let tarifs = ctx.lire("/agence/tarifs", &gerant.jeton).await;
    assert_eq!(tarifs.corps[0]["categorie"], "citadine");

    // Isolation : une autre agence ne voit ni le véhicule ni le tarif.
    let b = ctx.agence("validee").await;
    let intrus = ctx.membre(&b, "gerant", json!([])).await;
    assert_eq!(
        ctx.lire(&format!("/agence/vehicules/{id}"), &intrus.jeton).await.statut,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        ctx.supprimer(&format!("/agence/tarifs/{tarif}"), &intrus.jeton).await.statut,
        StatusCode::NOT_FOUND
    );

    let r = ctx.supprimer(&format!("/agence/tarifs/{tarif}"), &gerant.jeton).await;
    assert_eq!(r.statut, StatusCode::NO_CONTENT);
    let detail = ctx.lire(&format!("/agence/vehicules/{id}"), &gerant.jeton).await;
    assert_eq!(
        (detail.corps["photos"].clone(), detail.corps["tarifs"].clone()),
        (json!([]), json!([]))
    );
    let r = ctx.supprimer(&format!("/agence/vehicules/{id}"), &gerant.jeton).await;
    assert_eq!(r.statut, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn entretiens_rappels_et_rentabilite() {
    let ctx = contexte!();
    let a = ctx.agence("validee").await;
    let gerant = ctx.membre(&a, "gerant", json!([])).await;
    let v = ctx.vehicule(&a, Some(5000), true).await;
    let r = ctx
        .ecrire(
            "/agence/entretiens",
            &gerant.jeton,
            json!({
                "vehiculeId": v, "type": "vidange", "date": "2026-01-10",
                "prochaineEcheanceDate": "2025-12-01",
            }),
        )
        .await;
    assert_eq!(r.corps["details"][0]["message"], "validation.echeance_avant_date");
    let r = ctx
        .ecrire(
            "/agence/entretiens",
            &gerant.jeton,
            json!({
                "vehiculeId": v, "type": "vidange", "date": "2025-01-10", "kilometrage": 40000,
                "cout": 8000,
            }),
        )
        .await;
    assert_eq!(r.statut, StatusCode::CREATED, "{:?}", r.corps);
    assert_eq!(r.corps["prochaineEcheanceDate"], "2026-01-10");
    assert_eq!(r.corps["prochaineEcheanceKm"], 50000);
    let km: i32 = sqlx::query_scalar("SELECT kilometrage FROM vehicules WHERE id = $1")
        .bind(v)
        .fetch_one(&ctx.db)
        .await
        .unwrap();
    assert_eq!(km, 40000);

    let rappels = ctx.lire("/agence/entretiens/rappels", &gerant.jeton).await;
    assert_eq!(rappels.corps[0]["niveau"], "en_retard");
    assert_eq!(rappels.corps[0]["kmRestants"], 10000);
    assert_eq!(rappels.corps[0]["vehicule"], "Renault Clio");
    let liste = ctx.lire(&format!("/agence/entretiens?vehiculeId={v}"), &gerant.jeton).await;
    assert_eq!(liste.corps.as_array().unwrap().len(), 1);

    let r = ctx.lire(&format!("/agence/vehicules/{v}/rentabilite"), &gerant.jeton).await;
    assert_eq!(
        r.corps,
        json!({
            "vehiculeId": v, "locations": 0, "revenus": 0, "couts": 8000, "marge": -8000,
            "tauxMarge": null,
        })
    );
    let tdb = ctx.lire("/agence/tableau-de-bord", &gerant.jeton).await;
    assert_eq!(tdb.statut, StatusCode::OK, "{:?}", tdb.corps);
    assert_eq!(tdb.corps["chiffreAffairesMois"], 0);
    let planning = ctx
        .lire(
            &format!(
                "/agence/planning?debut={}&fin={}",
                q(&iso(jour(0, 10))),
                q(&iso(jour(7, 10)))
            ),
            &gerant.jeton,
        )
        .await;
    assert_eq!(planning.statut, StatusCode::OK, "{:?}", planning.corps);
    assert_eq!(planning.corps["vehicules"][0]["id"], json!(v));
}
