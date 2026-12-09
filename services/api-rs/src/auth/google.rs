//! Vérification du jeton d'identité Google (« credential » de Google Identity Services) :
//! signature RS256 vérifiée avec les clés publiques de Google, émetteur et audience contrôlés.

use async_trait::async_trait;
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header, jwk::JwkSet};
use serde::Deserialize;
use std::time::{Duration, Instant};
use tokio::sync::RwLock;

use crate::erreurs::{Code, ErreurApi};

const URL_CLES: &str = "https://www.googleapis.com/oauth2/v3/certs";

#[derive(Clone, Debug, PartialEq)]
pub struct IdentiteGoogle {
    pub sub: String,
    pub email: Option<String>,
    pub email_verifie: bool,
    pub prenom: Option<String>,
    pub nom: Option<String>,
}

#[async_trait]
pub trait VerificateurGoogle: Send + Sync {
    async fn verifier(&self, credential: &str) -> Result<IdentiteGoogle, ErreurApi>;
}

#[derive(Deserialize)]
struct Revendications {
    sub: String,
    email: Option<String>,
    email_verified: Option<bool>,
    given_name: Option<String>,
    family_name: Option<String>,
}

/// Vérificateur réel ; les clés de Google sont gardées en cache une heure.
pub struct VerificateurGoogleJwks {
    client_id: Option<String>,
    http: reqwest::Client,
    cache: RwLock<Option<(Instant, JwkSet)>>,
}

impl VerificateurGoogleJwks {
    pub fn new(client_id: Option<String>) -> Self {
        VerificateurGoogleJwks {
            client_id,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .build()
                .expect("client HTTP"),
            cache: RwLock::new(None),
        }
    }

    async fn cles(&self, recharger: bool) -> Result<JwkSet, String> {
        if !recharger
            && let Some((le, cles)) = &*self.cache.read().await
            && le.elapsed() < Duration::from_secs(3600)
        {
            return Ok(cles.clone());
        }
        let cles: JwkSet = self
            .http
            .get(URL_CLES)
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .map_err(|e| e.to_string())?
            .json()
            .await
            .map_err(|e| e.to_string())?;
        *self.cache.write().await = Some((Instant::now(), cles.clone()));
        Ok(cles)
    }
}

#[async_trait]
impl VerificateurGoogle for VerificateurGoogleJwks {
    async fn verifier(&self, credential: &str) -> Result<IdentiteGoogle, ErreurApi> {
        let Some(client_id) = &self.client_id else {
            return Err(Code::MethodeIndisponible.into());
        };
        let invalide = || ErreurApi::new(Code::JetonInvalide);
        let entete = decode_header(credential).map_err(|_| invalide())?;
        let kid = entete.kid.ok_or_else(invalide)?;
        // Clé inconnue : Google a peut-être changé ses clés, on recharge une fois.
        let mut jwk = None;
        for recharger in [false, true] {
            let cles = self.cles(recharger).await.map_err(|e| {
                tracing::warn!("clés Google indisponibles : {e}");
                invalide()
            })?;
            jwk = cles.find(&kid).cloned();
            if jwk.is_some() {
                break;
            }
        }
        let cle = DecodingKey::from_jwk(&jwk.ok_or_else(invalide)?).map_err(|_| invalide())?;
        let mut v = Validation::new(Algorithm::RS256);
        v.set_issuer(&["https://accounts.google.com", "accounts.google.com"]);
        v.set_audience(&[client_id]);
        let r = decode::<Revendications>(credential, &cle, &v).map_err(|_| invalide())?.claims;
        if r.sub.is_empty() {
            return Err(invalide());
        }
        Ok(IdentiteGoogle {
            sub: r.sub,
            email: r.email.map(|e| e.to_lowercase()),
            email_verifie: r.email_verified == Some(true),
            prenom: r.given_name,
            nom: r.family_name,
        })
    }
}
