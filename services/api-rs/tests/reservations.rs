//! Tests de contrat de la partie 4 : réservations client et agence, anti-double réservation
//! (y compris en concurrence), transitions de statut, départ / retour, blocages, isolation par
//! agence et expiration des demandes non confirmées.

mod commun;

use chrono::{DateTime, Utc};
use commun::*;
use serde_json::{Value, json};
use uuid::Uuid;

impl Contexte {
    /// Client qui remplit les conditions conducteur : téléphone, âge, permis ancien.
    async fn client_conforme(&self) -> Compte {
        let c = self.compte().await;
        sqlx::query(
            "UPDATE utilisateurs SET telephone_contact = $2, date_naissance = '1990-01-01'
             WHERE id = $1",
        )
        .bind(c.id)
        .bind(nouveau_telephone())
        .execute(&self.db)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO documents_identite (utilisateur_id, type, numero, date_delivrance)
             VALUES ($1, 'permis', 'P-123456', '2015-01-01')",
        )
        .bind(c.id)
        .execute(&self.db)
        .await
        .unwrap();
        c
    }

    /// État des lieux saisi directement en base (la saisie arrive avec la partie 7).
    async fn etat_des_lieux(&self, a: &Agence, r: &str, moment: &str, km: i32, carburant: i16) {
        sqlx::query(
            "INSERT INTO etats_des_lieux (agence_id, reservation_id, moment, kilometrage, carburant)
             VALUES ($1, $2, $3::moment_etat_des_lieux, $4, $5)",
        )
        .bind(a.id)
        .bind(Uuid::parse_str(r).unwrap())
        .bind(moment)
        .bind(km)
        .bind(carburant)
        .execute(&self.db)
        .await
        .unwrap();
    }

    async fn journal(&self, action: &str, reservation: &str) -> i64 {
        sqlx::query_scalar(
            "SELECT count(*) FROM journal_actions WHERE action = $1 AND entite_id = $2",
        )
        .bind(action)
        .bind(Uuid::parse_str(reservation).unwrap())
        .fetch_one(&self.db)
        .await
        .unwrap()
    }
}

fn periode(debut: DateTime<Utc>, fin: DateTime<Utc>) -> Value {
    json!({ "debut": iso(debut), "fin": iso(fin) })
}

fn avec(mut base: Value, extra: Value) -> Value {
    for (k, v) in extra.as_object().unwrap() {
        base[k] = v.clone();
    }
    base
}

fn id(r: &Reponse) -> String {
    r.corps["id"].as_str().expect("identifiant").to_string()
}

#[tokio::test]
async fn reservation_en_ligne_puis_acceptee_par_l_agence() {
    let ctx = contexte!();
    let a = ctx.agence("validee").await;
    let v = ctx.vehicule(&a, Some(5000), true).await;
    let gerant = ctx.membre(&a, "gerant", json!([])).await;
    let client = ctx.client_conforme().await;
    let (debut, fin) = (jour(30, 10), jour(33, 10));

    let corps = avec(
        periode(debut, fin),
        json!({
            "vehiculeId": v,
            "options": ["siegeBebe"],
            "livraison": true,
            "adresseLivraison": { "adresse": "Hôtel Royal, Béjaïa", "commune": "Béjaïa" },
        }),
    );
    let r = ctx.ecrire("/reservations", &client.jeton, corps).await;
    assert_eq!(r.statut, 201, "{}", r.corps);
    let resa = r.corps.clone();
    assert_eq!(resa["statut"], "en_attente_agence");
    assert_eq!(resa["origine"], "plateforme");
    assert!(resa["code"].as_str().unwrap().starts_with("BEJ-"), "{}", resa["code"]);
    assert_eq!(resa["prixTotal"], 15000 + 1500 + 2000);
    assert_eq!(resa["detailPrix"]["options"], json!([{ "code": "siegeBebe", "montant": 1500 }]));
    assert_eq!(resa["livraison"]["recuperation"], false);
    assert_eq!(resa["conditions"]["ageMinimum"], 21);
    assert_eq!(resa["debut"], iso(debut));
    assert!(resa["expireLe"].as_str().unwrap().ends_with('Z'));
    assert!(resa.get("periode").is_none());
    let code = resa["code"].as_str().unwrap();
    assert!(ctx.sms.dernier_pour("+213550000000").unwrap().contains(code), "SMS à l'agence");
    assert!(ctx.email.dernier_pour(&gerant.email).unwrap().texte.contains(code));
    assert!(ctx.email.dernier_pour(&client.email).unwrap().texte.contains(code));

    let liste = ctx.lire("/moi/reservations", &client.jeton).await;
    assert_eq!(liste.corps[0]["id"], resa["id"]);
    assert_eq!(
        liste.corps[0]["vehicule"],
        json!({ "marque": "Renault", "modele": "Clio", "categorie": "citadine" })
    );

    let rid = id(&r);
    let d = ctx.lire(&format!("/agence/reservations/{rid}"), &gerant.jeton).await;
    assert_eq!(d.statut, 200, "{}", d.corps);
    assert_eq!(d.corps["client"]["id"], json!(client.id));
    assert_eq!(d.corps["pointDepart"]["nom"], "Agence centre");
    assert_eq!(
        (d.corps["paiements"].clone(), d.corps["etatsDesLieux"].clone()),
        (json!([]), json!([]))
    );

    let ok =
        ctx.ecrire(&format!("/agence/reservations/{rid}/accepter"), &gerant.jeton, json!({})).await;
    assert_eq!(ok.statut, 200, "{}", ok.corps);
    assert_eq!(
        (ok.corps["statut"].as_str(), ok.corps["expireLe"].clone()),
        (Some("confirmee"), Value::Null)
    );
    assert!(ctx.email.dernier_pour(&client.email).unwrap().texte.contains("Renault Clio"));
    assert_eq!(ctx.journal("reservation.accepter", &rid).await, 1);
    let encore =
        ctx.ecrire(&format!("/agence/reservations/{rid}/accepter"), &gerant.jeton, json!({})).await;
    assert_eq!(
        (encore.statut.as_u16(), encore.corps["code"].as_str()),
        (409, Some("TRANSITION_INTERDITE"))
    );
}

#[tokio::test]
async fn deux_reservations_simultanees_une_seule_passe() {
    let ctx = contexte!();
    let a = ctx.agence("validee").await;
    let v = ctx.vehicule(&a, Some(5000), true).await;
    let gerant = ctx.membre(&a, "gerant", json!([])).await;
    let (c1, c2) = (ctx.client_conforme().await, ctx.client_conforme().await);
    let corps = avec(periode(jour(80, 10), jour(83, 10)), json!({ "vehiculeId": v }));
    let (r1, r2) = tokio::join!(
        ctx.ecrire("/reservations", &c1.jeton, corps.clone()),
        ctx.ecrire("/reservations", &c2.jeton, corps.clone()),
    );
    let mut statuts = [r1.statut.as_u16(), r2.statut.as_u16()];
    statuts.sort();
    assert_eq!(statuts, [201, 409], "{} / {}", r1.corps, r2.corps);
    let refus = if r1.statut == 409 { &r1 } else { &r2 };
    assert_eq!(refus.corps["code"], "VEHICULE_INDISPONIBLE");

    // Le comptoir ne peut pas non plus prendre le créneau, battement compris.
    let comptoir = avec(
        periode(jour(83, 11), jour(84, 10)),
        json!({
            "vehiculeId": v,
            "client": { "id": c2.id },
        }),
    );
    let r = ctx.ecrire("/agence/reservations", &gerant.jeton, comptoir).await;
    assert_eq!((r.statut.as_u16(), r.corps["code"].as_str()), (409, Some("VEHICULE_INDISPONIBLE")));

    // Vingt créations simultanées au comptoir : une seule passe, aucune erreur 500.
    let v2 = ctx.vehicule(&a, Some(5000), true).await;
    let corps = avec(
        periode(jour(90, 10), jour(92, 10)),
        json!({ "vehiculeId": v2, "client": { "id": c1.id } }),
    );
    let reponses = join_vec(
        (0..20).map(|_| ctx.ecrire("/agence/reservations", &gerant.jeton, corps.clone())).collect(),
    )
    .await;
    let ok = reponses.iter().filter(|r| r.statut == 201).count();
    assert_eq!(ok, 1);
    for r in &reponses {
        assert!(r.statut == 201 || r.corps["code"] == "VEHICULE_INDISPONIBLE", "{}", r.corps);
    }
}

/// Attend toutes les requêtes ensemble (elles partent en parallèle).
async fn join_vec<F: std::future::Future<Output = Reponse>>(futures: Vec<F>) -> Vec<Reponse> {
    let mut epinglees: Vec<_> = futures.into_iter().map(Box::pin).collect();
    let mut resultats: Vec<Option<Reponse>> = (0..epinglees.len()).map(|_| None).collect();
    std::future::poll_fn(|cx| {
        let mut fini = true;
        for (i, f) in epinglees.iter_mut().enumerate() {
            if resultats[i].is_none() {
                match f.as_mut().poll(cx) {
                    std::task::Poll::Ready(r) => resultats[i] = Some(r),
                    std::task::Poll::Pending => fini = false,
                }
            }
        }
        if fini { std::task::Poll::Ready(()) } else { std::task::Poll::Pending }
    })
    .await;
    resultats.into_iter().map(Option::unwrap).collect()
}

#[tokio::test]
async fn conditions_du_conducteur_et_telephone() {
    let ctx = contexte!();
    let a = ctx.agence("validee").await;
    let v = ctx.vehicule(&a, Some(5000), true).await;
    let corps = avec(periode(jour(20, 10), jour(21, 10)), json!({ "vehiculeId": v }));

    let sans_telephone = ctx.compte().await;
    let r = ctx.ecrire("/reservations", &sans_telephone.jeton, corps.clone()).await;
    assert_eq!((r.statut.as_u16(), r.corps["code"].as_str()), (422, Some("TELEPHONE_REQUIS")));

    sqlx::query("UPDATE utilisateurs SET telephone_contact = $2 WHERE id = $1")
        .bind(sans_telephone.id)
        .bind(nouveau_telephone())
        .execute(&ctx.db)
        .await
        .unwrap();
    let r = ctx.ecrire("/reservations", &sans_telephone.jeton, corps.clone()).await;
    assert_eq!((r.statut.as_u16(), r.corps["code"].as_str()), (409, Some("CONDITIONS_CONDUCTEUR")));
    assert_eq!(
        r.corps["details"],
        json!({
            "problemes": ["DATE_NAISSANCE_MANQUANTE", "PERMIS_MANQUANT"],
            "ageMinimum": 21,
            "ancienneteMinPermisAnnees": 2,
        })
    );

    // Validation du corps : livraison sans adresse, option inconnue, dates inversées.
    let client = ctx.client_conforme().await;
    let r = ctx
        .ecrire("/reservations", &client.jeton, avec(corps.clone(), json!({ "livraison": true })))
        .await;
    assert_eq!(
        r.corps["details"],
        json!([{ "champ": "adresseLivraison", "message": "validation.adresse_livraison" }])
    );
    let r = ctx
        .ecrire(
            "/reservations",
            &client.jeton,
            avec(corps.clone(), json!({ "options": ["jetpack"] })),
        )
        .await;
    assert_eq!(r.corps["details"][0]["champ"], "options.0");
    let r = ctx
        .ecrire(
            "/reservations",
            &client.jeton,
            avec(periode(jour(21, 10), jour(20, 10)), json!({ "vehiculeId": v })),
        )
        .await;
    assert_eq!(
        r.corps["details"],
        json!([{ "champ": "fin", "message": "validation.fin_avant_debut" }])
    );
    // Départ dans le passé.
    let r = ctx
        .ecrire(
            "/reservations",
            &client.jeton,
            avec(periode(jour(-2, 10), jour(-1, 10)), json!({ "vehiculeId": v })),
        )
        .await;
    assert_eq!(r.corps["code"], "DATES_INVALIDES");
    // Liste noire de l'agence.
    sqlx::query(
        "INSERT INTO clients_agence (agence_id, utilisateur_id, liste_noire) VALUES ($1, $2, true)",
    )
    .bind(a.id)
    .bind(client.id)
    .execute(&ctx.db)
    .await
    .unwrap();
    let r = ctx.ecrire("/reservations", &client.jeton, corps).await;
    assert_eq!((r.statut.as_u16(), r.corps["code"].as_str()), (403, Some("CLIENT_LISTE_NOIRE")));
}

#[tokio::test]
async fn annulation_et_modification_par_le_client() {
    let ctx = contexte!();
    let a = ctx.agence("validee").await;
    let v = ctx.vehicule(&a, Some(5000), true).await;
    let client = ctx.client_conforme().await;
    let intrus = ctx.client_conforme().await;
    let corps = avec(periode(jour(40, 10), jour(42, 10)), json!({ "vehiculeId": v }));
    let rid = id(&ctx.ecrire("/reservations", &client.jeton, corps).await);

    // Un autre client ne voit pas la réservation.
    assert_eq!(ctx.lire(&format!("/moi/reservations/{rid}"), &intrus.jeton).await.statut, 404);
    let r = ctx.ecrire(&format!("/reservations/{rid}/annuler"), &intrus.jeton, json!({})).await;
    assert_eq!(r.statut, 404);

    let r = ctx
        .appeler(
            "PATCH",
            &format!("/reservations/{rid}/dates"),
            &client.jeton,
            Some(periode(jour(40, 10), jour(45, 10))),
        )
        .await;
    assert_eq!(r.statut, 200, "{}", r.corps);
    assert_eq!(
        (r.corps["prixTotal"].as_i64(), r.corps["detailPrix"]["jours"].as_i64()),
        (Some(25000), Some(5))
    );
    assert_eq!(ctx.journal("reservation.modifier_dates", &rid).await, 1);

    let r = ctx
        .ecrire(
            &format!("/reservations/{rid}/annuler"),
            &client.jeton,
            json!({ "motif": "  Voyage reporté " }),
        )
        .await;
    assert_eq!(r.statut, 200, "{}", r.corps);
    assert_eq!(r.corps["statut"], "annulee_client");
    assert_eq!(r.corps["noteInterne"], "Motif client : Voyage reporté");
    assert_eq!(r.corps["remboursement"], json!({ "pourcentage": 100, "montant": 0 }));
    let r = ctx.ecrire(&format!("/reservations/{rid}/annuler"), &client.jeton, json!({})).await;
    assert_eq!(r.corps["code"], "TRANSITION_INTERDITE");
    let r = ctx.lire(&format!("/moi/reservations/{rid}"), &client.jeton).await;
    assert_eq!(r.corps["agence"]["wilaya"], 6);
    assert_eq!(ctx.lire("/moi/reservations/pas-un-uuid", &client.jeton).await.statut, 400);
}

#[tokio::test]
async fn comptoir_depart_retour_et_encaissement() {
    let ctx = contexte!();
    let a = ctx.agence("validee").await;
    let v = ctx.vehicule(&a, Some(5000), true).await;
    let gerant = ctx.membre(&a, "gerant", json!([])).await;
    let (debut, fin) = (jour(5, 10), jour(7, 10));
    let telephone = nouveau_telephone();
    let corps = avec(
        periode(debut, fin),
        json!({
            "vehiculeId": v,
            "origine": "telephone",
            "client": {
                "telephone": telephone,
                "nom": "Amrani",
                "prenom": "Yanis",
                "dateNaissance": "1995-03-12",
                "permis": { "numero": "P-998877", "dateDelivrance": "2016-05-01" },
            },
            "remise": 1000,
            "noteInterne": "Client fidèle",
        }),
    );
    let r = ctx.ecrire("/agence/reservations", &gerant.jeton, corps).await;
    assert_eq!(r.statut, 201, "{}", r.corps);
    assert_eq!(
        (r.corps["statut"].as_str(), r.corps["origine"].as_str()),
        (Some("confirmee"), Some("telephone"))
    );
    assert_eq!(r.corps["prixTotal"], 10000 - 1000);
    assert!(r.corps["confirmeeLe"].is_string());
    let rid = id(&r);
    assert_eq!(ctx.journal("reservation.creer", &rid).await, 1);
    let client: Option<String> =
        sqlx::query_scalar("SELECT nom FROM utilisateurs WHERE telephone = $1")
            .bind(&telephone)
            .fetch_one(&ctx.db)
            .await
            .unwrap();
    assert_eq!(client.as_deref(), Some("Amrani"));

    // Départ impossible sans état des lieux.
    let r =
        ctx.ecrire(&format!("/agence/reservations/{rid}/depart"), &gerant.jeton, json!({})).await;
    assert_eq!(
        (r.corps["code"].as_str(), r.corps["details"].clone()),
        (Some("ETAT_DES_LIEUX_MANQUANT"), json!({ "moment": "depart" }))
    );
    ctx.etat_des_lieux(&a, &rid, "depart", 10_000, 8).await;
    let r =
        ctx.ecrire(&format!("/agence/reservations/{rid}/depart"), &gerant.jeton, json!({})).await;
    assert_eq!(r.statut, 200, "{}", r.corps);
    assert_eq!(r.corps["statut"], "en_cours");
    let (statut, km): (String, i32) =
        sqlx::query_as("SELECT statut::text, kilometrage FROM vehicules WHERE id = $1")
            .bind(v)
            .fetch_one(&ctx.db)
            .await
            .unwrap();
    assert_eq!((statut.as_str(), km), ("loue", 10_000));

    let r =
        ctx.ecrire(&format!("/agence/reservations/{rid}/retour"), &gerant.jeton, json!({})).await;
    assert_eq!(r.corps["details"], json!({ "moment": "retour" }));
    ctx.etat_des_lieux(&a, &rid, "retour", 10_600, 6).await;
    let r = ctx
        .ecrire(
            &format!("/agence/reservations/{rid}/retour"),
            &gerant.jeton,
            json!({ "fraisDommages": 3000 }),
        )
        .await;
    assert_eq!(r.statut, 200, "{}", r.corps);
    assert_eq!(r.corps["statut"], "terminee");
    let frais = &r.corps["fraisRetour"];
    assert_eq!(
        (frais["kmParcourus"].as_i64(), frais["kmInclus"].clone()),
        (Some(600), Value::Null)
    );
    assert_eq!(frais["huitiemesManquants"], 2);
    assert_eq!(frais["montantDommages"], 3000);
    let (statut, km): (String, i32) =
        sqlx::query_as("SELECT statut::text, kilometrage FROM vehicules WHERE id = $1")
            .bind(v)
            .fetch_one(&ctx.db)
            .await
            .unwrap();
    assert_eq!((statut.as_str(), km), ("disponible", 10_600));

    let r = ctx
        .ecrire(
            &format!("/agence/reservations/{rid}/paiements"),
            &gerant.jeton,
            json!({ "type": "solde", "moyen": "especes", "montant": 9000 }),
        )
        .await;
    assert_eq!(r.statut, 201, "{}", r.corps);
    assert_eq!(
        (r.corps["statut"].as_str(), r.corps["montant"].as_i64()),
        (Some("reussi"), Some(9000))
    );
    let r = ctx
        .ecrire(
            &format!("/agence/reservations/{rid}/paiements"),
            &gerant.jeton,
            json!({ "type": "solde", "moyen": "bitcoin", "montant": 0 }),
        )
        .await;
    let champs: Vec<&str> = r.corps["details"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["champ"].as_str().unwrap())
        .collect();
    assert_eq!(champs, ["moyen", "montant"]);
    let d = ctx.lire(&format!("/agence/reservations/{rid}"), &gerant.jeton).await;
    assert_eq!(d.corps["paiements"].as_array().unwrap().len(), 1);
    assert_eq!(d.corps["etatsDesLieux"].as_array().unwrap().len(), 2);
    assert_eq!(ctx.journal("paiement.solde", &rid).await, 1);

    // Liste de l'agence : recherche par nom du client, pagination.
    let l = ctx.lire("/agence/reservations?recherche=amrani&parPage=5", &gerant.jeton).await;
    assert_eq!(l.statut, 200, "{}", l.corps);
    assert_eq!((l.corps["total"].as_i64(), l.corps["parPage"].as_i64()), (Some(1), Some(5)));
    assert_eq!(l.corps["resultats"][0]["client"], "Yanis Amrani");
    assert_eq!(l.corps["resultats"][0]["vehicule"], "Renault Clio");
    let l = ctx.lire("/agence/reservations?statut=confirmee", &gerant.jeton).await;
    assert_eq!(l.corps["total"], 0);
}

#[tokio::test]
async fn prolonger_reaffecter_et_annuler_par_l_agence() {
    let ctx = contexte!();
    let a = ctx.agence("validee").await;
    let v1 = ctx.vehicule(&a, Some(5000), true).await;
    let v2 = ctx.vehicule(&a, Some(6000), true).await;
    let gerant = ctx.membre(&a, "gerant", json!([])).await;
    let client = ctx.client_conforme().await;
    let corps = avec(
        periode(jour(60, 10), jour(63, 10)),
        json!({
            "vehiculeId": v1,
            "client": { "id": client.id },
        }),
    );
    let rid = id(&ctx.ecrire("/agence/reservations", &gerant.jeton, corps).await);

    let r = ctx
        .ecrire(
            &format!("/agence/reservations/{rid}/prolonger"),
            &gerant.jeton,
            json!({ "fin": iso(jour(65, 10)) }),
        )
        .await;
    assert_eq!(r.statut, 200, "{}", r.corps);
    assert_eq!(
        (r.corps["prixTotal"].as_i64(), r.corps["detailPrix"]["jours"].as_i64()),
        (Some(25000), Some(5))
    );
    let r = ctx
        .ecrire(
            &format!("/agence/reservations/{rid}/prolonger"),
            &gerant.jeton,
            json!({ "fin": iso(jour(59, 10)) }),
        )
        .await;
    assert_eq!(r.corps["code"], "DATES_INVALIDES");

    // Le second véhicule est pris : la réaffectation est refusée, puis acceptée une fois libre.
    ctx.bloquer(&a, v2, jour(64, 10), jour(66, 10)).await;
    let r = ctx
        .ecrire(
            &format!("/agence/reservations/{rid}/reaffecter"),
            &gerant.jeton,
            json!({ "vehiculeId": v2 }),
        )
        .await;
    assert_eq!(r.corps["code"], "VEHICULE_INDISPONIBLE");
    sqlx::query("DELETE FROM reservations WHERE vehicule_id = $1")
        .bind(v2)
        .execute(&ctx.db)
        .await
        .unwrap();
    let r = ctx
        .ecrire(
            &format!("/agence/reservations/{rid}/reaffecter"),
            &gerant.jeton,
            json!({ "vehiculeId": v2 }),
        )
        .await;
    assert_eq!(r.statut, 200, "{}", r.corps);
    assert_eq!(
        (r.corps["vehiculeId"].clone(), r.corps["prixTotal"].as_i64()),
        (json!(v2), Some(25000))
    );
    let r = ctx
        .ecrire(
            &format!("/agence/reservations/{rid}/reaffecter"),
            &gerant.jeton,
            json!({ "vehiculeId": Uuid::new_v4() }),
        )
        .await;
    assert_eq!(r.statut, 404);

    let score_avant: i32 = sqlx::query_scalar("SELECT score FROM agences WHERE id = $1")
        .bind(a.id)
        .fetch_one(&ctx.db)
        .await
        .unwrap();
    let r = ctx
        .ecrire(
            &format!("/agence/reservations/{rid}/annuler"),
            &gerant.jeton,
            json!({ "motif": "Panne" }),
        )
        .await;
    assert_eq!(r.statut, 200, "{}", r.corps);
    assert_eq!(
        (r.corps["statut"].as_str(), r.corps["motifRefus"].as_str()),
        (Some("annulee_agence"), Some("Panne"))
    );
    let score: i32 = sqlx::query_scalar("SELECT score FROM agences WHERE id = $1")
        .bind(a.id)
        .fetch_one(&ctx.db)
        .await
        .unwrap();
    assert_eq!(score, (score_avant - 5).max(0));
}

#[tokio::test]
async fn blocages_manuels() {
    let ctx = contexte!();
    let a = ctx.agence("validee").await;
    let v = ctx.vehicule(&a, Some(5000), true).await;
    let gerant = ctx.membre(&a, "gerant", json!([])).await;
    let client = ctx.client_conforme().await;
    let r = ctx
        .ecrire(
            "/agence/blocages",
            &gerant.jeton,
            avec(
                periode(jour(70, 8), jour(72, 18)),
                json!({ "vehiculeId": v, "motif": "Vidange" }),
            ),
        )
        .await;
    assert_eq!(r.statut, 201, "{}", r.corps);
    assert_eq!(
        (r.corps["origine"].as_str(), r.corps["clientId"].clone()),
        (Some("blocage"), Value::Null)
    );
    assert_eq!(
        (r.corps["battementMinutes"].as_i64(), r.corps["motifBlocage"].as_str()),
        (Some(0), Some("Vidange"))
    );
    let bid = id(&r);

    // Le blocage n'apparaît pas dans la liste et ne passe pas par les transitions.
    assert_eq!(ctx.lire("/agence/reservations", &gerant.jeton).await.corps["total"], 0);
    let r =
        ctx.ecrire(&format!("/agence/reservations/{bid}/accepter"), &gerant.jeton, json!({})).await;
    assert_eq!(r.corps["code"], "TRANSITION_INTERDITE");
    let r = ctx
        .ecrire(
            "/reservations",
            &client.jeton,
            avec(periode(jour(71, 10), jour(73, 10)), json!({ "vehiculeId": v })),
        )
        .await;
    assert_eq!(r.corps["code"], "VEHICULE_INDISPONIBLE");

    assert_eq!(
        ctx.appeler("DELETE", &format!("/agence/blocages/{bid}"), &gerant.jeton, None).await.statut,
        204
    );
    assert_eq!(
        ctx.appeler("DELETE", &format!("/agence/blocages/{bid}"), &gerant.jeton, None).await.statut,
        404
    );
    let r = ctx
        .ecrire(
            "/reservations",
            &client.jeton,
            avec(periode(jour(71, 10), jour(73, 10)), json!({ "vehiculeId": v })),
        )
        .await;
    assert_eq!(r.statut, 201, "{}", r.corps);
    // Une vraie réservation ne se supprime pas comme un blocage.
    assert_eq!(
        ctx.appeler("DELETE", &format!("/agence/blocages/{}", id(&r)), &gerant.jeton, None)
            .await
            .statut,
        404
    );
}

#[tokio::test]
async fn isolation_par_agence_et_permissions() {
    let ctx = contexte!();
    let a = ctx.agence("validee").await;
    let b = ctx.agence("validee").await;
    let v = ctx.vehicule(&a, Some(5000), true).await;
    let gerant_b = ctx.membre(&b, "gerant", json!([])).await;
    let employe = ctx.membre(&a, "employe", json!(["reservations.creer"])).await;
    let client = ctx.client_conforme().await;
    let rid = id(&ctx
        .ecrire(
            "/reservations",
            &client.jeton,
            avec(periode(jour(50, 10), jour(51, 10)), json!({ "vehiculeId": v })),
        )
        .await);

    // L'autre agence ne voit ni ne modifie la réservation.
    assert_eq!(ctx.lire(&format!("/agence/reservations/{rid}"), &gerant_b.jeton).await.statut, 404);
    let r = ctx
        .ecrire(&format!("/agence/reservations/{rid}/accepter"), &gerant_b.jeton, json!({}))
        .await;
    assert_eq!(r.statut, 404);
    let r = ctx
        .ecrire(
            "/agence/blocages",
            &gerant_b.jeton,
            avec(periode(jour(52, 10), jour(53, 10)), json!({ "vehiculeId": v, "motif": "x" })),
        )
        .await;
    assert_eq!(r.statut, 404);
    assert_eq!(ctx.lire("/agence/reservations", &gerant_b.jeton).await.corps["total"], 0);

    // L'employé sans la permission « reservations.accepter » ne peut pas accepter.
    let r = ctx
        .ecrire(&format!("/agence/reservations/{rid}/accepter"), &employe.jeton, json!({}))
        .await;
    assert_eq!((r.statut.as_u16(), r.corps["code"].as_str()), (403, Some("ACCES_REFUSE")));
    let r =
        ctx.ecrire(&format!("/agence/reservations/{rid}/annuler"), &employe.jeton, json!({})).await;
    assert_eq!(r.statut, 403, "annuler est réservé au gérant");
    // Un client n'est membre d'aucune agence.
    assert_eq!(ctx.lire("/agence/reservations", &client.jeton).await.statut, 403);
}

#[tokio::test]
async fn demandes_non_confirmees_expirees() {
    let ctx = contexte!();
    let a = ctx.agence("validee").await;
    let v = ctx.vehicule(&a, Some(5000), true).await;
    let gerant = ctx.membre(&a, "gerant", json!([])).await;
    let client = ctx.client_conforme().await;
    let corps = avec(periode(jour(25, 10), jour(26, 10)), json!({ "vehiculeId": v }));
    let rid = id(&ctx.ecrire("/reservations", &client.jeton, corps.clone()).await);
    sqlx::query("UPDATE reservations SET expire_le = now() - interval '1 minute' WHERE id = $1")
        .bind(Uuid::parse_str(&rid).unwrap())
        .execute(&ctx.db)
        .await
        .unwrap();

    // Échéance dépassée : l'agence ne peut plus accepter, même avant le passage de la tâche.
    let r =
        ctx.ecrire(&format!("/agence/reservations/{rid}/accepter"), &gerant.jeton, json!({})).await;
    assert_eq!(r.corps["code"], "TRANSITION_INTERDITE");

    let n = lvb_api::reservations::expirer(&ctx.etat).await.unwrap();
    assert!(n >= 1);
    let r = ctx.lire(&format!("/moi/reservations/{rid}"), &client.jeton).await;
    assert_eq!(r.corps["statut"], "expiree");
    let notifiees: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM notifications WHERE utilisateur_id = $1 AND type = 'reservation_expiree'",
    )
    .bind(client.id)
    .fetch_one(&ctx.db)
    .await
    .unwrap();
    assert_eq!(notifiees, 1);
    // Le véhicule est de nouveau libre.
    let r = ctx.ecrire("/reservations", &client.jeton, corps).await;
    assert_eq!(r.statut, 201, "{}", r.corps);
}

/// Client Socket.IO minimal (Engine.IO 4, transport « polling ») pour les tests du temps réel.
struct ClientSocketIo {
    http: reqwest::Client,
    url: String,
}

impl ClientSocketIo {
    async fn connecter(ctx: &Contexte, jeton: &str) -> Self {
        let base =
            format!("{}/socket.io/?EIO=4&transport=polling", ctx.url.trim_end_matches("/api/v1"));
        let ouverture = ctx.http.get(&base).send().await.unwrap().text().await.unwrap();
        let session: Value = serde_json::from_str(ouverture.trim_start_matches('0')).unwrap();
        let url = format!("{base}&sid={}", session["sid"].as_str().unwrap());
        let c = ClientSocketIo { http: ctx.http.clone(), url };
        c.envoyer(&format!("40{}", json!({ "jeton": jeton }))).await;
        c
    }

    async fn envoyer(&self, paquet: &str) {
        let r = self.http.post(&self.url).body(paquet.to_string()).send().await.unwrap();
        assert!(r.status().is_success(), "{}", r.status());
    }

    /// Attend l'événement `nom` (au plus 10 s) et renvoie ses données.
    async fn attendre(&self, nom: &str) -> Option<Value> {
        let limite = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while std::time::Instant::now() < limite {
            let r = self.http.get(&self.url).send().await.unwrap();
            if !r.status().is_success() {
                return None; // session fermée par le serveur
            }
            for paquet in r.text().await.unwrap().split('\x1e') {
                if paquet == "2" {
                    self.envoyer("3").await; // ping → pong
                } else if let Some(evenement) = paquet.strip_prefix("42") {
                    let v: Value = serde_json::from_str(evenement).unwrap();
                    if v[0] == nom {
                        return Some(v[1].clone());
                    }
                } else if paquet.starts_with('1') {
                    return None;
                }
            }
        }
        None
    }
}

#[tokio::test]
async fn reservation_en_ligne_visible_par_l_agence_en_moins_de_2_secondes() {
    let ctx = contexte!();
    let a = ctx.agence("validee").await;
    let v = ctx.vehicule(&a, Some(5000), true).await;
    let gerant = ctx.membre(&a, "gerant", json!([])).await;
    let client = ctx.client_conforme().await;
    let socket = ClientSocketIo::connecter(&ctx, &gerant.jeton).await;
    let canaux = socket.attendre("connecte").await.expect("connexion acceptée");
    assert!(canaux["canaux"].as_array().unwrap().contains(&json!(format!("agence:{}", a.id))));

    let ecoute = tokio::spawn(async move {
        let t0 = std::time::Instant::now();
        socket.attendre("reservation.creee").await.map(|r| (r, t0.elapsed()))
    });
    let corps = avec(periode(jour(25, 10), jour(27, 10)), json!({ "vehiculeId": v }));
    let r = ctx.ecrire("/reservations", &client.jeton, corps).await;
    assert_eq!(r.statut, 201, "{}", r.corps);
    let (evenement, delai) = ecoute.await.unwrap().expect("événement reçu");
    assert_eq!(evenement["id"], r.corps["id"]);
    assert!(delai < std::time::Duration::from_secs(2), "{delai:?}");
}

#[tokio::test]
async fn temps_reel_refuse_un_jeton_invalide() {
    let ctx = contexte!();
    let socket = ClientSocketIo::connecter(&ctx, "faux").await;
    let erreur = socket.attendre("erreur").await.expect("erreur reçue");
    assert_eq!(erreur["code"], "NON_AUTHENTIFIE");
}
