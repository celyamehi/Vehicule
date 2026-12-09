//! Tests de contrat des parties 7 à 9 : états des lieux, contrats et factures (PDF), avis,
//! messagerie, temps réel et back-office administrateur.

mod commun;

use chrono::{Duration, Utc};
use commun::*;
use reqwest::StatusCode;
use serde_json::{Value, json};
use uuid::Uuid;

/// PNG 1×1 en data URL (signature).
const SIGNATURE: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAAC0lEQVR4nGNgAAIAAAUAAXpeqz8AAAAASUVORK5CYII=";

impl Contexte {
    /// Réservation au comptoir d'un client, au statut voulu.
    async fn reservation(&self, a: &Agence, vehicule: Uuid, client: Uuid, statut: &str) -> Uuid {
        let retour = (statut == "terminee").then(|| Utc::now() - Duration::days(1));
        sqlx::query_scalar(
            "INSERT INTO reservations (code, agence_id, vehicule_id, client_id, debut, fin,
                                       origine, statut, politique_annulation, prix_total,
                                       caution, detail_prix, retour_le)
             VALUES ($1, $2, $3, $4, $5, $6, 'comptoir', $7::statut_reservation, 'moderee',
                     15000, 30000, $8, $9)
             RETURNING id",
        )
        .bind(format!("D-{}", &aleatoire()[..10]))
        .bind(a.id)
        .bind(vehicule)
        .bind(client)
        .bind(jour(2, 10))
        .bind(jour(5, 10))
        .bind(statut)
        .bind(json!({ "jours": 3, "prixJourApplique": 5000, "sousTotalLocation": 15000,
                      "options": [], "fraisLivraison": 0, "total": 15000, "caution": 30000 }))
        .bind(retour)
        .fetch_one(&self.db)
        .await
        .unwrap()
    }

    /// Réponse binaire (PDF) : statut, type de contenu et octets.
    async fn binaire(&self, chemin: &str, jeton: &str) -> (StatusCode, String, Vec<u8>) {
        let r = self.http.get(format!("{}{chemin}", self.url)).bearer_auth(jeton).send().await;
        let r = r.unwrap();
        let statut = r.status();
        let type_ = r
            .headers()
            .get("content-type")
            .map(|t| t.to_str().unwrap().to_string())
            .unwrap_or_default();
        (statut, type_, r.bytes().await.unwrap().to_vec())
    }

    async fn admin(&self) -> Compte {
        let c = self.compte().await;
        sqlx::query("UPDATE utilisateurs SET role_plateforme = 'admin' WHERE id = $1")
            .bind(c.id)
            .execute(&self.db)
            .await
            .unwrap();
        c
    }
}

fn annee() -> String {
    (Utc::now() + Duration::hours(1)).format("%Y").to_string()
}

#[tokio::test]
async fn etats_des_lieux_contrat_et_facture() {
    let ctx = contexte!();
    let a = ctx.agence("validee").await;
    let autre = ctx.agence("validee").await;
    let gerant = ctx.membre(&a, "gerant", json!([])).await;
    let employe = ctx.membre(&a, "employe", json!([])).await;
    let etranger = ctx.membre(&autre, "gerant", json!([])).await;
    let client = ctx.compte().await;
    let v = ctx.vehicule(&a, Some(5000), true).await;
    let r = ctx.reservation(&a, v, client.id, "confirmee").await;

    let edl = json!({
        "moment": "depart", "kilometrage": 42000, "carburant": 6,
        "dommages": [{ "id": "d1", "zone": "avant", "x": 0.2, "y": 0.3, "type": "rayure" }],
        "signatureClient": SIGNATURE,
    });
    let chemin = format!("/agence/reservations/{r}/etat-des-lieux");
    let refus = ctx.ecrire(&chemin, &employe.jeton, edl.clone()).await;
    assert_eq!(refus.statut, StatusCode::FORBIDDEN);
    let mauvais = ctx
        .ecrire(
            &chemin,
            &gerant.jeton,
            json!({ "moment": "depart", "kilometrage": 1,
            "carburant": 9, "signatureClient": "pas une image" }),
        )
        .await;
    assert_eq!(mauvais.statut, StatusCode::BAD_REQUEST);
    let messages: Vec<&str> = mauvais.corps["details"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["message"].as_str().unwrap())
        .collect();
    assert!(messages.contains(&"validation.image"), "{messages:?}");
    let retour = ctx
        .ecrire(
            &chemin,
            &gerant.jeton,
            json!({ "moment": "retour", "kilometrage": 42500,
            "carburant": 4, "signatureClient": SIGNATURE }),
        )
        .await;
    assert_eq!(retour.corps["code"], "TRANSITION_INTERDITE");
    let cree = ctx.ecrire(&chemin, &gerant.jeton, edl.clone()).await;
    assert_eq!(cree.statut, StatusCode::OK, "{:?}", cree.corps);
    assert_eq!(cree.corps["kilometrage"], 42000);
    assert!(cree.corps["signatureClient"]["image"].as_str().unwrap().starts_with("signatures/"));
    // Une nouvelle saisie remplace la précédente (une seule ligne par moment).
    let maj = ctx
        .ecrire(
            &chemin,
            &gerant.jeton,
            json!({ "moment": "depart", "kilometrage": 42010,
            "carburant": 6, "signatureClient": SIGNATURE }),
        )
        .await;
    assert_eq!(maj.corps["id"], cree.corps["id"]);
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM journal_actions WHERE entite_id = $1 AND action = 'etat_des_lieux.depart'")
        .bind(r)
        .fetch_one(&ctx.db)
        .await
        .unwrap();
    assert_eq!(n, 2);

    let (statut, type_, pdf) =
        ctx.binaire(&format!("/reservations/{r}/etat-des-lieux/depart/pdf"), &client.jeton).await;
    assert_eq!(statut, StatusCode::OK);
    assert_eq!(type_, "application/pdf");
    assert!(pdf.starts_with(b"%PDF"));
    let (statut, _, _) =
        ctx.binaire(&format!("/reservations/{r}/etat-des-lieux/depart/pdf"), &etranger.jeton).await;
    assert_eq!(statut, StatusCode::NOT_FOUND);
    let (statut, _, _) =
        ctx.binaire(&format!("/reservations/{r}/etat-des-lieux/retour/pdf"), &client.jeton).await;
    assert_eq!(statut, StatusCode::NOT_FOUND);

    // Contrat : brouillon avant signature, puis numéro et empreinte.
    assert_eq!(ctx.lire(&format!("/contrats/{r}"), &client.jeton).await.corps, Value::Null);
    let (statut, _, brouillon) = ctx.binaire(&format!("/contrats/{r}/pdf"), &client.jeton).await;
    assert_eq!(statut, StatusCode::OK);
    assert!(brouillon.starts_with(b"%PDF"));
    let signer = format!("/agence/reservations/{r}/contrat/signer");
    let refus = ctx.ecrire(&signer, &etranger.jeton, json!({ "signatureClient": SIGNATURE })).await;
    assert_eq!(refus.statut, StatusCode::NOT_FOUND);
    let c = ctx
        .ecrire(
            &signer,
            &gerant.jeton,
            json!({
                "signatureClient": SIGNATURE, "signatureAgence": SIGNATURE,
            }),
        )
        .await;
    assert_eq!(c.statut, StatusCode::OK, "{:?}", c.corps);
    assert_eq!(c.corps["numero"], format!("{}-00001", annee()));
    assert_eq!(c.corps["empreintePdf"].as_str().unwrap().len(), 64);
    assert_eq!(c.corps["signatureAgence"]["parUtilisateurId"], json!(gerant.id));
    let resigne = ctx.ecrire(&signer, &gerant.jeton, json!({ "signatureClient": SIGNATURE })).await;
    assert_eq!(resigne.corps["numero"], c.corps["numero"]);
    let infos = ctx.lire(&format!("/contrats/{r}"), &client.jeton).await;
    assert_eq!(infos.corps["numero"], c.corps["numero"]);
    let (_, _, signe) = ctx.binaire(&format!("/contrats/{r}/pdf"), &gerant.jeton).await;
    assert!(signe.starts_with(b"%PDF"));

    // Facture : numérotée une seule fois par agence.
    let chemin = format!("/agence/reservations/{r}/facture/pdf");
    let (statut, type_, f) = ctx.binaire(&chemin, &gerant.jeton).await;
    assert_eq!(statut, StatusCode::OK);
    assert_eq!(type_, "application/pdf");
    assert!(f.starts_with(b"%PDF"));
    ctx.binaire(&chemin, &gerant.jeton).await;
    let numeros: Vec<String> =
        sqlx::query_scalar("SELECT numero FROM factures WHERE reservation_id = $1")
            .bind(r)
            .fetch_all(&ctx.db)
            .await
            .unwrap();
    assert_eq!(numeros, vec![format!("F-{}-00001", annee())]);
    let (statut, _, _) = ctx.binaire(&chemin, &etranger.jeton).await;
    assert_eq!(statut, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn avis_et_messagerie() {
    let ctx = contexte!();
    let a = ctx.agence("validee").await;
    let gerant = ctx.membre(&a, "gerant", json!([])).await;
    let client = ctx.compte().await;
    let intrus = ctx.compte().await;
    let admin = ctx.admin().await;
    let v = ctx.vehicule(&a, Some(5000), true).await;
    let r = ctx.reservation(&a, v, client.id, "terminee").await;
    let v2 = ctx.vehicule(&a, Some(5000), true).await;
    let en_cours = ctx.reservation(&a, v2, client.id, "confirmee").await;

    let chemin = format!("/moi/reservations/{r}/avis");
    let etat = ctx.lire(&chemin, &client.jeton).await;
    assert_eq!(etat.corps, json!({ "avis": null, "possible": true }));
    assert_eq!(ctx.lire(&chemin, &intrus.jeton).await.statut, StatusCode::NOT_FOUND);
    let trop_tot = ctx
        .ecrire(&format!("/moi/reservations/{en_cours}/avis"), &client.jeton, json!({ "note": 5 }))
        .await;
    assert_eq!(trop_tot.corps["code"], "TRANSITION_INTERDITE");
    let invalide = ctx.ecrire(&chemin, &client.jeton, json!({ "note": 6 })).await;
    assert_eq!(invalide.statut, StatusCode::BAD_REQUEST);
    let avis =
        ctx.ecrire(&chemin, &client.jeton, json!({ "note": 4, "commentaire": "Bien" })).await;
    assert_eq!(avis.statut, StatusCode::CREATED, "{:?}", avis.corps);
    let id = avis.corps["id"].as_str().unwrap().to_string();
    let double = ctx.ecrire(&chemin, &client.jeton, json!({ "note": 5 })).await;
    assert_eq!(double.corps["code"], "CONFLIT");
    assert_eq!(ctx.lire(&chemin, &client.jeton).await.corps["possible"], false);

    let public = ctx.get(&format!("/agences/{}/avis", a.id), None).await;
    assert_eq!(public.corps["moyenne"], 4.0);
    assert_eq!(public.corps["nombre"], 1);
    assert_eq!(public.corps["repartition"][1], json!({ "note": 4, "nombre": 1 }));
    assert!(
        public.corps["avis"][0]["auteur"].is_null()
            || public.corps["avis"][0]["auteur"].is_string()
    );

    let rep = ctx
        .ecrire(
            &format!("/agence/avis/{id}/reponse"),
            &gerant.jeton,
            json!({ "reponse": "Merci !" }),
        )
        .await;
    assert_eq!(rep.statut, StatusCode::OK, "{:?}", rep.corps);
    assert_eq!(rep.corps["reponseAgence"], "Merci !");
    let liste = ctx.lire("/agence/avis", &gerant.jeton).await;
    assert!(liste.corps[0]["code"].is_string());
    let sig = ctx.ecrire(&format!("/agence/avis/{id}/signaler"), &gerant.jeton, json!({})).await;
    assert_eq!(sig.corps["signale"], true);
    assert_eq!(
        ctx.lire("/admin/avis?signales=true", &gerant.jeton).await.statut,
        StatusCode::FORBIDDEN
    );
    let signales = ctx.lire("/admin/avis?signales=true", &admin.jeton).await;
    assert!(signales.corps.as_array().unwrap().iter().any(|x| x["id"] == json!(id)));
    let m = ctx
        .ecrire(
            &format!("/admin/avis/{id}/decision"),
            &admin.jeton,
            json!({ "decision": "masquer" }),
        )
        .await;
    assert_eq!(m.corps["statut"], "masque");
    assert_eq!(m.corps["signale"], false);
    assert_eq!(ctx.get(&format!("/agences/{}/avis", a.id), None).await.corps["nombre"], 0);

    // Messagerie : le badge de non-lus disparaît quand l'agence ouvre le fil.
    let fil = format!("/moi/reservations/{r}/messages");
    let vide = ctx.ecrire(&fil, &client.jeton, json!({ "texte": "" })).await;
    assert_eq!(vide.statut, StatusCode::BAD_REQUEST);
    let msg = ctx.ecrire(&fil, &client.jeton, json!({ "texte": "Bonjour" })).await;
    assert_eq!(msg.statut, StatusCode::CREATED, "{:?}", msg.corps);
    assert_eq!(msg.corps["auteur"], "client");
    let non_lus = ctx.lire("/agence/messages/non-lus", &gerant.jeton).await;
    assert_eq!(non_lus.corps, json!([{ "reservationId": r, "n": 1 }]));
    let conv = ctx.lire("/agence/conversations", &gerant.jeton).await;
    assert_eq!(conv.corps[0]["nonLus"], 1);
    assert_eq!(conv.corps[0]["dernierTexte"], "Bonjour");
    let lu = ctx.lire(&format!("/agence/reservations/{r}/messages"), &gerant.jeton).await;
    assert!(lu.corps[0]["luLe"].is_string());
    assert_eq!(ctx.lire("/agence/messages/non-lus", &gerant.jeton).await.corps, json!([]));
    let reponse = ctx
        .ecrire(
            &format!("/agence/reservations/{r}/messages"),
            &gerant.jeton,
            json!({ "texte": "Oui ?" }),
        )
        .await;
    assert_eq!(reponse.corps["auteur"], "agence");
    let vu = ctx.lire(&fil, &client.jeton).await;
    assert_eq!(vu.corps.as_array().unwrap().len(), 2);
    assert_eq!(
        ctx.lire(&format!("/moi/reservations/{r}/messages"), &intrus.jeton).await.statut,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn back_office_administrateur() {
    let ctx = contexte!();
    let a = ctx.agence("en_attente").await;
    let gerant = ctx.membre(&a, "gerant", json!([])).await;
    let admin = ctx.admin().await;
    let client = ctx.compte().await;

    assert_eq!(ctx.lire("/admin/agences", &gerant.jeton).await.statut, StatusCode::FORBIDDEN);
    let attente = ctx.lire("/admin/agences?statut=en_attente", &admin.jeton).await;
    let ligne = attente.corps.as_array().unwrap().iter().find(|x| x["id"] == json!(a.id)).cloned();
    let ligne = ligne.expect("agence en attente listée");
    assert_eq!(ligne["telephoneGerant"], json!(gerant.email));
    assert_eq!(
        ctx.lire("/admin/agences?statut=autre", &admin.jeton).await.statut,
        StatusCode::BAD_REQUEST
    );
    let fiche = ctx.lire(&format!("/admin/agences/{}", a.id), &admin.jeton).await;
    assert_eq!(fiche.corps["membres"][0]["role"], "gerant");
    assert_eq!(fiche.corps["nbVehicules"], 0);
    let d = ctx
        .ecrire(
            &format!("/admin/agences/{}/decision", a.id),
            &admin.jeton,
            json!({
                "decision": "valider", "tauxCommissionBp": 800,
            }),
        )
        .await;
    assert_eq!(d.statut, StatusCode::OK, "{:?}", d.corps);
    assert_eq!(d.corps["statut"], "validee");
    assert_eq!(d.corps["tauxCommissionBp"], 800);
    assert!(d.corps["valideeLe"].is_string());
    let s = ctx
        .ecrire(
            &format!("/admin/agences/{}/decision", a.id),
            &admin.jeton,
            json!({
                "decision": "suspendre", "motif": "Contrôle",
            }),
        )
        .await;
    assert_eq!(s.corps["statut"], "suspendue");
    assert_eq!(s.corps["motifStatut"], "Contrôle");

    let v = ctx.vehicule(&a, Some(5000), true).await;
    let r = ctx.reservation(&a, v, client.id, "confirmee").await;
    let code: String = sqlx::query_scalar("SELECT code FROM reservations WHERE id = $1")
        .bind(r)
        .fetch_one(&ctx.db)
        .await
        .unwrap();
    let trouvees = ctx.lire(&format!("/admin/reservations?recherche={code}"), &admin.jeton).await;
    assert_eq!(trouvees.corps.as_array().unwrap().len(), 1, "{:?}", trouvees.corps);
    assert_eq!(trouvees.corps[0]["id"], json!(r));
    assert!(trouvees.corps[0]["vehicule"].is_string());

    let u =
        ctx.lire(&format!("/admin/utilisateurs?recherche={}", client.email), &admin.jeton).await;
    assert_eq!(u.corps[0]["id"], json!(client.id));
    let b = ctx
        .ecrire(
            &format!("/admin/utilisateurs/{}/decision", client.id),
            &admin.jeton,
            json!({
                "decision": "bloquer",
            }),
        )
        .await;
    assert_eq!(b.corps, json!({ "id": client.id, "statut": "bloque" }));
    assert_eq!(ctx.lire("/moi", &client.jeton).await.statut, StatusCode::UNAUTHORIZED);
    let soi = ctx
        .ecrire(
            &format!("/admin/utilisateurs/{}/decision", admin.id),
            &admin.jeton,
            json!({
                "decision": "bloquer",
            }),
        )
        .await;
    assert_eq!(soi.statut, StatusCode::NOT_FOUND);

    let docs = ctx.lire("/admin/documents", &admin.jeton).await;
    assert_eq!(docs.statut, StatusCode::OK);
    let stats = ctx.lire("/admin/stats", &admin.jeton).await;
    assert_eq!(stats.statut, StatusCode::OK, "{:?}", stats.corps);
    for cle in ["agencesValidees", "vehiculesVisibles", "parWilaya", "parAgence"] {
        assert!(!stats.corps[cle].is_null(), "{cle}");
    }
}

#[tokio::test]
async fn socket_io_monte() {
    let ctx = contexte!();
    let r = ctx
        .http
        .get(format!("{}/socket.io/?EIO=4&transport=polling", ctx.url.trim_end_matches("/api/v1")))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let texte = r.text().await.unwrap();
    assert!(texte.starts_with('0') && texte.contains("\"sid\""), "{texte}");
}
