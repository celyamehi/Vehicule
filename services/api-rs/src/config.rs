//! Configuration lue dans les variables d'environnement : mêmes noms et mêmes valeurs par défaut
//! que l'API NestJS (`packages/api/src/config.ts`), pour pouvoir passer de l'une à l'autre.

use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Environnement {
    Developpement,
    Test,
    Production,
}

#[derive(Clone, Debug)]
pub enum ModeEmail {
    Console,
    Smtp { url: String },
}

/// Stockage compatible S3 (SeaweedFS en développement).
#[derive(Clone, Debug)]
pub struct ConfigS3 {
    pub endpoint: String,
    pub region: String,
    pub bucket: String,
    pub cle_acces: String,
    pub cle_secrete: String,
    /// Adresse publique du stockage vue par les navigateurs (URL signées).
    pub url_publique: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Config {
    pub environnement: Environnement,
    pub port: u16,
    pub database_url: String,
    pub jwt_access_secret: String,
    pub jwt_refresh_secret: String,
    pub jwt_access_ttl: Duration,
    pub refresh_ttl_jours: i64,
    /// Connexion par code SMS (D45) : active par défaut hors production seulement.
    pub connexion_sms: bool,
    pub email: ModeEmail,
    pub email_expediteur: String,
    /// Connexion Google désactivée s'il est absent.
    pub google_client_id: Option<String>,
    /// Nombre de proxys devant l'API, pour lire la vraie adresse IP du visiteur.
    pub trust_proxy: usize,
    /// Tâches planifiées (expiration des réservations), désactivables pour les tests.
    pub jobs_actifs: bool,
    pub web_origins: Vec<String>,
    pub s3: ConfigS3,
    pub otp_max_envois_par_heure: i64,
    pub otp_max_essais: i16,
    pub otp_max_envois_par_ip_heure: i64,
    /// Développement uniquement : code fixe pour les identifiants de test.
    pub otp_code_test: Option<String>,
    pub otp_numeros_test: Vec<String>,
}

impl Config {
    /// Charge le `.env` racine du monorepo (sans écraser les variables déjà définies), puis lit
    /// l'environnement.
    pub fn depuis_environnement() -> Result<Self, String> {
        let racine = concat!(env!("CARGO_MANIFEST_DIR"), "/../../.env");
        let _ = dotenvy::from_path(racine);
        let _ = dotenvy::dotenv();
        Self::lire(|cle| std::env::var(cle).ok())
    }

    /// Lit la configuration à partir d'une fonction de lecture (les tests passent la leur).
    pub fn lire(lire: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let mut invalides: Vec<&str> = Vec::new();
        let texte = |cle: &str| lire(cle).filter(|v| !v.trim().is_empty());

        let environnement = match texte("NODE_ENV").as_deref() {
            None | Some("development") => Environnement::Developpement,
            Some("test") => Environnement::Test,
            Some("production") => Environnement::Production,
            Some(_) => {
                invalides.push("NODE_ENV");
                Environnement::Developpement
            }
        };

        macro_rules! nombre {
            ($cle:expr, $defaut:expr) => {
                match texte($cle) {
                    None => $defaut,
                    Some(v) => v.trim().parse().unwrap_or_else(|_| {
                        invalides.push($cle);
                        $defaut
                    }),
                }
            };
        }
        let booleen = |cle: &'static str, invalides: &mut Vec<&str>| match texte(cle).as_deref() {
            None => None,
            Some("true") => Some(true),
            Some("false") => Some(false),
            Some(_) => {
                invalides.push(cle);
                None
            }
        };

        let port: u16 = match texte("PORT") {
            Some(_) => nombre!("PORT", 4000),
            None => nombre!("API_PORT", 4000),
        };
        let database_url = texte("DATABASE_URL").unwrap_or_else(|| {
            invalides.push("DATABASE_URL");
            String::new()
        });
        let secret = |cle: &'static str, invalides: &mut Vec<&str>| match texte(cle) {
            Some(v) if v.len() >= 8 => v,
            _ => {
                invalides.push(cle);
                String::new()
            }
        };
        let jwt_access_secret = secret("JWT_ACCESS_SECRET", &mut invalides);
        let jwt_refresh_secret = secret("JWT_REFRESH_SECRET", &mut invalides);
        let jwt_access_ttl = match duree(&texte("JWT_ACCESS_TTL").unwrap_or_else(|| "15m".into())) {
            Some(d) => d,
            None => {
                invalides.push("JWT_ACCESS_TTL");
                Duration::from_secs(900)
            }
        };
        let refresh_ttl_jours = nombre!("REFRESH_TTL_JOURS", 30);
        let connexion_sms = booleen("CONNEXION_SMS", &mut invalides)
            .unwrap_or(environnement != Environnement::Production);
        let email = match texte("EMAIL_PROVIDER").as_deref() {
            None | Some("console") => ModeEmail::Console,
            Some("smtp") => match texte("SMTP_URL") {
                Some(url) => ModeEmail::Smtp { url },
                None => return Err("SMTP_URL est obligatoire avec EMAIL_PROVIDER=smtp".into()),
            },
            Some(_) => {
                invalides.push("EMAIL_PROVIDER");
                ModeEmail::Console
            }
        };
        let email_expediteur = texte("EMAIL_EXPEDITEUR")
            .unwrap_or_else(|| "Location Béjaïa <no-reply@localhost>".into());
        let google_client_id = texte("GOOGLE_CLIENT_ID");
        let trust_proxy = nombre!("TRUST_PROXY", 0);
        let jobs_actifs = booleen("JOBS_ACTIFS", &mut invalides).unwrap_or(true);
        let web_origins = texte("WEB_ORIGINS")
            .unwrap_or_else(|| {
                "http://localhost:3000,http://localhost:3001,http://localhost:3002".into()
            })
            .split(',')
            .map(|o| o.trim().to_string())
            .filter(|o| !o.is_empty())
            .collect();
        let mut requis = |cle: &'static str| {
            texte(cle).unwrap_or_else(|| {
                invalides.push(cle);
                String::new()
            })
        };
        let s3 = ConfigS3 {
            cle_acces: requis("S3_ACCESS_KEY"),
            cle_secrete: requis("S3_SECRET_KEY"),
            endpoint: texte("S3_ENDPOINT").unwrap_or_else(|| "http://localhost:9000".into()),
            region: texte("S3_REGION").unwrap_or_else(|| "us-east-1".into()),
            bucket: texte("S3_BUCKET").unwrap_or_else(|| "lvb".into()),
            url_publique: texte("S3_URL_PUBLIQUE"),
        };
        let otp_code_test = texte("OTP_CODE_TEST");
        if let Some(c) = &otp_code_test
            && (c.len() != 6 || !c.bytes().all(|b| b.is_ascii_digit()))
        {
            invalides.push("OTP_CODE_TEST");
        }
        let otp_numeros_test = texte("OTP_NUMEROS_TEST")
            .unwrap_or_default()
            .split(',')
            .map(|x| x.trim().to_string())
            .filter(|x| !x.is_empty())
            .collect();

        let config = Config {
            environnement,
            port,
            database_url,
            jwt_access_secret,
            jwt_refresh_secret,
            jwt_access_ttl,
            refresh_ttl_jours,
            connexion_sms,
            email,
            email_expediteur,
            google_client_id,
            trust_proxy,
            jobs_actifs,
            web_origins,
            s3,
            otp_max_envois_par_heure: nombre!("OTP_MAX_ENVOIS_PAR_HEURE", 5),
            otp_max_essais: nombre!("OTP_MAX_ESSAIS", 5),
            otp_max_envois_par_ip_heure: nombre!("OTP_MAX_ENVOIS_PAR_IP_HEURE", 20),
            otp_code_test,
            otp_numeros_test,
        };

        if !invalides.is_empty() {
            return Err(format!("Configuration invalide (.env) : {}", invalides.join(", ")));
        }
        if config.environnement == Environnement::Production {
            if config.otp_code_test.is_some() {
                return Err("OTP_CODE_TEST est interdit en production".into());
            }
            if config.jwt_access_secret.starts_with("a_changer") {
                return Err("JWT_ACCESS_SECRET doit être changé en production".into());
            }
            if matches!(config.email, ModeEmail::Console) {
                return Err("EMAIL_PROVIDER=smtp est obligatoire en production (sinon aucun code \
                            n'est envoyé)"
                    .into());
            }
        }
        Ok(config)
    }
}

/// Durée au format de la bibliothèque `ms` utilisée par NestJS : « 15m », « 1h », « 30s », « 7d ».
/// Un nombre sans unité est compté en millisecondes, comme dans NestJS.
pub fn duree(v: &str) -> Option<Duration> {
    let v = v.trim();
    let fin = v.find(|c: char| !c.is_ascii_digit()).unwrap_or(v.len());
    let (n, unite) = v.split_at(fin);
    let n: u64 = n.parse().ok()?;
    let ms = match unite.trim() {
        "" | "ms" => n,
        "s" => n * 1_000,
        "m" => n * 60_000,
        "h" => n * 3_600_000,
        "d" => n * 86_400_000,
        "w" => n * 7 * 86_400_000,
        _ => return None,
    };
    Some(Duration::from_millis(ms))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn depuis(paires: &[(&str, &str)]) -> Result<Config, String> {
        let m: HashMap<String, String> =
            paires.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        Config::lire(|k| m.get(k).cloned())
    }

    const BASE: &[(&str, &str)] = &[
        ("DATABASE_URL", "postgres://x"),
        ("JWT_ACCESS_SECRET", "secret-acces"),
        ("JWT_REFRESH_SECRET", "secret-rafraichissement"),
        ("S3_ACCESS_KEY", "acces"),
        ("S3_SECRET_KEY", "secret"),
    ];

    #[test]
    fn lit_les_durees_de_nestjs() {
        assert_eq!(duree("15m"), Some(Duration::from_secs(900)));
        assert_eq!(duree("1h"), Some(Duration::from_secs(3600)));
        assert_eq!(duree("30s"), Some(Duration::from_secs(30)));
        assert_eq!(duree("2d"), Some(Duration::from_secs(172_800)));
        assert_eq!(duree("x"), None);
    }

    #[test]
    fn valeurs_par_defaut() {
        let c = depuis(BASE).unwrap();
        assert_eq!(c.port, 4000);
        assert!(c.connexion_sms, "SMS actif hors production");
        assert_eq!(c.otp_max_envois_par_ip_heure, 20);
        assert_eq!(c.web_origins.len(), 3);
        assert!(c.google_client_id.is_none());
        assert_eq!(
            (c.s3.endpoint.as_str(), c.s3.bucket.as_str()),
            ("http://localhost:9000", "lvb")
        );
    }

    #[test]
    fn refuse_une_configuration_incomplete() {
        let e = depuis(&[("JWT_ACCESS_SECRET", "court")]).unwrap_err();
        assert!(e.contains("DATABASE_URL") && e.contains("JWT_ACCESS_SECRET"), "{e}");
    }

    #[test]
    fn garde_fous_de_production() {
        let mut p = BASE.to_vec();
        p.push(("NODE_ENV", "production"));
        assert!(depuis(&p).unwrap_err().contains("EMAIL_PROVIDER"));
        p.push(("EMAIL_PROVIDER", "smtp"));
        assert!(depuis(&p).unwrap_err().contains("SMTP_URL"));
        p.push(("SMTP_URL", "smtps://u:p@smtp.exemple.dz:465"));
        let c = depuis(&p).unwrap();
        assert!(!c.connexion_sms, "pas de SMS en production par défaut");
        p.push(("OTP_CODE_TEST", "123456"));
        assert!(depuis(&p).unwrap_err().contains("OTP_CODE_TEST"));
    }
}
