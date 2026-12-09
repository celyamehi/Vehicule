//! Validation des corps de requête : équivalent des schémas Zod de `@lvb/shared`.
//!
//! Une erreur de validation renvoie `REQUETE_INVALIDE` avec `details: [{ champ, message }]`.
//! Les messages qui commencent par `validation.` sont des clés que les interfaces traduisent.

use axum::{
    body::Bytes,
    extract::{FromRequest, Request},
};
use chrono::NaiveDate;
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
    /// Chemin du sous-objet (ex. « fichiers. »), pour nommer les champs en erreur.
    prefixe: String,
    pub erreurs: Vec<Detail>,
}

/// Valeur d'un champ facultatif qui accepte aussi `null` (`.optional().nullable()` de Zod).
#[derive(Clone, Debug, PartialEq)]
pub enum Maj<T> {
    /// Champ absent : ne rien changer.
    Absent,
    /// `null` : effacer la valeur.
    Nul,
    Valeur(T),
}

impl<T> Maj<T> {
    /// Valeur à enregistrer quand le champ est présent (`Some(None)` pour `null`).
    pub fn present(self) -> Option<Option<T>> {
        match self {
            Maj::Absent => None,
            Maj::Nul => Some(None),
            Maj::Valeur(v) => Some(Some(v)),
        }
    }
}

const ATTENDU_TEXTE: &str = "Invalid input: expected string, received undefined";

impl Champs {
    pub fn new(valeur: Value) -> Self {
        Self::avec_prefixe(valeur, String::new())
    }

    fn avec_prefixe(valeur: Value, prefixe: String) -> Self {
        match valeur {
            Value::Object(objet) => Champs { objet, prefixe, erreurs: Vec::new() },
            _ => {
                let champ = prefixe.trim_end_matches('.').to_string();
                Champs {
                    objet: Map::new(),
                    prefixe,
                    erreurs: vec![Detail {
                        champ,
                        message: "Invalid input: expected object".into(),
                    }],
                }
            }
        }
    }

    pub fn erreur(&mut self, champ: &str, message: &str) {
        self.erreurs
            .push(Detail { champ: format!("{}{champ}", self.prefixe), message: message.into() });
    }

    fn valeur(&self, champ: &str) -> Option<&Value> {
        self.objet.get(champ)
    }

    /// Texte d'un champ : `Absent` si absent, `Nul` si null, erreur si autre chose qu'un texte.
    fn lire_texte(&mut self, champ: &str) -> Option<Maj<String>> {
        match self.valeur(champ) {
            None => Some(Maj::Absent),
            Some(Value::Null) => Some(Maj::Nul),
            Some(Value::String(s)) => Some(Maj::Valeur(s.clone())),
            Some(_) => {
                self.erreur(champ, "Invalid input: expected string");
                None
            }
        }
    }

    /// Texte obligatoire (null refusé).
    fn texte_requis(&mut self, champ: &str) -> Option<String> {
        match self.lire_texte(champ)? {
            Maj::Valeur(v) => Some(v),
            _ => {
                self.erreur(champ, ATTENDU_TEXTE);
                None
            }
        }
    }

    /// Texte facultatif (`.optional()` : null refusé).
    fn texte_facultatif(&mut self, champ: &str) -> Option<Option<String>> {
        match self.lire_texte(champ)? {
            Maj::Absent => Some(None),
            Maj::Valeur(v) => Some(Some(v)),
            Maj::Nul => {
                self.erreur(champ, "Invalid input: expected string, received null");
                None
            }
        }
    }

    /// Texte obligatoire, avec longueur minimale et maximale (en caractères).
    pub fn texte(&mut self, champ: &str, min: usize, max: usize) -> Option<String> {
        let v = self.texte_requis(champ)?;
        self.longueur(champ, v, min, max)
    }

    /// Texte obligatoire sans espaces autour (`z.string().trim().min().max()`).
    pub fn texte_net(&mut self, champ: &str, min: usize, max: usize) -> Option<String> {
        let v = self.texte_requis(champ)?;
        self.longueur(champ, v.trim().to_string(), min, max)
    }

    /// Texte facultatif.
    pub fn texte_optionnel(&mut self, champ: &str, max: usize) -> Option<Option<String>> {
        match self.texte_facultatif(champ)? {
            None => Some(None),
            Some(v) => self.longueur(champ, v, 0, max).map(Some),
        }
    }

    /// Texte facultatif sans espaces autour.
    pub fn texte_net_optionnel(
        &mut self,
        champ: &str,
        min: usize,
        max: usize,
    ) -> Option<Option<String>> {
        match self.texte_facultatif(champ)? {
            None => Some(None),
            Some(v) => self.longueur(champ, v.trim().to_string(), min, max).map(Some),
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

    fn controler<T>(
        &mut self,
        champ: &str,
        v: String,
        f: impl Fn(&str) -> Option<T>,
        message: &str,
    ) -> Option<T> {
        let r = f(&v);
        if r.is_none() {
            self.erreur(champ, message);
        }
        r
    }

    /// Numéro de téléphone normalisé en E.164 (schéma `telephone`).
    pub fn telephone(&mut self, champ: &str) -> Option<String> {
        let v = self.texte_requis(champ)?;
        self.controler(champ, v, normaliser_telephone, "validation.telephone")
    }

    /// Téléphone facultatif, `null` pour l'effacer.
    pub fn telephone_maj(&mut self, champ: &str) -> Option<Maj<String>> {
        match self.lire_texte(champ)? {
            Maj::Valeur(v) => self
                .controler(champ, v, normaliser_telephone, "validation.telephone")
                .map(Maj::Valeur),
            autre => Some(autre),
        }
    }

    /// Adresse e-mail en minuscules (schéma `email`).
    pub fn email(&mut self, champ: &str) -> Option<String> {
        let v = self.texte_requis(champ)?;
        self.controler(champ, v, normaliser_email, "validation.email")
    }

    /// Code à 6 chiffres.
    pub fn code_otp(&mut self, champ: &str) -> Option<String> {
        let v = self.texte_requis(champ)?;
        let ok = |v: &str| {
            (v.len() == 6 && v.bytes().all(|b| b.is_ascii_digit())).then(|| v.to_string())
        };
        self.controler(champ, v, ok, "validation.code_otp")
    }

    /// Date du calendrier AAAA-MM-JJ (`z.iso.date`).
    pub fn date(&mut self, champ: &str) -> Option<NaiveDate> {
        let v = self.texte_requis(champ)?;
        self.controler(champ, v, date_calendaire, "validation.date")
    }

    /// Date facultative (`.optional()`).
    pub fn date_optionnelle(&mut self, champ: &str) -> Option<Option<NaiveDate>> {
        match self.texte_facultatif(champ)? {
            None => Some(None),
            Some(v) => self.controler(champ, v, date_calendaire, "validation.date").map(Some),
        }
    }

    /// Date facultative, `null` pour l'effacer.
    pub fn date_maj(&mut self, champ: &str) -> Option<Maj<NaiveDate>> {
        match self.lire_texte(champ)? {
            Maj::Valeur(v) => {
                self.controler(champ, v, date_calendaire, "validation.date").map(Maj::Valeur)
            }
            Maj::Absent => Some(Maj::Absent),
            Maj::Nul => Some(Maj::Nul),
        }
    }

    /// Valeur choisie dans une liste (`z.enum`).
    pub fn choix(&mut self, champ: &str, permis: &[&str]) -> Option<String> {
        let v = self.texte_requis(champ)?;
        self.verifier_choix(champ, v, permis)
    }

    pub fn choix_optionnel(&mut self, champ: &str, permis: &[&str]) -> Option<Option<String>> {
        match self.texte_facultatif(champ)? {
            None => Some(None),
            Some(v) => self.verifier_choix(champ, v, permis).map(Some),
        }
    }

    fn verifier_choix(&mut self, champ: &str, v: String, permis: &[&str]) -> Option<String> {
        if permis.contains(&v.as_str()) {
            Some(v)
        } else {
            let liste: Vec<String> = permis.iter().map(|p| format!("\"{p}\"")).collect();
            self.erreur(champ, &format!("Invalid option: expected one of {}", liste.join("|")));
            None
        }
    }

    /// `z.literal(true).optional()` : vrai si le champ vaut `true`.
    pub fn vrai_optionnel(&mut self, champ: &str) -> Option<bool> {
        match self.valeur(champ) {
            None => Some(false),
            Some(Value::Bool(true)) => Some(true),
            Some(_) => {
                self.erreur(champ, "Invalid input: expected true");
                None
            }
        }
    }

    /// Entier compris entre `min` et `max`.
    pub fn entier(&mut self, champ: &str, min: i64, max: i64) -> Option<i64> {
        let n = match self.valeur(champ) {
            Some(Value::Number(n)) => n.as_i64().or_else(|| {
                n.as_f64().filter(|f| f.fract() == 0.0 && f.abs() < 9e15).map(|f| f as i64)
            }),
            None => {
                self.erreur(champ, "Invalid input: expected number, received undefined");
                return None;
            }
            Some(_) => {
                self.erreur(champ, "Invalid input: expected number");
                return None;
            }
        };
        match n {
            None => {
                self.erreur(champ, "Invalid input: expected int, received number");
                None
            }
            Some(n) if n < min => {
                self.erreur(champ, &format!("Too small: expected number to be >={min}"));
                None
            }
            Some(n) if n > max => {
                self.erreur(champ, &format!("Too big: expected number to be <={max}"));
                None
            }
            Some(n) => Some(n),
        }
    }

    /// Sous-objet obligatoire : `f` lit ses champs, les erreurs gardent le chemin complet.
    pub fn objet<T>(&mut self, champ: &str, f: impl FnOnce(&mut Champs) -> Option<T>) -> Option<T> {
        let valeur = match self.valeur(champ) {
            None => {
                self.erreur(champ, "Invalid input: expected object, received undefined");
                return None;
            }
            Some(v) => v.clone(),
        };
        let mut sous = Champs::avec_prefixe(valeur, format!("{}{champ}.", self.prefixe));
        let r = if sous.erreurs.is_empty() { f(&mut sous) } else { None };
        let ok = sous.erreurs.is_empty();
        self.erreurs.append(&mut sous.erreurs);
        if ok { r } else { None }
    }
}

/// Date AAAA-MM-JJ existante (le 2026-02-30 est refusé).
pub fn date_calendaire(v: &str) -> Option<NaiveDate> {
    let b = v.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    NaiveDate::parse_from_str(v, "%Y-%m-%d").ok()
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
