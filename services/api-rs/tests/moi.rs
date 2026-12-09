//! Tests de contrat de la partie 2 : profil (`PATCH /moi`), documents d'identité, notifications
//! et téléversement par URL signée, sur la vraie base et le vrai stockage S3.

mod commun;

use commun::*;
use serde_json::{Value, json};

impl Contexte {
    async fn patch(&self, chemin: &str, jeton: &str, corps: Value) -> Reponse {
        let r = self.http.patch(format!("{}{chemin}", self.url)).bearer_auth(jeton).json(&corps);
        self.envoyer(r).await
    }

    async fn post_auth(&self, chemin: &str, jeton: &str, corps: Value) -> Reponse {
        let r = self.http.post(format!("{}{chemin}", self.url)).bearer_auth(jeton).json(&corps);
        self.envoyer(r).await
    }

    /// Connexion par e-mail ; renvoie (jeton d'accès, identifiant).
    async fn compte_brut(&self) -> (String, String) {
        let s = self.connecter_par_email(&nouvel_email()).await;
        (
            s["jetonAcces"].as_str().unwrap().to_string(),
            s["utilisateur"]["id"].as_str().unwrap().to_string(),
        )
    }
}

#[tokio::test]
async fn modifie_le_profil_sans_toucher_a_l_email() {
    let ctx = contexte!();
    let email = nouvel_email();
    let s = ctx.connecter_par_email(&email).await;
    let jeton = s["jetonAcces"].as_str().unwrap();

    let r = ctx
        .patch(
            "/moi",
            jeton,
            json!({
                "nom": "  Haddad ",
                "prenom": "Sofiane",
                "dateNaissance": "1990-04-12",
                "telephoneContact": "0550 11 22 33",
                "langue": "ar",
                "consentement": true,
                "email": nouvel_email(),
            }),
        )
        .await;
    assert_eq!(r.statut, 200, "{}", r.corps);
    let p = &r.corps;
    assert_eq!(p["email"], json!(email), "l'e-mail ne se modifie pas par le profil");
    assert_eq!(p["nom"], "Haddad");
    assert_eq!(p["prenom"], "Sofiane");
    assert_eq!(p["dateNaissance"], "1990-04-12");
    assert_eq!(p["telephoneContact"], "+213550112233");
    assert_eq!(p["langue"], "ar");
    assert!(p["consentementLe"].as_str().unwrap().ends_with('Z'));

    // null efface le numéro de contact ; un champ absent ne change rien.
    let r = ctx.patch("/moi", jeton, json!({ "telephoneContact": null })).await;
    assert_eq!(r.corps["telephoneContact"], Value::Null);
    assert_eq!(r.corps["nom"], "Haddad");

    let r = ctx
        .patch("/moi", jeton, json!({ "dateNaissance": "1990-02-30", "langue": "en", "nom": "" }))
        .await;
    assert_eq!(r.statut, 400);
    let champs: Vec<&str> = r.corps["details"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["champ"].as_str().unwrap())
        .collect();
    assert_eq!(champs, ["nom", "dateNaissance", "langue"]);
    assert_eq!(r.corps["details"][1]["message"], "validation.date");
}

#[tokio::test]
async fn piece_d_identite_televersee_puis_relue_par_url_signee() {
    let ctx = contexte!();
    let (jeton, id) = ctx.compte_brut().await;
    let image = b"\x89PNG\r\n\x1a\n faux contenu d'image pour le test".to_vec();

    let r = ctx
        .post_auth(
            "/fichiers/televersement",
            &jeton,
            json!({ "usage": "document_identite", "typeMime": "image/png", "taille": image.len() }),
        )
        .await;
    assert_eq!(r.statut, 200, "{}", r.corps);
    assert_eq!(r.corps["methode"], "PUT");
    let cle = r.corps["cle"].as_str().unwrap().to_string();
    assert!(cle.starts_with(&format!("document_identite/{id}/")) && cle.ends_with(".png"));

    // Le navigateur dépose le fichier directement dans le stockage.
    let depot = ctx
        .http
        .put(r.corps["url"].as_str().unwrap())
        .header("content-type", "image/png")
        .body(image.clone())
        .send()
        .await
        .unwrap();
    assert!(depot.status().is_success(), "dépôt refusé : {}", depot.text().await.unwrap());

    let corps = json!({
        "type": "permis",
        "numero": " P123456 ",
        "dateDelivrance": "2012-01-01",
        "fichiers": { "recto": cle },
    });
    let r = ctx.post_auth("/moi/documents", &jeton, corps).await;
    assert_eq!(r.statut, 201, "{}", r.corps);
    assert_eq!(r.corps["numero"], "P123456");
    assert_eq!(r.corps["statutVerification"], "en_attente");
    assert_eq!(r.corps["dateExpiration"], Value::Null);
    assert_eq!(r.corps["fichiers"], json!({ "recto": cle }));

    let r = ctx.get("/moi/documents", Some(&jeton)).await;
    assert_eq!(r.statut, 200);
    let doc = &r.corps[0];
    assert_eq!(doc["urls"]["verso"], Value::Null);
    let lu = ctx.http.get(doc["urls"]["recto"].as_str().unwrap()).send().await.unwrap();
    assert!(lu.status().is_success());
    assert_eq!(lu.bytes().await.unwrap().to_vec(), image, "le fichier relu est identique");
}

#[tokio::test]
async fn un_client_ne_reference_que_ses_propres_fichiers() {
    let ctx = contexte!();
    let (jeton, id) = ctx.compte_brut().await;
    let (_, victime) = ctx.compte_brut().await;
    let u = || uuid::Uuid::new_v4();
    for cle in [
        format!("document_identite/{victime}/{}.jpg", u()),
        format!("logo/{id}/{}.png", u()),
        format!("document_identite/{id}/../../document_identite/{victime}/{}.jpg", u()),
    ] {
        let corps = json!({
            "type": "cni", "numero": "123456", "dateDelivrance": "2015-06-01",
            "fichiers": { "verso": cle },
        });
        let r = ctx.post_auth("/moi/documents", &jeton, corps).await;
        assert_eq!(
            (r.statut.as_u16(), r.corps["code"].as_str()),
            (400, Some("FICHIER_INVALIDE")),
            "{cle}"
        );
    }
    let r = ctx
        .post_auth(
            "/moi/documents",
            &jeton,
            json!({ "type": "carte", "numero": "1", "dateDelivrance": "x", "fichiers": { "recto": "" } }),
        )
        .await;
    let champs: Vec<&str> = r.corps["details"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["champ"].as_str().unwrap())
        .collect();
    assert_eq!(champs, ["type", "numero", "dateDelivrance", "fichiers.recto"]);
}

#[tokio::test]
async fn demande_de_televersement_controlee() {
    let ctx = contexte!();
    let corps = json!({ "usage": "logo", "typeMime": "image/png", "taille": 1000 });
    let r = ctx.post("/fichiers/televersement", corps).await;
    assert_eq!(r.statut, 401);
    let (jeton, _) = ctx.compte_brut().await;
    for corps in [
        json!({ "usage": "logo", "typeMime": "image/png", "taille": 0 }),
        json!({ "usage": "logo", "typeMime": "image/png", "taille": 5_000_001 }),
        json!({ "usage": "logo", "typeMime": "image/gif", "taille": 10 }),
        json!({ "usage": "autre", "typeMime": "image/png", "taille": 10 }),
        json!({ "usage": "logo", "typeMime": "image/png", "taille": 1.5 }),
    ] {
        let r = ctx.post_auth("/fichiers/televersement", &jeton, corps.clone()).await;
        assert_eq!(r.statut, 400, "{corps}");
    }
}

#[tokio::test]
async fn notifications_du_compte_seulement() {
    let ctx = contexte!();
    let (jeton, id) = ctx.compte_brut().await;
    let (_, autre) = ctx.compte_brut().await;
    for (pour, type_) in [(&id, "notif.reservation_confirmee"), (&autre, "notif.autre")] {
        sqlx::query("INSERT INTO notifications (utilisateur_id, type, donnees) VALUES ($1::uuid, $2, '{\"code\":\"R-1\"}')")
            .bind(pour)
            .bind(type_)
            .execute(&ctx.db)
            .await
            .unwrap();
    }
    let r = ctx.get("/moi/notifications", Some(&jeton)).await;
    assert_eq!(r.statut, 200);
    let l = r.corps.as_array().unwrap();
    assert_eq!(l.len(), 1);
    assert_eq!(l[0]["type"], "notif.reservation_confirmee");
    assert_eq!(l[0]["donnees"], json!({ "code": "R-1" }));
    assert_eq!(l[0]["canal"], "app");
    assert_eq!(l[0]["lueLe"], Value::Null);
}
