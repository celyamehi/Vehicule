//! Schémas de validation déclaratifs : la transcription champ par champ des schémas Zod de
//! `packages/shared/src/schemas.ts`. Le résultat est un objet JSON aux valeurs normalisées
//! (texte nettoyé, téléphone en E.164, valeurs par défaut appliquées comme Zod 4), prêt pour
//! `table::inserer` / `table::modifier`.

use regex::Regex;
use serde_json::{Map, Value, json};
use std::sync::LazyLock;

use crate::erreurs::ErreurApi;
use crate::validation::{
    Champs, date_calendaire, instant_iso, normaliser_email, normaliser_telephone, valider_avec,
};

/// Type d'un champ.
#[derive(Clone)]
pub enum T {
    /// Texte : longueur min/max, nettoyé (`trim`), en majuscules, chaîne vide → null,
    /// motif (expression, message).
    Texte {
        min: usize,
        max: usize,
        net: bool,
        majuscules: bool,
        vide_nul: bool,
        motif: Option<(&'static LazyLock<Regex>, &'static str)>,
    },
    Entier(i64, i64),
    Nombre(f64, f64),
    /// Montant en DZD : entier ≥ 0 (> 0 si strict).
    Montant(bool),
    Booleen,
    Date,
    Instant,
    Uuid,
    Telephone,
    Email,
    Choix(&'static [&'static str]),
    Tableau(Box<T>, usize),
    Objet(Vec<C>),
    /// Objet aux clés permises (`z.partialRecord`).
    Dictionnaire(&'static [&'static str], Box<T>),
    /// N'importe quelle valeur JSON.
    Libre,
    /// Validation sur mesure : (champs du parent, nom du champ) → valeur.
    Perso(fn(&mut Champs, &str) -> Option<Value>),
}

#[derive(Clone)]
pub enum Mode {
    Requis,
    Optionnel,
    /// `.optional().nullable()`.
    Nullable,
    Defaut(Value),
}

/// Champ d'un schéma.
#[derive(Clone)]
pub struct C {
    pub nom: &'static str,
    pub t: T,
    pub mode: Mode,
}

pub fn c(nom: &'static str, t: T) -> C {
    C { nom, t, mode: Mode::Requis }
}

impl C {
    pub fn opt(mut self) -> C {
        self.mode = Mode::Optionnel;
        self
    }
    pub fn nul(mut self) -> C {
        self.mode = Mode::Nullable;
        self
    }
    pub fn defaut(mut self, v: Value) -> C {
        self.mode = Mode::Defaut(v);
        self
    }
}

/// Texte nettoyé (`z.string().trim().min().max()`).
pub fn texte(min: usize, max: usize) -> T {
    T::Texte { min, max, net: true, majuscules: false, vide_nul: false, motif: None }
}

/// Texte brut (`z.string().min().max()`, sans `trim`).
pub fn brut(min: usize, max: usize) -> T {
    T::Texte { min, max, net: false, majuscules: false, vide_nul: false, motif: None }
}

/// Texte facultatif dont la chaîne vide devient null (`texteFacultatif` de shared).
pub fn texte_ou_nul(max: usize) -> T {
    T::Texte { min: 0, max, net: true, majuscules: false, vide_nul: true, motif: None }
}

pub fn tableau(t: T, max: usize) -> T {
    T::Tableau(Box::new(t), max)
}

/// Schéma de modification (`.partial()`) : tout devient facultatif et seuls les champs envoyés
/// changent. Zod 4 appliquait aussi les valeurs par défaut, ce qui remettait à zéro des champs
/// non envoyés (rôle d'un membre, options d'un véhicule…) : corrigé ici (décision D48).
pub fn partiel(champs: &[C]) -> Vec<C> {
    champs
        .iter()
        .cloned()
        .map(|mut ch| {
            ch.mode = match ch.mode {
                Mode::Requis | Mode::Defaut(_) => Mode::Optionnel,
                m => m,
            };
            ch
        })
        .collect()
}

/// Valide un objet JSON avec un schéma.
pub fn valider(valeur: Value, champs: &[C]) -> Result<Map<String, Value>, ErreurApi> {
    valider_avec(valeur, |c| objet(c, champs))
}

/// Valide les champs de l'objet courant.
pub fn objet(c: &mut Champs, champs: &[C]) -> Option<Map<String, Value>> {
    let mut sortie = Map::new();
    let mut ok = true;
    for ch in champs {
        match champ(c, ch) {
            Some(Some(v)) => {
                sortie.insert(ch.nom.to_string(), v);
            }
            Some(None) => {}
            None => ok = false,
        }
    }
    ok.then_some(sortie)
}

/// `Some(None)` : champ absent et sans défaut (omis du résultat).
fn champ(c: &mut Champs, ch: &C) -> Option<Option<Value>> {
    match (c.valeur(ch.nom).cloned(), &ch.mode) {
        (None, Mode::Requis) => {
            c.erreur(
                ch.nom,
                &format!("Invalid input: expected {}, received undefined", nom_type(&ch.t)),
            );
            None
        }
        (None, Mode::Optionnel | Mode::Nullable) => Some(None),
        (None, Mode::Defaut(v)) => Some(Some(v.clone())),
        (Some(Value::Null), Mode::Nullable) => Some(Some(Value::Null)),
        (Some(Value::Null), Mode::Defaut(d)) if d.is_null() => Some(Some(Value::Null)),
        (Some(v), _) => valeur(c, ch.nom, v, &ch.t).map(Some),
    }
}

fn nom_type(t: &T) -> &'static str {
    match t {
        T::Texte { .. }
        | T::Date
        | T::Instant
        | T::Uuid
        | T::Telephone
        | T::Email
        | T::Choix(_) => "string",
        T::Entier(..) | T::Nombre(..) | T::Montant(_) => "number",
        T::Booleen => "boolean",
        T::Tableau(..) => "array",
        T::Objet(_) | T::Dictionnaire(..) => "object",
        T::Libre | T::Perso(_) => "value",
    }
}

fn attendu(c: &mut Champs, nom: &str, t: &T) -> Option<Value> {
    c.erreur(nom, &format!("Invalid input: expected {}", nom_type(t)));
    None
}

/// Valide la valeur présente `v` du champ `nom`.
fn valeur(c: &mut Champs, nom: &str, v: Value, t: &T) -> Option<Value> {
    match t {
        T::Texte { min, max, net, majuscules, vide_nul, motif } => {
            let Value::String(s) = v else { return attendu(c, nom, t) };
            let mut s = if *net { s.trim().to_string() } else { s };
            if *majuscules {
                s = s.to_uppercase();
            }
            if let Some((re, message)) = motif
                && !re.is_match(&s)
            {
                c.erreur(nom, message);
                return None;
            }
            if *vide_nul && s.is_empty() {
                return Some(Value::Null);
            }
            c.longueur(nom, s, *min, *max).map(Value::String)
        }
        T::Entier(min, max) => {
            let Some(n) = v.as_f64() else { return attendu(c, nom, t) };
            if n.fract() != 0.0 {
                c.erreur(nom, "Invalid input: expected int, received number");
                None
            } else if n < *min as f64 {
                c.erreur(nom, &format!("Too small: expected number to be >={min}"));
                None
            } else if n > *max as f64 {
                c.erreur(nom, &format!("Too big: expected number to be <={max}"));
                None
            } else {
                Some(json!(n as i64))
            }
        }
        T::Nombre(min, max) => {
            let Some(n) = v.as_f64() else { return attendu(c, nom, t) };
            if n < *min {
                c.erreur(nom, &format!("Too small: expected number to be >={min}"));
                None
            } else if n > *max {
                c.erreur(nom, &format!("Too big: expected number to be <={max}"));
                None
            } else {
                Some(v)
            }
        }
        T::Montant(strict) => {
            let Some(n) = v.as_f64() else { return attendu(c, nom, t) };
            if n.fract() != 0.0 || n.abs() > 9e15 {
                c.erreur(nom, "validation.entier");
                None
            } else if n < 0.0 || (*strict && n == 0.0) {
                c.erreur(nom, "validation.positif");
                None
            } else {
                Some(json!(n as i64))
            }
        }
        T::Booleen => match v {
            Value::Bool(_) => Some(v),
            _ => attendu(c, nom, t),
        },
        T::Date => {
            let Value::String(s) = v else { return attendu(c, nom, t) };
            c.controler(nom, s, date_calendaire, "validation.date").map(|d| json!(d))
        }
        T::Instant => {
            let Value::String(s) = v else { return attendu(c, nom, t) };
            c.controler(nom, s, instant_iso, "validation.date").map(|d| json!(crate::etat::iso(&d)))
        }
        T::Uuid => {
            let Value::String(s) = v else { return attendu(c, nom, t) };
            c.controler(nom, s, |s| uuid::Uuid::try_parse(s).ok(), "validation.identifiant")
                .map(|u| json!(u))
        }
        T::Telephone => {
            let Value::String(s) = v else { return attendu(c, nom, t) };
            c.controler(nom, s, normaliser_telephone, "validation.telephone").map(Value::String)
        }
        T::Email => {
            let Value::String(s) = v else { return attendu(c, nom, t) };
            c.controler(nom, s, normaliser_email, "validation.email").map(Value::String)
        }
        T::Choix(permis) => {
            let Value::String(s) = v else { return attendu(c, nom, t) };
            c.verifier_choix(nom, s, permis).map(Value::String)
        }
        T::Tableau(element, max) => {
            let Value::Array(liste) = v else { return attendu(c, nom, t) };
            if liste.len() > *max {
                c.erreur(nom, &format!("Too big: expected array to have <={max} items"));
                return None;
            }
            let mut sortie = Vec::new();
            let mut ok = true;
            for (i, e) in liste.into_iter().enumerate() {
                let cle = i.to_string();
                match sous_valeur(c, nom, &cle, e, element) {
                    Some(v) => sortie.push(v),
                    None => ok = false,
                }
            }
            ok.then_some(Value::Array(sortie))
        }
        T::Dictionnaire(cles, element) => {
            let Value::Object(o) = v else { return attendu(c, nom, t) };
            let mut sortie = Map::new();
            let mut ok = true;
            for (k, e) in o {
                if !cles.contains(&k.as_str()) {
                    c.erreur(&format!("{nom}.{k}"), "Invalid key in record");
                    ok = false;
                    continue;
                }
                match sous_valeur(c, nom, &k, e, element) {
                    Some(v) => {
                        sortie.insert(k, v);
                    }
                    None => ok = false,
                }
            }
            ok.then_some(Value::Object(sortie))
        }
        T::Objet(champs) => {
            let mut sous = Champs::avec_prefixe(v, format!("{}.", chemin(c, nom)));
            let r = if sous.erreurs.is_empty() { objet(&mut sous, champs) } else { None };
            let ok = sous.erreurs.is_empty();
            c.erreurs.append(&mut sous.erreurs);
            if ok { r.map(Value::Object) } else { None }
        }
        T::Libre => Some(v),
        T::Perso(f) => f(c, nom),
    }
}

/// Chemin complet d'un champ (avec le préfixe du sous-objet courant).
fn chemin(c: &Champs, nom: &str) -> String {
    format!("{}{nom}", c.prefixe())
}

/// Valide un élément de tableau ou de dictionnaire sous le chemin `nom.cle`.
fn sous_valeur(c: &mut Champs, nom: &str, cle: &str, e: Value, t: &T) -> Option<Value> {
    let mut objet = Map::new();
    objet.insert(cle.to_string(), e.clone());
    let mut sous = Champs::avec_prefixe(Value::Object(objet), format!("{}.", chemin(c, nom)));
    let r = valeur(&mut sous, cle, e, t);
    c.erreurs.append(&mut sous.erreurs);
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    static NIF: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\d{15,20}$").unwrap());

    fn schema() -> Vec<C> {
        vec![
            c("nom", texte(2, 10)),
            c(
                "nif",
                T::Texte {
                    min: 0,
                    max: 20,
                    net: true,
                    majuscules: false,
                    vide_nul: false,
                    motif: Some((&NIF, "validation.nif")),
                },
            ),
            c("age", T::Entier(18, 99)).opt(),
            c("tel", T::Telephone).nul(),
            c("actif", T::Booleen).defaut(json!(true)),
            c("tags", tableau(T::Choix(&["a", "b"]), 2)).defaut(json!([])),
            c("sous", T::Objet(vec![c("x", T::Montant(true))])).opt(),
        ]
    }

    #[test]
    fn valeurs_normalisees_et_defauts() {
        let v = valider(
            json!({ "nom": "  Yemma ", "nif": "123456789012345", "tel": "0550 12 34 56" }),
            &schema(),
        )
        .unwrap();
        assert_eq!(
            Value::Object(v),
            json!({ "nom": "Yemma", "nif": "123456789012345", "tel": "+213550123456",
                    "actif": true, "tags": [] })
        );
    }

    #[test]
    fn erreurs_avec_chemins() {
        let e = valider(
            json!({ "nom": "Y", "nif": "12", "age": 12.5, "tags": ["a", "z"], "sous": { "x": 0 } }),
            &schema(),
        )
        .unwrap_err();
        let champs: Vec<String> = e
            .details
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .map(|d| d["champ"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(champs, ["nom", "nif", "age", "tags.1", "sous.x"]);
    }

    #[test]
    fn schema_partiel() {
        let v = valider(json!({ "age": 30 }), &partiel(&schema())).unwrap();
        assert_eq!(Value::Object(v), json!({ "age": 30 }));
    }
}
