//! Tests de contrat de la partie 3 : recherche, fiche véhicule, prix et page publique d'une
//! agence, sur des données créées directement en base (agence, véhicules, tarifs, réservation).

mod commun;

use chrono::{DateTime, Duration, Utc};
use commun::*;
use serde_json::{Value, json};
use uuid::Uuid;

struct Agence {
    id: Uuid,
    slug: String,
    point: Uuid,
    categorie: Uuid,
}

fn aleatoire() -> String {
    Uuid::new_v4().simple().to_string()
}

/// Instant à N jours, 10:00 à Alger, au format ISO (comme `periode()` des tests NestJS).
fn jour(n: i64, heure: u32) -> DateTime<Utc> {
    let d = (Utc::now() + Duration::days(n)).date_naive();
    d.and_hms_opt(heure - 1, 0, 0).unwrap().and_utc()
}

fn iso(d: DateTime<Utc>) -> String {
    d.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn q(v: &str) -> String {
    form_urlencoded::byte_serialize(v.as_bytes()).collect()
}

impl Contexte {
    async fn agence(&self, statut: &str) -> Agence {
        let categorie: Uuid = sqlx::query_scalar(
            "INSERT INTO categories_vehicule (code, libelles, ordre)
             VALUES ('citadine', '{\"fr\":\"Citadine\",\"ar\":\"سيارة مدينة\",\"kab\":\"Citadine\"}', 1)
             ON CONFLICT (code) DO UPDATE SET code = EXCLUDED.code RETURNING id",
        )
        .fetch_one(&self.db)
        .await
        .unwrap();
        let slug = format!("agence-{}", &aleatoire()[..10]);
        let nif: String = aleatoire()
            .bytes()
            .filter(u8::is_ascii_digit)
            .chain(*b"000000000000000")
            .take(15)
            .map(char::from)
            .collect();
        let id: Uuid = sqlx::query_scalar(
            "INSERT INTO agences (raison_sociale, nif, registre_commerce, wilaya, adresse, telephone,
                                  statut, slug)
             VALUES ('Yemma Gouraya Location', $1, 'RC-06/00-1', 6, 'Rue de la Liberté',
                     '+213550000000', $2::statut_agence, $3) RETURNING id",
        )
        .bind(format!("1{}", &nif[1..]))
        .bind(statut)
        .bind(&slug)
        .fetch_one(&self.db)
        .await
        .unwrap();
        let point: Uuid = sqlx::query_scalar(
            "INSERT INTO points_retrait (agence_id, nom, adresse, wilaya, commune, position)
             VALUES ($1, 'Agence centre', 'Rue de la Liberté', 6, 'Béjaïa',
                     ST_GeogFromText('SRID=4326;POINT(5.0843 36.7509)')) RETURNING id",
        )
        .bind(id)
        .fetch_one(&self.db)
        .await
        .unwrap();
        Agence { id, slug, point, categorie }
    }

    /// Véhicule avec, si `prix_jour` est donné, un tarif propre (paliers, suppléments, caution).
    async fn vehicule(&self, a: &Agence, prix_jour: Option<i32>, visible: bool) -> Uuid {
        let id: Uuid = sqlx::query_scalar(
            "INSERT INTO vehicules (agence_id, point_retrait_id, categorie_id, marque, modele, annee,
                                    immatriculation, boite, carburant, places, visible_plateforme,
                                    options)
             VALUES ($1, $2, $3, 'Renault', 'Clio', 2022, $4, 'manuelle', 'essence', 5, $5,
                     '{\"climatisation\": true}') RETURNING id",
        )
        .bind(a.id)
        .bind(a.point)
        .bind(a.categorie)
        .bind(aleatoire())
        .bind(visible)
        .fetch_one(&self.db)
        .await
        .unwrap();
        if let Some(prix) = prix_jour {
            sqlx::query(
                "INSERT INTO tarifs (agence_id, vehicule_id, prix_jour, paliers, supplements, caution)
                 VALUES ($1, $2, $3, '[{\"aPartirDeJours\": 7, \"prixJour\": 4500}]',
                         '{\"siegeBebe\": {\"parJour\": 500}, \"livraison\": {\"forfait\": 2000}}',
                         40000)",
            )
            .bind(a.id)
            .bind(id)
            .bind(prix)
            .execute(&self.db)
            .await
            .unwrap();
        }
        id
    }

    /// Blocage manuel confirmé sur [debut, fin) : la base y ajoute le battement de 2 h.
    async fn bloquer(&self, a: &Agence, vehicule: Uuid, debut: DateTime<Utc>, fin: DateTime<Utc>) {
        sqlx::query(
            "INSERT INTO reservations (code, agence_id, vehicule_id, debut, fin, battement_minutes,
                                       origine, statut, politique_annulation)
             VALUES ($1, $2, $3, $4, $5, 120, 'blocage', 'confirmee', 'moderee')",
        )
        .bind(format!("T-{}", &aleatoire()[..10]))
        .bind(a.id)
        .bind(vehicule)
        .bind(debut)
        .bind(fin)
        .execute(&self.db)
        .await
        .unwrap();
    }

    async fn chercher(
        &self,
        a: &Agence,
        debut: DateTime<Utc>,
        fin: DateTime<Utc>,
        extra: &str,
    ) -> Reponse {
        let url = format!(
            "/recherche?agenceId={}&debut={}&fin={}{extra}",
            a.id,
            q(&iso(debut)),
            q(&iso(fin))
        );
        self.get(&url, None).await
    }
}

fn ids(r: &Reponse) -> Vec<String> {
    r.corps["resultats"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["id"].as_str().unwrap().into())
        .collect()
}

#[tokio::test]
async fn recherche_vehicules_disponibles_avec_prix() {
    let ctx = contexte!();
    let a = ctx.agence("validee").await;
    let clio = ctx.vehicule(&a, Some(5000), true).await;
    let _cache = ctx.vehicule(&a, Some(3000), false).await; // non publié sur la plateforme
    let _sans_tarif = ctx.vehicule(&a, None, true).await; // non réservable en ligne
    let (debut, fin) = (jour(40, 10), jour(43, 10));

    let r = ctx.chercher(&a, debut, fin, "&lat=36.75&lon=5.06").await;
    assert_eq!(r.statut, 200, "{}", r.corps);
    assert_eq!((r.corps["total"].as_u64(), r.corps["jours"].as_u64()), (Some(1), Some(3)));
    assert_eq!((r.corps["page"].as_u64(), r.corps["parPage"].as_u64()), (Some(1), Some(20)));
    let v = &r.corps["resultats"][0];
    assert_eq!(v["id"], json!(clio));
    assert_eq!(v["prix"], json!({ "total": 15000, "parJour": 5000, "jours": 3, "caution": 40000 }));
    assert_eq!(v["agence"]["slug"], json!(a.slug));
    assert_eq!(v["agence"]["noteMoyenne"], Value::Null);
    assert_eq!(v["agence"]["nombreAvis"], 0);
    assert_eq!(v["pointRetrait"]["commune"], "Béjaïa");
    assert_eq!(v["photo"], Value::Null);
    let km = v["pointRetrait"]["distanceKm"].as_f64().unwrap();
    assert!((1.5..3.0).contains(&km), "distance {km} km");

    // Filtres : boîte, places, prix maximum, climatisation.
    let r = ctx.chercher(&a, debut, fin, "&boite=automatique").await;
    assert_eq!(r.corps["total"], 0);
    let r = ctx.chercher(&a, debut, fin, "&prixMax=14999").await;
    assert_eq!(r.corps["total"], 0);
    let r = ctx.chercher(&a, debut, fin, "&climatisation=true&placesMin=5&commune=").await;
    assert_eq!(r.corps["total"], 1);

    // Une agence non validée n'apparaît pas.
    let attente = ctx.agence("en_attente").await;
    ctx.vehicule(&attente, Some(5000), true).await;
    assert_eq!(ctx.chercher(&attente, debut, fin, "").await.corps["total"], 0);
}

#[tokio::test]
async fn le_vehicule_reserve_disparait_battement_inclus() {
    let ctx = contexte!();
    let a = ctx.agence("validee").await;
    let v = ctx.vehicule(&a, Some(5000), true).await;
    let (debut, fin) = (jour(50, 10), jour(53, 10));
    ctx.bloquer(&a, v, debut, fin).await;

    assert!(ids(&ctx.chercher(&a, debut, fin, "").await).is_empty());
    // Départ 1 h après le retour : encore dans le battement de 2 h.
    let juste = fin + Duration::hours(1);
    assert!(ids(&ctx.chercher(&a, juste, juste + Duration::days(1), "").await).is_empty());
    // Départ 2 h après le retour : libre.
    let apres = fin + Duration::hours(2);
    assert_eq!(ids(&ctx.chercher(&a, apres, apres + Duration::days(1), "").await), [v.to_string()]);
}

#[tokio::test]
async fn tri_par_prix_et_pagination() {
    let ctx = contexte!();
    let a = ctx.agence("validee").await;
    let cher = ctx.vehicule(&a, Some(9000), true).await;
    let moyen = ctx.vehicule(&a, Some(6000), true).await;
    let econome = ctx.vehicule(&a, Some(3000), true).await;
    let (debut, fin) = (jour(60, 10), jour(61, 10));
    let r = ctx.chercher(&a, debut, fin, "&tri=prix").await;
    assert_eq!(ids(&r), [econome, moyen, cher].map(|x| x.to_string()));
    let r = ctx.chercher(&a, debut, fin, "&parPage=1&page=2").await;
    assert_eq!((r.corps["total"].as_u64(), ids(&r)), (Some(3), vec![moyen.to_string()]));
    let r = ctx.chercher(&a, debut, fin, "&tri=note").await;
    assert_eq!(ids(&r), [econome, moyen, cher].map(|x| x.to_string()), "à note égale : prix");
}

#[tokio::test]
async fn parametres_de_recherche_controles() {
    let ctx = contexte!();
    let a = ctx.agence("validee").await;
    let (debut, fin) = (jour(10, 10), jour(11, 10));
    let r = ctx.chercher(&a, fin, debut, "").await;
    assert_eq!(r.statut, 400);
    assert_eq!(
        r.corps["details"],
        json!([{ "champ": "fin", "message": "validation.fin_avant_debut" }])
    );
    let r = ctx.chercher(&a, debut, fin, "&wilaya=99&tri=hasard&parPage=500").await;
    let champs: Vec<&str> = r.corps["details"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["champ"].as_str().unwrap())
        .collect();
    assert_eq!(champs, ["wilaya", "tri", "parPage"]);
    let r = ctx.get("/recherche?debut=demain&fin=apres", None).await;
    assert_eq!(r.corps["details"][0]["message"], "validation.date");
}

#[tokio::test]
async fn prix_detaille_et_disponibilite() {
    let ctx = contexte!();
    let a = ctx.agence("validee").await;
    let v = ctx.vehicule(&a, Some(5000), true).await;
    let (debut, fin) = (jour(70, 10), jour(77, 10));
    let url = |d: DateTime<Utc>, f: DateTime<Utc>, extra: &str| {
        format!("/vehicules/{v}/prix?debut={}&fin={}{extra}", q(&iso(d)), q(&iso(f)))
    };

    let r = ctx.get(&url(debut, fin, "&options=siegeBebe&livraison=true"), None).await;
    assert_eq!(r.statut, 200, "{}", r.corps);
    let p = &r.corps;
    assert_eq!((p["jours"].as_i64(), p["prixJourApplique"].as_i64()), (Some(7), Some(4500)));
    assert_eq!(p["sousTotalLocation"], 31500);
    assert_eq!(p["options"], json!([{ "code": "siegeBebe", "montant": 3500 }]));
    assert_eq!((p["fraisLivraison"].as_i64(), p["remise"].as_i64()), (Some(2000), Some(0)));
    assert_eq!(p["total"], 31500 + 3500 + 2000);
    assert_eq!((p["caution"].as_i64(), p["disponible"].as_bool()), (Some(40000), Some(true)));
    assert!(p["tarifId"].is_string());

    let r = ctx.get(&url(debut, fin, "&options=gps"), None).await;
    assert_eq!((r.statut.as_u16(), r.corps["code"].as_str()), (409, Some("OPTION_INDISPONIBLE")));
    assert_eq!(r.corps["details"], json!({ "option": "gps" }));
    let r = ctx.get(&url(debut, fin, "&options=parachute"), None).await;
    assert_eq!(
        (r.statut.as_u16(), r.corps["details"][0]["champ"].as_str()),
        (400, Some("options.0"))
    );

    ctx.bloquer(&a, v, debut + Duration::days(2), debut + Duration::days(3)).await;
    let r = ctx.get(&url(debut, fin, ""), None).await;
    assert_eq!(r.corps["disponible"], false);

    let r = ctx
        .get(
            &format!("/vehicules/pas-un-uuid/prix?debut={}&fin={}", q(&iso(debut)), q(&iso(fin))),
            None,
        )
        .await;
    assert_eq!(r.statut, 400);
    let r = ctx
        .get(
            &format!(
                "/vehicules/{}/prix?debut={}&fin={}",
                Uuid::new_v4(),
                q(&iso(debut)),
                q(&iso(fin))
            ),
            None,
        )
        .await;
    assert_eq!(r.statut, 404);
}

#[tokio::test]
async fn fiche_vehicule_publique() {
    let ctx = contexte!();
    let a = ctx.agence("validee").await;
    let v = ctx.vehicule(&a, Some(5000), true).await;
    sqlx::query("INSERT INTO photos_vehicule (vehicule_id, url, ordre) VALUES ($1, $2, 0)")
        .bind(v)
        .bind(format!("photo_vehicule/{}/{}.jpg", Uuid::new_v4(), Uuid::new_v4()))
        .execute(&ctx.db)
        .await
        .unwrap();

    let r = ctx.get(&format!("/vehicules/{v}"), None).await;
    assert_eq!(r.statut, 200, "{}", r.corps);
    let f = &r.corps;
    assert_eq!(
        (f["marque"].as_str(), f["categorie"].as_str()),
        (Some("Renault"), Some("citadine"))
    );
    assert_eq!(f["options"], json!({ "climatisation": true }));
    assert_eq!(f["tarif"]["prixJour"], 5000);
    assert_eq!(f["tarif"]["paliers"], json!([{ "aPartirDeJours": 7, "prixJour": 4500 }]));
    assert_eq!(f["tarif"]["supplements"]["livraison"], json!({ "forfait": 2000 }));
    assert_eq!(f["conditions"]["ageMinimum"], 21);
    assert_eq!(f["conditions"]["politiqueAnnulation"], "moderee");
    assert_eq!(f["agence"]["wilaya"], 6);
    assert_eq!(f["pointRetrait"]["commune"], "Béjaïa");
    assert!((f["pointRetrait"]["lat"].as_f64().unwrap() - 36.7509).abs() < 1e-6);
    assert_eq!(f["pointsRetraitAgence"].as_array().unwrap().len(), 1);
    let photo = f["photos"][0].as_str().unwrap();
    assert!(photo.contains("X-Amz-Signature="), "{photo}");

    let cache = ctx.vehicule(&a, Some(5000), false).await;
    assert_eq!(ctx.get(&format!("/vehicules/{cache}"), None).await.statut, 404);
    assert_eq!(ctx.get("/vehicules/123", None).await.statut, 400);
}

#[tokio::test]
async fn page_publique_d_une_agence() {
    let ctx = contexte!();
    let a = ctx.agence("validee").await;
    ctx.vehicule(&a, Some(5000), true).await;
    ctx.vehicule(&a, None, true).await;

    let r = ctx.get(&format!("/agences/page/{}", a.slug), None).await;
    assert_eq!(r.statut, 200, "{}", r.corps);
    assert_eq!(r.corps["id"], json!(a.id));
    assert_eq!(r.corps["logo"], Value::Null);
    assert_eq!(r.corps["points"][0]["nom"], "Agence centre");
    let mut prix: Vec<Value> =
        r.corps["vehicules"].as_array().unwrap().iter().map(|v| v["prixJour"].clone()).collect();
    prix.sort_by_key(|p| p.as_i64());
    assert_eq!(prix, [Value::Null, json!(5000)]);

    for slug in ["inconnue-123", "..%2Fadmin", "AB"] {
        assert_eq!(ctx.get(&format!("/agences/page/{slug}"), None).await.statut, 404, "{slug}");
    }
    let attente = ctx.agence("en_attente").await;
    assert_eq!(ctx.get(&format!("/agences/page/{}", attente.slug), None).await.statut, 404);
}
