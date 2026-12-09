//! Stockage de fichiers (photos, documents) — interface S3, jamais de fichier en base.
//!
//! Les navigateurs téléversent et lisent directement dans le stockage grâce à des URL signées
//! (AWS Signature V4) de courte durée. La signature est calculée ici, sans SDK : elle marche
//! avec tout service compatible S3 (SeaweedFS en développement, Supabase, R2, MinIO…).

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use regex::Regex;
use sha2::{Digest, Sha256};
use std::{sync::LazyLock, time::Duration};
use uuid::Uuid;

/// Usages autorisés pour un fichier (`TYPES_FICHIERS` de `@lvb/shared`).
pub const TYPES_FICHIERS: &[&str] =
    &["photo_vehicule", "document_identite", "justificatif_agence", "photo_etat_des_lieux", "logo"];
pub const TYPES_MIME: &[&str] = &["image/jpeg", "image/png", "image/webp", "application/pdf"];

#[async_trait]
pub trait Stockage: Send + Sync {
    /// URL signée pour téléverser (PUT) un fichier de ce type et de cette taille, 10 minutes.
    fn url_televersement(&self, cle: &str, type_mime: &str, taille: u64) -> String;
    /// URL de lecture signée, à durée courte (section 11).
    fn url_lecture(&self, cle: &str, duree: Duration) -> String;
    async fn deposer(&self, cle: &str, contenu: Vec<u8>, type_mime: &str) -> Result<(), String>;
    async fn lire(&self, cle: &str) -> Result<Vec<u8>, String>;
}

/// Durée par défaut des URL de lecture (5 minutes).
pub const LECTURE_COURTE: Duration = Duration::from_secs(300);

/// Clé unique : `<usage>/<proprietaire>/<uuid>.<ext>`.
pub fn nouvelle_cle(usage: &str, proprietaire: Uuid, type_mime: &str) -> String {
    let ext = match type_mime {
        "image/jpeg" => "jpg",
        "image/png" => "png",
        "image/webp" => "webp",
        "application/pdf" => "pdf",
        _ => "bin",
    };
    format!("{usage}/{proprietaire}/{}.{ext}", Uuid::new_v4())
}

static FORME_CLE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^([a-z_]+)/([0-9a-f-]{36})/[0-9a-f-]{36}\.(jpg|png|webp|pdf|bin)$").unwrap()
});

/// Vrai si `cle` a exactement la forme produite par [`nouvelle_cle`] pour l'un des `usages` et
/// ce `proprietaire`. Le format strict (pas de « .. », pas de sous-dossier) empêche de référencer
/// le fichier d'un autre utilisateur (pièce d'identité, etc.).
pub fn cle_appartient(cle: &str, usages: &[&str], proprietaire: Uuid) -> bool {
    FORME_CLE.captures(cle).is_some_and(|m| {
        usages.contains(&&m[1]) && m[2].eq_ignore_ascii_case(&proprietaire.to_string())
    })
}

// --------------------------------------------------------------------------------------------
// Signature V4
// --------------------------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct Identifiants {
    pub region: String,
    pub cle_acces: String,
    pub cle_secrete: String,
}

/// Encodage des URI exigé par la signature V4 (tout sauf A-Z a-z 0-9 - _ . ~).
fn encoder(v: &str, garder_barres: bool) -> String {
    let mut s = String::new();
    for b in v.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                s.push(b as char)
            }
            b'/' if garder_barres => s.push('/'),
            _ => s.push_str(&format!("%{b:02X}")),
        }
    }
    s
}

fn hmac(cle: &[u8], donnees: &str) -> Vec<u8> {
    let mut m = Hmac::<Sha256>::new_from_slice(cle).expect("clé HMAC");
    m.update(donnees.as_bytes());
    m.finalize().into_bytes().to_vec()
}

fn sha256_hex(donnees: &[u8]) -> String {
    hex::encode(Sha256::digest(donnees))
}

/// Une requête à signer : méthode, hôte, chemin (non encodé) et en-têtes signés.
pub struct Requete<'a> {
    pub methode: &'a str,
    pub hote: &'a str,
    pub chemin: &'a str,
    /// En-têtes signés en plus de `host` (noms en minuscules).
    pub entetes: Vec<(&'a str, String)>,
}

impl Identifiants {
    fn signature(&self, chaine: &str, jour: &str) -> String {
        let k = hmac(format!("AWS4{}", self.cle_secrete).as_bytes(), jour);
        let k = hmac(&k, &self.region);
        let k = hmac(&k, "s3");
        let k = hmac(&k, "aws4_request");
        hex::encode(hmac(&k, chaine))
    }

    fn canonique(
        r: &Requete,
        requete: &[(String, String)],
        empreinte_contenu: &str,
    ) -> (String, String) {
        let mut entetes: Vec<(String, String)> = r
            .entetes
            .iter()
            .map(|(k, v)| (k.to_lowercase(), v.trim().to_string()))
            .chain([("host".to_string(), r.hote.to_string())])
            .collect();
        entetes.sort();
        let signes = entetes.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>().join(";");
        let mut requete: Vec<(String, String)> =
            requete.iter().map(|(k, v)| (encoder(k, false), encoder(v, false))).collect();
        requete.sort();
        let canonique = format!(
            "{}\n{}\n{}\n{}\n{}\n{}",
            r.methode,
            encoder(r.chemin, true),
            requete.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("&"),
            entetes.iter().map(|(k, v)| format!("{k}:{v}\n")).collect::<String>(),
            signes,
            empreinte_contenu
        );
        (canonique, signes)
    }

    /// Chaîne de requête d'une URL pré-signée (paramètres X-Amz-*), valable `duree`.
    pub fn presigner(&self, r: &Requete, maintenant: DateTime<Utc>, duree: Duration) -> String {
        let horodatage = maintenant.format("%Y%m%dT%H%M%SZ").to_string();
        let jour = maintenant.format("%Y%m%d").to_string();
        let portee = format!("{jour}/{}/s3/aws4_request", self.region);
        let mut signes: Vec<&str> = r.entetes.iter().map(|(k, _)| *k).chain(["host"]).collect();
        signes.sort();
        let mut requete = vec![
            ("X-Amz-Algorithm".to_string(), "AWS4-HMAC-SHA256".to_string()),
            ("X-Amz-Credential".to_string(), format!("{}/{portee}", self.cle_acces)),
            ("X-Amz-Date".to_string(), horodatage.clone()),
            ("X-Amz-Expires".to_string(), duree.as_secs().to_string()),
            ("X-Amz-SignedHeaders".to_string(), signes.join(";")),
        ];
        let (canonique, _) = Self::canonique(r, &requete, "UNSIGNED-PAYLOAD");
        let chaine = format!(
            "AWS4-HMAC-SHA256\n{horodatage}\n{portee}\n{}",
            sha256_hex(canonique.as_bytes())
        );
        requete.push(("X-Amz-Signature".to_string(), self.signature(&chaine, &jour)));
        requete
            .iter()
            .map(|(k, v)| format!("{}={}", encoder(k, false), encoder(v, false)))
            .collect::<Vec<_>>()
            .join("&")
    }

    /// En-têtes `authorization`, `x-amz-date` et `x-amz-content-sha256` d'une requête signée.
    pub fn signer_entetes(
        &self,
        r: &Requete,
        contenu: &[u8],
        maintenant: DateTime<Utc>,
    ) -> Vec<(String, String)> {
        let horodatage = maintenant.format("%Y%m%dT%H%M%SZ").to_string();
        let jour = maintenant.format("%Y%m%d").to_string();
        let portee = format!("{jour}/{}/s3/aws4_request", self.region);
        let empreinte = sha256_hex(contenu);
        let mut entetes = r.entetes.clone();
        entetes.push(("x-amz-date", horodatage.clone()));
        entetes.push(("x-amz-content-sha256", empreinte.clone()));
        let complete = Requete { entetes, ..*r };
        let (canonique, signes) = Self::canonique(&complete, &[], &empreinte);
        let chaine = format!(
            "AWS4-HMAC-SHA256\n{horodatage}\n{portee}\n{}",
            sha256_hex(canonique.as_bytes())
        );
        vec![
            (
                "authorization".into(),
                format!(
                    "AWS4-HMAC-SHA256 Credential={}/{portee}, SignedHeaders={signes}, Signature={}",
                    self.cle_acces,
                    self.signature(&chaine, &jour)
                ),
            ),
            ("x-amz-date".into(), horodatage),
            ("x-amz-content-sha256".into(), empreinte),
        ]
    }
}

// --------------------------------------------------------------------------------------------
// Service S3 (adressage par chemin : <point d'accès>/<bucket>/<clé>)
// --------------------------------------------------------------------------------------------

/// Adresse découpée : « http://localhost:9000 » → (« http », « localhost:9000 »).
fn decouper(url: &str) -> (String, String) {
    let (schema, reste) = url.split_once("://").unwrap_or(("https", url));
    let hote = reste.split('/').next().unwrap_or("").to_string();
    let hote = hote
        .strip_suffix(":80")
        .filter(|_| schema == "http")
        .or_else(|| hote.strip_suffix(":443").filter(|_| schema == "https"))
        .map(str::to_string)
        .unwrap_or(hote);
    (schema.to_string(), hote)
}

pub struct StockageS3 {
    ids: Identifiants,
    bucket: String,
    /// Adresse vue par l'API (dans le réseau interne).
    interne: (String, String),
    /// Adresse vue par les navigateurs, pour les URL signées.
    publique: (String, String),
    http: reqwest::Client,
}

impl StockageS3 {
    pub fn new(
        ids: Identifiants,
        bucket: String,
        endpoint: &str,
        url_publique: Option<&str>,
    ) -> Self {
        StockageS3 {
            ids,
            bucket,
            interne: decouper(endpoint),
            publique: decouper(url_publique.unwrap_or(endpoint)),
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(30))
                .build()
                .expect("client HTTP"),
        }
    }

    fn chemin(&self, cle: &str) -> String {
        format!("/{}/{cle}", self.bucket)
    }

    fn url_signee(
        &self,
        methode: &str,
        cle: &str,
        entetes: Vec<(&str, String)>,
        duree: Duration,
    ) -> String {
        let (schema, hote) = &self.publique;
        let chemin = self.chemin(cle);
        let r = Requete { methode, hote, chemin: &chemin, entetes };
        let requete = self.ids.presigner(&r, Utc::now(), duree);
        format!("{schema}://{hote}{}?{requete}", encoder(&chemin, true))
    }

    /// Requête signée vers le stockage (adresse interne).
    async fn envoyer(
        &self,
        methode: reqwest::Method,
        chemin: &str,
        entetes: Vec<(&str, String)>,
        contenu: Vec<u8>,
    ) -> Result<reqwest::Response, String> {
        let (schema, hote) = &self.interne;
        let r = Requete { methode: methode.as_str(), hote, chemin, entetes: entetes.clone() };
        let mut req = self
            .http
            .request(methode.clone(), format!("{schema}://{hote}{}", encoder(chemin, true)));
        for (k, v) in entetes
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .chain(self.ids.signer_entetes(&r, &contenu, Utc::now()))
        {
            req = req.header(k, v);
        }
        req.body(contenu).send().await.map_err(|e| e.to_string())
    }

    /// Crée le bucket s'il n'existe pas (au démarrage, sans jamais bloquer l'API).
    pub async fn preparer_bucket(&self) -> Result<(), String> {
        let chemin = format!("/{}", self.bucket);
        let r = self.envoyer(reqwest::Method::HEAD, &chemin, vec![], vec![]).await?;
        if r.status().is_success() {
            return Ok(());
        }
        let r = self.envoyer(reqwest::Method::PUT, &chemin, vec![], vec![]).await?;
        if r.status().is_success() || r.status() == reqwest::StatusCode::CONFLICT {
            tracing::info!("bucket {} créé", self.bucket);
            Ok(())
        } else {
            Err(format!("création du bucket : {}", r.status()))
        }
    }
}

#[async_trait]
impl Stockage for StockageS3 {
    fn url_televersement(&self, cle: &str, type_mime: &str, taille: u64) -> String {
        let entetes =
            vec![("content-length", taille.to_string()), ("content-type", type_mime.into())];
        self.url_signee("PUT", cle, entetes, Duration::from_secs(600))
    }

    fn url_lecture(&self, cle: &str, duree: Duration) -> String {
        self.url_signee("GET", cle, vec![], duree)
    }

    async fn deposer(&self, cle: &str, contenu: Vec<u8>, type_mime: &str) -> Result<(), String> {
        let entetes = vec![("content-type", type_mime.to_string())];
        let r = self.envoyer(reqwest::Method::PUT, &self.chemin(cle), entetes, contenu).await?;
        if r.status().is_success() { Ok(()) } else { Err(format!("dépôt : {}", r.status())) }
    }

    async fn lire(&self, cle: &str) -> Result<Vec<u8>, String> {
        let r = self.envoyer(reqwest::Method::GET, &self.chemin(cle), vec![], vec![]).await?;
        if !r.status().is_success() {
            return Err(format!("lecture : {}", r.status()));
        }
        Ok(r.bytes().await.map_err(|e| e.to_string())?.to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Exemple officiel de la documentation AWS (« Authenticating Requests: Using Query
    /// Parameters ») : GET de test.txt, 24 h, signature connue.
    #[test]
    fn url_presignee_de_la_documentation_aws() {
        let ids = Identifiants {
            region: "us-east-1".into(),
            cle_acces: "AKIAIOSFODNN7EXAMPLE".into(),
            cle_secrete: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".into(),
        };
        let r = Requete {
            methode: "GET",
            hote: "examplebucket.s3.amazonaws.com",
            chemin: "/test.txt",
            entetes: vec![],
        };
        let quand = DateTime::parse_from_rfc3339("2013-05-24T00:00:00Z").unwrap().to_utc();
        let q = ids.presigner(&r, quand, Duration::from_secs(86400));
        assert!(
            q.ends_with(
                "X-Amz-Signature=aeeed9bbccd4d02ee5c0109b86d86835f995330da4c265957d157751f604d404"
            ),
            "{q}"
        );
        assert!(q.contains(
            "X-Amz-Credential=AKIAIOSFODNN7EXAMPLE%2F20130524%2Fus-east-1%2Fs3%2Faws4_request"
        ));
    }

    /// Exemple officiel « Authenticating Requests: Using the Authorization Header » (GET
    /// avec en-tête Range) : signature connue.
    #[test]
    fn entetes_signes_de_la_documentation_aws() {
        let ids = Identifiants {
            region: "us-east-1".into(),
            cle_acces: "AKIAIOSFODNN7EXAMPLE".into(),
            cle_secrete: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".into(),
        };
        let r = Requete {
            methode: "GET",
            hote: "examplebucket.s3.amazonaws.com",
            chemin: "/test.txt",
            entetes: vec![("range", "bytes=0-9".into())],
        };
        let quand = DateTime::parse_from_rfc3339("2013-05-24T00:00:00Z").unwrap().to_utc();
        let e = ids.signer_entetes(&r, b"", quand);
        assert!(
            e[0].1.ends_with(
                "Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"
            ),
            "{}",
            e[0].1
        );
    }

    #[test]
    fn cles_de_fichiers() {
        let moi = Uuid::new_v4();
        let cle = nouvelle_cle("document_identite", moi, "image/png");
        assert!(cle.starts_with(&format!("document_identite/{moi}/")) && cle.ends_with(".png"));
        assert!(cle_appartient(&cle, &["document_identite"], moi));
        assert!(!cle_appartient(&cle, &["logo"], moi));
        assert!(!cle_appartient(&cle, &["document_identite"], Uuid::new_v4()));
        let detour = format!("logo/{moi}/../../{cle}");
        assert!(!cle_appartient(&detour, &["logo"], moi));
        assert!(nouvelle_cle("logo", moi, "text/plain").ends_with(".bin"));
    }

    #[test]
    fn adresses() {
        assert_eq!(decouper("http://localhost:9000"), ("http".into(), "localhost:9000".into()));
        assert_eq!(
            decouper("https://s3.exemple.dz:443/"),
            ("https".into(), "s3.exemple.dz".into())
        );
        assert_eq!(decouper("http://h:80"), ("http".into(), "h".into()));
    }
}
