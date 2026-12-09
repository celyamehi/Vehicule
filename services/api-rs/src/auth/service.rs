//! Connexion (section 3.1, décision D45) : code à 6 chiffres par e-mail ou par SMS, compte
//! Google, sessions à jeton de rafraîchissement. Même logique que `auth.service.ts`.

use chrono::{DateTime, Duration as DureeChrono, NaiveDate, Utc};
use rand::Rng;
use serde::Serialize;
use serde_json::Value;
use subtle::ConstantTimeEq;
use uuid::Uuid;

use crate::auth::jetons;
use crate::erreurs::{Code, ErreurApi};
use crate::etat::{Etat, serialiser_date_opt};
use crate::i18n::{Langue, traduire};

const DUREE_OTP_MINUTES: i64 = 5;

/// À qui envoyer le code : un numéro (SMS) ou une adresse e-mail (en minuscules).
#[derive(Clone, Debug)]
pub enum Destinataire {
    Telephone(String),
    Email(String),
}

impl Destinataire {
    fn identifiant(&self) -> &str {
        match self {
            Destinataire::Telephone(t) => t,
            Destinataire::Email(e) => e,
        }
    }

    /// Colonne de `codes_otp` qui porte ce destinataire.
    fn colonne(&self) -> &'static str {
        match self {
            Destinataire::Telephone(_) => "telephone",
            Destinataire::Email(_) => "email",
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Methodes {
    pub email: bool,
    pub sms: bool,
    pub google_client_id: Option<String>,
}

pub fn methodes(etat: &Etat) -> Methodes {
    Methodes {
        email: true,
        sms: etat.config.connexion_sms,
        google_client_id: etat.config.google_client_id.clone(),
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CodeEnvoye {
    pub envoye: bool,
    pub expire_dans_secondes: i64,
}

#[derive(sqlx::FromRow)]
struct Utilisateur {
    id: Uuid,
    statut: String,
    google_sub: Option<String>,
}

const COLONNES: &str = "id, statut::text AS statut, google_sub";

fn hacher(etat: &Etat, identifiant: &str, code: &str) -> String {
    jetons::hacher_code(&etat.config.jwt_refresh_secret, identifiant, code)
}

async fn compter_depuis_une_heure(
    etat: &Etat,
    colonne: &str,
    valeur: &str,
) -> Result<i64, ErreurApi> {
    // `colonne` vient d'une liste fermée (telephone, email, ip), jamais de la requête.
    let n: i64 = sqlx::query_scalar(&format!(
        "SELECT count(*) FROM codes_otp WHERE {colonne} = $1 AND created_at > now() - interval '1 hour'"
    ))
    .bind(valeur)
    .fetch_one(&etat.db)
    .await?;
    Ok(n)
}

/// Envoie un code à 6 chiffres. Limité par heure et par destinataire, et par adresse IP pour
/// qu'on ne puisse pas arroser des milliers de numéros ou d'adresses.
pub async fn envoyer_code(
    etat: &Etat,
    d: &Destinataire,
    langue: Langue,
    ip: Option<&str>,
) -> Result<CodeEnvoye, ErreurApi> {
    let c = &etat.config;
    if matches!(d, Destinataire::Telephone(_)) && !c.connexion_sms {
        return Err(Code::MethodeIndisponible.into());
    }
    let identifiant = d.identifiant();
    if compter_depuis_une_heure(etat, d.colonne(), identifiant).await? >= c.otp_max_envois_par_heure
    {
        return Err(Code::TropDeTentatives.into());
    }
    if let Some(ip) = ip
        && compter_depuis_une_heure(etat, "ip", ip).await? >= c.otp_max_envois_par_ip_heure
    {
        return Err(Code::TropDeTentatives.into());
    }

    // En développement, les comptes de test reçoivent un code fixe (jamais en production).
    let code_test = c
        .otp_code_test
        .as_ref()
        .filter(|_| c.environnement != crate::config::Environnement::Production)
        .filter(|_| c.otp_numeros_test.iter().any(|n| n == identifiant));
    let code = match code_test {
        Some(code) => code.clone(),
        None => format!("{:06}", rand::thread_rng().gen_range(0..1_000_000)),
    };
    sqlx::query(&format!(
        "INSERT INTO codes_otp ({}, ip, code_hash, expire_le) VALUES ($1, $2, $3, $4)",
        d.colonne()
    ))
    .bind(identifiant)
    .bind(ip)
    .bind(hacher(etat, identifiant, &code))
    .bind(Utc::now() + DureeChrono::minutes(DUREE_OTP_MINUTES))
    .execute(&etat.db)
    .await?;

    let texte = traduire(langue, "sms.otp", &[("code", &code)]);
    let envoi = match d {
        Destinataire::Telephone(t) => etat.sms.envoyer(t, &texte).await,
        Destinataire::Email(e) => {
            let sujet = traduire(langue, "email.sujetCode", &[("code", &code)]);
            etat.email.envoyer(e, &sujet, &texte).await
        }
    };
    envoi.map_err(ErreurApi::interne)?;
    Ok(CodeEnvoye { envoye: true, expire_dans_secondes: DUREE_OTP_MINUTES * 60 })
}

/// Vérifie le code ; crée le compte au premier passage ; ouvre une session.
pub async fn verifier_code(
    etat: &Etat,
    d: &Destinataire,
    code: &str,
    langue: Langue,
    appareil: Option<&str>,
) -> Result<ReponseConnexion, ErreurApi> {
    if matches!(d, Destinataire::Telephone(_)) && !etat.config.connexion_sms {
        return Err(Code::MethodeIndisponible.into());
    }
    let identifiant = d.identifiant();
    let otp: Option<(Uuid, String, DateTime<Utc>, i16)> = sqlx::query_as(&format!(
        "SELECT id, code_hash, expire_le, essais FROM codes_otp
         WHERE {} = $1 AND utilise_le IS NULL ORDER BY created_at DESC LIMIT 1",
        d.colonne()
    ))
    .bind(identifiant)
    .fetch_optional(&etat.db)
    .await?;
    let Some((otp_id, code_hash, expire_le, essais)) = otp else {
        return Err(Code::OtpInvalide.into());
    };
    if essais >= etat.config.otp_max_essais {
        return Err(Code::TropDeTentatives.into());
    }
    if expire_le < Utc::now() {
        return Err(Code::OtpExpire.into());
    }
    let recu = hacher(etat, identifiant, code);
    if !bool::from(code_hash.as_bytes().ct_eq(recu.as_bytes())) {
        sqlx::query("UPDATE codes_otp SET essais = essais + 1 WHERE id = $1")
            .bind(otp_id)
            .execute(&etat.db)
            .await?;
        return Err(Code::OtpInvalide.into());
    }
    // Usage unique, même en cas de double envoi simultané.
    let consomme = sqlx::query(
        "UPDATE codes_otp SET utilise_le = now(), updated_at = now()
         WHERE id = $1 AND utilise_le IS NULL",
    )
    .bind(otp_id)
    .execute(&etat.db)
    .await?;
    if consomme.rows_affected() == 0 {
        return Err(Code::OtpInvalide.into());
    }

    let u = match d {
        Destinataire::Telephone(t) => {
            sqlx::query_as::<_, Utilisateur>(&format!(
                "INSERT INTO utilisateurs (telephone, langue) VALUES ($1, $2::langue)
                 ON CONFLICT (telephone) DO UPDATE SET updated_at = now()
                 RETURNING {COLONNES}"
            ))
            .bind(t)
            .bind(langue.code())
            .fetch_one(&etat.db)
            .await?
        }
        Destinataire::Email(e) => trouver_ou_creer_par_email(etat, e, langue, None, None).await?,
    };
    if u.statut != "actif" {
        return Err(Code::AccesRefuse.into());
    }
    ouvrir_session(etat, u.id, appareil).await
}

/// Connexion avec un compte Google (jeton d'identité vérifié côté serveur).
pub async fn connexion_google(
    etat: &Etat,
    credential: &str,
    langue: Langue,
    appareil: Option<&str>,
) -> Result<ReponseConnexion, ErreurApi> {
    if etat.config.google_client_id.is_none() {
        return Err(Code::MethodeIndisponible.into());
    }
    let g = etat.google.verifier(credential).await?;
    let mut u: Option<Utilisateur> =
        sqlx::query_as(&format!("SELECT {COLONNES} FROM utilisateurs WHERE google_sub = $1"))
            .bind(&g.sub)
            .fetch_optional(&etat.db)
            .await?;
    if u.is_none()
        && let (Some(email), true) = (&g.email, g.email_verifie)
    {
        // Même personne que le compte ouvert avec cet e-mail (vérifié par Google) : on relie.
        let existant =
            trouver_ou_creer_par_email(etat, email, langue, g.prenom.as_deref(), g.nom.as_deref())
                .await?;
        match &existant.google_sub {
            Some(sub) if sub != &g.sub => return Err(Code::AccesRefuse.into()),
            Some(_) => u = Some(existant),
            None => {
                u = Some(
                    sqlx::query_as(&format!(
                        "UPDATE utilisateurs SET google_sub = $2, updated_at = now()
                             WHERE id = $1 RETURNING {COLONNES}"
                    ))
                    .bind(existant.id)
                    .bind(&g.sub)
                    .fetch_one(&etat.db)
                    .await?,
                )
            }
        }
    }
    let u = match u {
        Some(u) => u,
        None => {
            sqlx::query_as(&format!(
                "INSERT INTO utilisateurs (google_sub, langue, prenom, nom)
                 VALUES ($1, $2::langue, $3, $4) RETURNING {COLONNES}"
            ))
            .bind(&g.sub)
            .bind(langue.code())
            .bind(&g.prenom)
            .bind(&g.nom)
            .fetch_one(&etat.db)
            .await?
        }
    };
    if u.statut != "actif" {
        return Err(Code::AccesRefuse.into());
    }
    ouvrir_session(etat, u.id, appareil).await
}

/// Compte rattaché à cet e-mail vérifié, créé s'il n'existe pas (sans doublon en concurrence).
/// Compte d'un employé ajouté par e-mail : retrouvé, ou créé (langue française par défaut).
pub async fn compte_par_email(
    etat: &Etat,
    email: &str,
    prenom: Option<&str>,
    nom: Option<&str>,
) -> Result<Uuid, ErreurApi> {
    Ok(trouver_ou_creer_par_email(etat, email, Langue::Fr, prenom, nom).await?.id)
}

async fn trouver_ou_creer_par_email(
    etat: &Etat,
    email: &str,
    langue: Langue,
    prenom: Option<&str>,
    nom: Option<&str>,
) -> Result<Utilisateur, ErreurApi> {
    let requete = format!("SELECT {COLONNES} FROM utilisateurs WHERE lower(email) = $1");
    let lire = || sqlx::query_as::<_, Utilisateur>(&requete).bind(email).fetch_optional(&etat.db);
    if let Some(u) = lire().await? {
        return Ok(u);
    }
    let cree = sqlx::query_as::<_, Utilisateur>(&format!(
        "INSERT INTO utilisateurs (email, langue, prenom, nom) VALUES ($1, $2::langue, $3, $4)
         RETURNING {COLONNES}"
    ))
    .bind(email)
    .bind(langue.code())
    .bind(prenom)
    .bind(nom)
    .fetch_one(&etat.db)
    .await;
    match cree {
        Ok(u) => Ok(u),
        Err(sqlx::Error::Database(e)) if e.code().as_deref() == Some("23505") => {
            lire().await?.ok_or(ErreurApi::new(Code::Conflit))
        }
        Err(e) => Err(e.into()),
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgenceMembre {
    pub id: Uuid,
    pub raison_sociale: String,
    pub statut: String,
    pub role: String,
    pub permissions: Value,
}

/// Profil et agences dont l'utilisateur est membre (même forme que NestJS).
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Profil {
    pub id: Uuid,
    pub telephone: Option<String>,
    pub telephone_contact: Option<String>,
    pub email: Option<String>,
    pub google: bool,
    pub nom: Option<String>,
    pub prenom: Option<String>,
    pub date_naissance: Option<NaiveDate>,
    pub langue: String,
    pub admin: bool,
    #[serde(serialize_with = "serialiser_date_opt")]
    pub consentement_le: Option<DateTime<Utc>>,
    pub agences: Vec<AgenceMembre>,
}

type LigneProfil = (
    Uuid,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<NaiveDate>,
    String,
    String,
    Option<DateTime<Utc>>,
);

pub async fn profil(etat: &Etat, utilisateur_id: Uuid) -> Result<Profil, ErreurApi> {
    let u: Option<LigneProfil> = sqlx::query_as(
        "SELECT id, telephone, telephone_contact, email, google_sub, nom, prenom, date_naissance,
                langue::text, role_plateforme::text, consentement_le
         FROM utilisateurs WHERE id = $1",
    )
    .bind(utilisateur_id)
    .fetch_optional(&etat.db)
    .await?;
    let Some((
        id,
        telephone,
        telephone_contact,
        email,
        google_sub,
        nom,
        prenom,
        date_naissance,
        langue,
        role,
        consentement_le,
    )) = u
    else {
        return Err(Code::Introuvable.into());
    };
    let agences: Vec<(Uuid, String, String, String, Value)> = sqlx::query_as(
        "SELECT a.id, a.raison_sociale, a.statut::text, m.role::text, m.permissions
         FROM membres_agence m JOIN agences a ON a.id = m.agence_id
         WHERE m.utilisateur_id = $1 AND m.actif",
    )
    .bind(utilisateur_id)
    .fetch_all(&etat.db)
    .await?;
    Ok(Profil {
        id,
        telephone,
        telephone_contact,
        email,
        google: google_sub.is_some(),
        nom,
        prenom,
        date_naissance,
        langue,
        admin: role == "admin",
        consentement_le,
        agences: agences
            .into_iter()
            .map(|(id, raison_sociale, statut, role, permissions)| AgenceMembre {
                id,
                raison_sociale,
                statut,
                role,
                permissions,
            })
            .collect(),
    })
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReponseConnexion {
    pub jeton_acces: String,
    pub jeton_rafraichissement: String,
    pub utilisateur: Profil,
}

pub async fn ouvrir_session(
    etat: &Etat,
    utilisateur_id: Uuid,
    appareil: Option<&str>,
) -> Result<ReponseConnexion, ErreurApi> {
    let utilisateur = profil(etat, utilisateur_id).await?;
    let jeton_rafraichissement = jetons::jeton_aleatoire();
    sqlx::query(
        "INSERT INTO sessions (utilisateur_id, jeton_hash, expire_le, appareil)
         VALUES ($1, $2, $3, $4)",
    )
    .bind(utilisateur_id)
    .bind(jetons::sha256_hex(&jeton_rafraichissement))
    .bind(Utc::now() + DureeChrono::days(etat.config.refresh_ttl_jours))
    .bind(appareil)
    .execute(&etat.db)
    .await?;
    let jeton_acces =
        jetons::signer(&etat.config.jwt_access_secret, utilisateur_id, etat.config.jwt_access_ttl);
    Ok(ReponseConnexion { jeton_acces, jeton_rafraichissement, utilisateur })
}

/// Rotation du jeton de rafraîchissement : l'ancien est révoqué.
pub async fn rafraichir(etat: &Etat, jeton: &str) -> Result<ReponseConnexion, ErreurApi> {
    let session: Option<(Uuid, Option<String>)> = sqlx::query_as(
        "UPDATE sessions SET revoque_le = now(), updated_at = now()
         WHERE jeton_hash = $1 AND revoque_le IS NULL AND expire_le > now()
         RETURNING utilisateur_id, appareil",
    )
    .bind(jetons::sha256_hex(jeton))
    .fetch_optional(&etat.db)
    .await?;
    let Some((utilisateur_id, appareil)) = session else {
        return Err(Code::JetonInvalide.into());
    };
    let statut: Option<String> =
        sqlx::query_scalar("SELECT statut::text FROM utilisateurs WHERE id = $1")
            .bind(utilisateur_id)
            .fetch_optional(&etat.db)
            .await?;
    if statut.as_deref() != Some("actif") {
        return Err(Code::JetonInvalide.into());
    }
    ouvrir_session(etat, utilisateur_id, appareil.as_deref()).await
}

pub async fn deconnecter(etat: &Etat, jeton: &str) -> Result<(), ErreurApi> {
    sqlx::query("UPDATE sessions SET revoque_le = now(), updated_at = now() WHERE jeton_hash = $1")
        .bind(jetons::sha256_hex(jeton))
        .execute(&etat.db)
        .await?;
    Ok(())
}
