//! État partagé par toutes les routes, et petits extracteurs communs.

use axum::{
    extract::{ConnectInfo, FromRequestParts},
    http::request::Parts,
};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::Serializer;
use sqlx::PgPool;
use std::{convert::Infallible, net::SocketAddr, sync::Arc};

use crate::auth::{
    fournisseurs::{FournisseurEmail, FournisseurSms},
    google::VerificateurGoogle,
};
use crate::config::Config;
use crate::i18n::Langue;
use crate::stockage::Stockage;

#[derive(Clone)]
pub struct Etat {
    pub db: PgPool,
    pub config: Arc<Config>,
    pub sms: Arc<dyn FournisseurSms>,
    pub email: Arc<dyn FournisseurEmail>,
    pub google: Arc<dyn VerificateurGoogle>,
    pub stockage: Arc<dyn Stockage>,
    pub diffusion: crate::temps_reel::Diffusion,
}

/// Langue de la requête (en-tête Accept-Language).
pub struct LangueRequete(pub Langue);

impl<S: Send + Sync> FromRequestParts<S> for LangueRequete {
    type Rejection = Infallible;

    async fn from_request_parts(p: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        Ok(LangueRequete(Langue::depuis_entete(
            p.headers.get("accept-language").and_then(|v| v.to_str().ok()),
        )))
    }
}

/// Adresse IP du visiteur. Derrière `TRUST_PROXY` proxys, elle est lue dans X-Forwarded-For
/// exactement comme Express (`trust proxy` = nombre de sauts).
pub struct AdresseIp(pub Option<String>);

impl FromRequestParts<Etat> for AdresseIp {
    type Rejection = Infallible;

    async fn from_request_parts(p: &mut Parts, etat: &Etat) -> Result<Self, Self::Rejection> {
        let socket = p.extensions.get::<ConnectInfo<SocketAddr>>().map(|c| c.0.ip().to_string());
        let transmis: Vec<String> = p
            .headers
            .get_all("x-forwarded-for")
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|v| v.split(','))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        Ok(AdresseIp(ip_du_client(socket, &transmis, etat.config.trust_proxy)))
    }
}

/// Adresses de la plus proche (le socket) à la plus lointaine ; on fait confiance aux
/// `confiance` premiers sauts.
pub fn ip_du_client(
    socket: Option<String>,
    transmis: &[String],
    confiance: usize,
) -> Option<String> {
    let socket = socket?;
    let mut chaine = vec![socket];
    chaine.extend(transmis.iter().rev().cloned());
    let i = confiance.min(chaine.len() - 1);
    Some(chaine.swap_remove(i))
}

/// Dates au format JSON de JavaScript (`toISOString`) : 2026-12-08T09:30:00.000Z.
pub fn iso(d: &DateTime<Utc>) -> String {
    d.to_rfc3339_opts(SecondsFormat::Millis, true)
}

pub fn serialiser_date<S: Serializer>(d: &DateTime<Utc>, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(&iso(d))
}

pub fn serialiser_date_opt<S: Serializer>(
    d: &Option<DateTime<Utc>>,
    s: S,
) -> Result<S::Ok, S::Error> {
    match d {
        Some(d) => s.serialize_str(&iso(d)),
        None => s.serialize_none(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ip_comme_express() {
        let s = Some("10.0.0.1".to_string());
        let xff = vec!["203.0.113.5".to_string(), "172.16.0.9".to_string()];
        assert_eq!(ip_du_client(s.clone(), &xff, 0).as_deref(), Some("10.0.0.1"));
        assert_eq!(ip_du_client(s.clone(), &xff, 1).as_deref(), Some("172.16.0.9"));
        assert_eq!(ip_du_client(s.clone(), &xff, 2).as_deref(), Some("203.0.113.5"));
        assert_eq!(ip_du_client(s.clone(), &xff, 9).as_deref(), Some("203.0.113.5"));
        assert_eq!(ip_du_client(s, &[], 1).as_deref(), Some("10.0.0.1"));
        assert_eq!(ip_du_client(None, &xff, 1), None);
    }

    #[test]
    fn dates_comme_javascript() {
        let d = DateTime::parse_from_rfc3339("2026-12-08T10:30:00+01:00").unwrap().to_utc();
        assert_eq!(iso(&d), "2026-12-08T09:30:00.000Z");
    }
}

/// Ligne SQL (`to_jsonb(t)`) au format de Drizzle : clés de premier niveau en camelCase et
/// instants en ISO UTC avec millisecondes (`Date.toISOString`). Les colonnes jsonb gardent
/// leur contenu tel quel.
pub fn ligne_json(v: serde_json::Value) -> serde_json::Value {
    use serde_json::Value;
    let Value::Object(objet) = v else { return v };
    Value::Object(
        objet
            .into_iter()
            .map(|(cle, valeur)| {
                let valeur = match &valeur {
                    Value::String(s) if s.len() > 19 && s.as_bytes()[10] == b'T' => {
                        crate::validation::instant_iso(s)
                            .map_or(valeur.clone(), |d| Value::String(iso(&d)))
                    }
                    _ => valeur,
                };
                (camel_case(&cle), valeur)
            })
            .collect(),
    )
}

fn camel_case(cle: &str) -> String {
    let mut sortie = String::with_capacity(cle.len());
    let mut majuscule = false;
    for c in cle.chars() {
        if c == '_' {
            majuscule = true;
        } else if majuscule {
            sortie.extend(c.to_uppercase());
            majuscule = false;
        } else {
            sortie.push(c);
        }
    }
    sortie
}

#[cfg(test)]
mod tests_lignes {
    use super::*;
    use serde_json::json;

    #[test]
    fn ligne_comme_drizzle() {
        let v = ligne_json(json!({
            "prix_total": 15000,
            "debut": "2026-07-01T10:00:00+01:00",
            "confirmee_le": "2026-07-01T10:00:00.123456+01:00",
            "detail_prix": { "prix_jour_applique": 1 },
            "motif_refus": "Le 2026-07-01T10:00 était complet",
            "expire_le": null,
        }));
        assert_eq!(
            v,
            json!({
                "prixTotal": 15000,
                "debut": "2026-07-01T09:00:00.000Z",
                "confirmeeLe": "2026-07-01T09:00:00.123Z",
                "detailPrix": { "prix_jour_applique": 1 },
                "motifRefus": "Le 2026-07-01T10:00 était complet",
                "expireLe": null,
            })
        );
    }
}
