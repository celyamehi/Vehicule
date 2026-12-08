//! Validation des corps de requête : équivalent des schémas Zod de `@lvb/shared`.
//!
//! Une erreur de validation renvoie `REQUETE_INVALIDE` avec `details: [{ champ, message }]`.
//! Les messages qui commencent par `validation.` sont des clés que les interfaces traduisent.

use axum::{
    body::Bytes,
    extract::{FromRequest, Request},
};
use regex::Regex;
use serde_json::{Map, Value, json};
use std::sync::LazyLock;

use crate::erreurs::{Code, ErreurApi};

/// Une erreur sur un champ.
#[derive(Debug, Clone, PartialEq)]
pub struct Detail {
    pub champ: String,
    pub message: String,
}

/// Un type construit et validé depuis le JSON reçu.
pub trait Valider: Sized {
    fn valider(c: &mut Champs) -> Option<Self>;
}

/// Lecture des champs d'un objet JSON, qui accumule les erreurs.
pub struct Champs {
    objet: Map<String, Value>,
    pub erreurs: Vec<Detail>,
}

impl Champs {
    pub fn new(valeur: Value) -> Self {
        match valeur {
            Value::Object(objet) => Champs { objet, erreurs: Vec::new() },
            _ => Champs {
                objet: Map::new(),
                erreurs: vec![Detail {
                    champ: String::new(),
                    message: "Invalid input: expected object".into(),
                }],
            },
        }
    }

    pub fn erreur(&mut self, champ: &str, message: &str) {
        self.erreurs.push(Detail { champ: champ.into(), message: message.into() });
    }

    fn texte_brut(&mut self, champ: &str, requis: bool) -> Option<String> {
        match self.objet.get(champ) {
            Some(Value::String(s)) => Some(s.clone()),
            None | Some(Value::Null) if !requis => None,
            None => {
                self.erreur(champ, "Invalid input: expected string, received undefined");
                None
            }
            Some(_) => {
                self.erreur(champ, "Invalid input: expected string");
                None
            }
        }
    }

    /// Texte obligatoire, avec longueur minimale et maximale (en caractères).
    pub fn texte(&mut self, champ: &str, min: usize, max: usize) -> Option<String> {
        let v = self.texte_brut(champ, true)?;
        self.longueur(champ, v, min, max)
    }

    /// Texte facultatif (absent ou null).
    pub fn texte_optionnel(&mut self, champ: &str, max: usize) -> Option<Option<String>> {
        match self.texte_brut(champ, false) {
            None if self.objet.get(champ).is_some_and(|v| !v.is_null()) => None,
            None => Some(None),
            Some(v) => self.longueur(champ, v, 0, max).map(Some),
        }
    }

    fn longueur(&mut self, champ: &str, v: String, min: usize, max: usize) -> Option<String> {
        let n = v.chars().count();
        if n < min {
            self.erreur(champ, &format!("Too small: expected string to have >={min} characters"));
            None
        } else if n > max {
            self.erreur(champ, &format!("Too big: expected string to have <={max} characters"));
            None
        } else {
            Some(v)
        }
    }

    /// Numéro de téléphone normalisé en E.164 (schéma `telephone`).
    pub fn telephone(&mut self, champ: &str) -> Option<String> {
        let v = self.texte_brut(champ, true)?;
        let r = normaliser_telephone(&v);
        if r.is_none() {
            self.erreur(champ, "validation.telephone");
        }
        r
    }

    /// Adresse e-mail en minuscules (schéma `email`).
    pub fn email(&mut self, champ: &str) -> Option<String> {
        let v = self.texte_brut(champ, true)?;
        let r = normaliser_email(&v);
        if r.is_none() {
            self.erreur(champ, "validation.email");
        }
        r
    }

    /// Code à 6 chiffres.
    pub fn code_otp(&mut self, champ: &str) -> Option<String> {
        let v = self.texte_brut(champ, true)?;
        if v.len() == 6 && v.bytes().all(|b| b.is_ascii_digit()) {
            Some(v)
        } else {
            self.erreur(champ, "validation.code_otp");
            None
        }
    }
}

static TELEPHONE_E164: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\+[1-9]\d{7,14}$").unwrap());
static MOBILE_DZ: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^0[5-7]\d{8}$").unwrap());
static FIXE_DZ: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^0[1-4,9]\d{7}$").unwrap());
// Même expression que z.email() (Zod 4), sans les assertions que la bibliothèque regex
// n'accepte pas : elles sont vérifiées à part.
static EMAIL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[A-Za-z0-9_'+\-\.]*[A-Za-z0-9_+-]@([A-Za-z0-9][A-Za-z0-9\-]*\.)+[A-Za-z]{2,}$")
        .unwrap()
});

/// « 0550 12 34 56 », « 00213550123456 » ou « +213 550 123 456 » → « +213550123456 ».
pub fn normaliser_telephone(v: &str) -> Option<String> {
    let v: String = v
        .trim()
        .chars()
        .filter(|c| !matches!(c, ' ' | '.' | '-' | '(' | ')') && !c.is_whitespace())
        .collect();
    let v = if MOBILE_DZ.is_match(&v) || FIXE_DZ.is_match(&v) {
        format!("+213{}", &v[1..])
    } else if let Some(reste) = v.strip_prefix("00") {
        format!("+{reste}")
    } else {
        v
    };
    TELEPHONE_E164.is_match(&v).then_some(v)
}

pub fn normaliser_email(v: &str) -> Option<String> {
    let v = v.trim().to_lowercase();
    let valide = v.len() <= 254 && !v.starts_with('.') && !v.contains("..") && EMAIL.is_match(&v);
    valide.then_some(v)
}

/// Corps JSON validé. Un corps vide vaut `{}` (comme Express).
pub struct Corps<T>(pub T);

impl<T: Valider, S: Send + Sync> FromRequest<S> for Corps<T> {
    type Rejection = ErreurApi;

    async fn from_request(req: Request, etat: &S) -> Result<Self, Self::Rejection> {
        let octets = Bytes::from_request(req, etat)
            .await
            .map_err(|_| ErreurApi::new(Code::RequeteInvalide))?;
        let valeur = if octets.iter().all(u8::is_ascii_whitespace) {
            Value::Object(Map::new())
        } else {
            serde_json::from_slice(&octets).map_err(|_| ErreurApi::new(Code::RequeteInvalide))?
        };
        valider::<T>(valeur).map(Corps)
    }
}

pub fn valider<T: Valider>(valeur: Value) -> Result<T, ErreurApi> {
    let mut c = Champs::new(valeur);
    let r = if c.erreurs.is_empty() { T::valider(&mut c) } else { None };
    match r {
        Some(v) if c.erreurs.is_empty() => Ok(v),
        _ => Err(ErreurApi::avec_details(
            Code::RequeteInvalide,
            Value::Array(
                c.erreurs
                    .into_iter()
                    .map(|d| json!({ "champ": d.champ, "message": d.message }))
                    .collect(),
            ),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn telephones() {
        assert_eq!(normaliser_telephone("0550 12 34 56").as_deref(), Some("+213550123456"));
        assert_eq!(normaliser_telephone("00213550123456").as_deref(), Some("+213550123456"));
        assert_eq!(normaliser_telephone("+213 (550) 123-456").as_deref(), Some("+213550123456"));
        assert_eq!(normaliser_telephone("034 12 34 56").as_deref(), Some("+21334123456"));
        assert_eq!(normaliser_telephone("+33612345678").as_deref(), Some("+33612345678"));
        assert_eq!(normaliser_telephone("12345"), None);
        assert_eq!(normaliser_telephone("+0123456789"), None);
    }

    #[test]
    fn emails() {
        assert_eq!(normaliser_email("  Amel@Exemple.DZ ").as_deref(), Some("amel@exemple.dz"));
        assert!(normaliser_email("a.b+c@sous.domaine.com").is_some());
        assert!(normaliser_email("pas-un-email").is_none());
        assert!(normaliser_email(".a@b.com").is_none());
        assert!(normaliser_email("a..b@b.com").is_none());
        assert!(normaliser_email("a@b").is_none());
    }

    struct Essai {
        email: String,
        code: String,
        appareil: Option<String>,
    }
    impl Valider for Essai {
        fn valider(c: &mut Champs) -> Option<Self> {
            let email = c.email("email");
            let code = c.code_otp("code");
            let appareil = c.texte_optionnel("appareil", 200);
            Some(Essai { email: email?, code: code?, appareil: appareil? })
        }
    }

    #[test]
    fn details_par_champ() {
        let e = valider::<Essai>(json!({ "email": "x", "code": "12" })).err().unwrap();
        assert_eq!(e.code, Code::RequeteInvalide);
        assert_eq!(
            e.details.unwrap(),
            json!([
                { "champ": "email", "message": "validation.email" },
                { "champ": "code", "message": "validation.code_otp" },
            ])
        );
        let ok = valider::<Essai>(json!({ "email": "A@b.dz", "code": "123456" })).ok().unwrap();
        assert_eq!((ok.email.as_str(), ok.code.as_str(), ok.appareil), ("a@b.dz", "123456", None));
        assert!(valider::<Essai>(json!([1])).is_err());
    }
}
