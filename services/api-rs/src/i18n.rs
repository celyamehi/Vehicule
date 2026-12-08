//! Traductions côté serveur. Le fichier `traductions.json` est exporté depuis `@lvb/shared`
//! (`scripts/exporter-traductions.mjs`) : une seule source de vérité pour les textes.

use serde_json::Value;
use std::sync::LazyLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Langue {
    Fr,
    Ar,
    Kab,
}

impl Langue {
    pub fn code(self) -> &'static str {
        match self {
            Langue::Fr => "fr",
            Langue::Ar => "ar",
            Langue::Kab => "kab",
        }
    }

    /// Langue d'un en-tête Accept-Language (même algorithme que `langueDepuis` de `@lvb/shared`).
    pub fn depuis_entete(valeur: Option<&str>) -> Langue {
        let Some(valeur) = valeur else { return Langue::Fr };
        for partie in valeur.to_lowercase().split(',') {
            let debut: String = partie.trim().chars().take(3).collect();
            let code = debut.split(['-', ';', '_']).next().unwrap_or("");
            match code {
                "ar" => return Langue::Ar,
                "kab" | "ber" | "tzm" => return Langue::Kab,
                "fr" => return Langue::Fr,
                _ => {}
            }
        }
        Langue::Fr
    }
}

static MESSAGES: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../traductions.json")).expect("traductions.json valide")
});

fn lire<'a>(langue: Langue, cle: &str) -> Option<&'a str> {
    let mut n = MESSAGES.get(langue.code())?;
    for p in cle.split('.') {
        n = n.get(p)?;
    }
    n.as_str()
}

/// Traduit une clé ; retombe sur le français puis sur la clé elle-même.
pub fn traduire(langue: Langue, cle: &str, valeurs: &[(&str, &str)]) -> String {
    let modele = lire(langue, cle).or_else(|| lire(Langue::Fr, cle)).unwrap_or(cle);
    formater(modele, valeurs, langue)
}

/// Fin d'un bloc `{ … }` en tenant compte des accolades imbriquées.
fn fin_bloc(s: &[char], debut: usize) -> Option<usize> {
    let mut profondeur = 0;
    for (i, c) in s.iter().enumerate().skip(debut) {
        match c {
            '{' => profondeur += 1,
            '}' => {
                profondeur -= 1;
                if profondeur == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

/// Catégorie de pluriel CLDR (comme `Intl.PluralRules`), pour les nombres entiers.
fn categorie_pluriel(langue: Langue, n: i64) -> &'static str {
    match langue {
        Langue::Fr | Langue::Kab => {
            if n == 0 || n == 1 {
                "one"
            } else if n != 0 && n % 1_000_000 == 0 {
                "many"
            } else {
                "other"
            }
        }
        Langue::Ar => match (n, n % 100) {
            (0, _) => "zero",
            (1, _) => "one",
            (2, _) => "two",
            (_, 3..=10) => "few",
            (_, 11..=99) => "many",
            _ => "other",
        },
    }
}

/// Formatage ICU minimal, identique à `formaterMessage` de `@lvb/shared` :
/// `{nom}` et `{n, plural, one {…} other {…}}` avec `#`.
pub fn formater(modele: &str, valeurs: &[(&str, &str)], langue: Langue) -> String {
    let s: Vec<char> = modele.chars().collect();
    let mut sortie = String::new();
    let mut i = 0;
    while i < s.len() {
        if s[i] != '{' {
            sortie.push(s[i]);
            i += 1;
            continue;
        }
        let Some(fin) = fin_bloc(&s, i) else {
            sortie.extend(&s[i..]);
            break;
        };
        let contenu: String = s[i + 1..fin].iter().collect();
        let mut morceaux = contenu.splitn(3, ',');
        let nom = morceaux.next().unwrap_or("").trim();
        let genre = morceaux.next().map(str::trim);
        if genre == Some("plural") {
            let n: i64 = valeurs
                .iter()
                .find(|(k, _)| *k == nom)
                .and_then(|(_, v)| v.parse().ok())
                .unwrap_or(0);
            let corps: Vec<char> = morceaux.next().unwrap_or("").chars().collect();
            let mut variantes: Vec<(String, String)> = Vec::new();
            let mut j = 0;
            while j < corps.len() {
                while j < corps.len() && corps[j].is_whitespace() {
                    j += 1;
                }
                let debut_cle = j;
                while j < corps.len() && corps[j] != '{' && !corps[j].is_whitespace() {
                    j += 1;
                }
                let cle: String = corps[debut_cle..j].iter().collect();
                while j < corps.len() && corps[j].is_whitespace() {
                    j += 1;
                }
                if cle.is_empty() || j >= corps.len() || corps[j] != '{' {
                    break;
                }
                let Some(fermeture) = fin_bloc(&corps, j) else { break };
                variantes.push((cle, corps[j + 1..fermeture].iter().collect()));
                j = fermeture + 1;
            }
            let chercher = |k: &str| variantes.iter().find(|(c, _)| c == k).map(|(_, v)| v);
            let exacte = format!("={n}");
            let choisie = chercher(&exacte)
                .or_else(|| chercher(categorie_pluriel(langue, n)))
                .or_else(|| chercher("other"))
                .cloned()
                .unwrap_or_default();
            sortie.push_str(&formater(&choisie.replace('#', &n.to_string()), valeurs, langue));
        } else {
            match valeurs.iter().find(|(k, _)| *k == contenu.trim()) {
                Some((_, v)) => sortie.push_str(v),
                None => {
                    sortie.push('{');
                    sortie.push_str(&contenu);
                    sortie.push('}');
                }
            }
        }
        i = fin + 1;
    }
    sortie
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn langue_depuis_l_entete() {
        assert_eq!(Langue::depuis_entete(None), Langue::Fr);
        assert_eq!(Langue::depuis_entete(Some("ar-DZ,fr;q=0.8")), Langue::Ar);
        assert_eq!(Langue::depuis_entete(Some("en-US, kab")), Langue::Kab);
        assert_eq!(Langue::depuis_entete(Some("ber")), Langue::Kab);
        assert_eq!(Langue::depuis_entete(Some("de")), Langue::Fr);
    }

    #[test]
    fn traduit_avec_repli_sur_le_francais_et_la_cle() {
        assert_eq!(traduire(Langue::Ar, "erreurs.OTP_INVALIDE", &[]), "الرمز غير صحيح.");
        assert_eq!(traduire(Langue::Fr, "cle.inconnue", &[]), "cle.inconnue");
        let sms = traduire(Langue::Fr, "sms.otp", &[("code", "123456")]);
        assert!(sms.contains("123456") && !sms.contains('{'), "{sms}");
    }

    #[test]
    fn pluriels() {
        let m = "{n, plural, one {# jour} other {# jours}}";
        assert_eq!(formater(m, &[("n", "1")], Langue::Fr), "1 jour");
        assert_eq!(formater(m, &[("n", "0")], Langue::Fr), "0 jour");
        assert_eq!(formater(m, &[("n", "3")], Langue::Fr), "3 jours");
        let a = "{n, plural, =0 {aucun} two {deux} few {# quelques} other {# autres}}";
        assert_eq!(formater(a, &[("n", "0")], Langue::Ar), "aucun");
        assert_eq!(formater(a, &[("n", "2")], Langue::Ar), "deux");
        assert_eq!(formater(a, &[("n", "5")], Langue::Ar), "5 quelques");
        assert_eq!(formater(a, &[("n", "100")], Langue::Ar), "100 autres");
        assert_eq!(formater("{x} et {y}", &[("x", "a")], Langue::Fr), "a et {y}");
    }
}
