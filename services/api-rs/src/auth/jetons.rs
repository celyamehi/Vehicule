//! Jetons d'accès JWT HS256, compatibles avec ceux de NestJS (`@nestjs/jwt`) : même secret
//! (`JWT_ACCESS_SECRET`) et même contenu `{ sub, iat, exp }`. Une session ouverte avec une API
//! reste valable avec l'autre.

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, Mac};
use jsonwebtoken::{Algorithm, DecodingKey, EncodingKey, Header, Validation, decode, encode};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use uuid::Uuid;

#[derive(Serialize, Deserialize)]
struct Contenu {
    sub: String,
    iat: u64,
    exp: u64,
}

pub fn signer(secret: &str, utilisateur: Uuid, duree: Duration) -> String {
    let maintenant = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
    let contenu = Contenu {
        sub: utilisateur.to_string(),
        iat: maintenant,
        exp: maintenant + duree.as_secs(),
    };
    encode(&Header::new(Algorithm::HS256), &contenu, &EncodingKey::from_secret(secret.as_bytes()))
        .expect("signature HS256")
}

/// Identifiant de l'utilisateur si le jeton est valide et non expiré.
pub fn verifier(secret: &str, jeton: &str) -> Option<Uuid> {
    let mut v = Validation::new(Algorithm::HS256);
    v.leeway = 0;
    let c = decode::<Contenu>(jeton, &DecodingKey::from_secret(secret.as_bytes()), &v).ok()?;
    Uuid::parse_str(&c.claims.sub).ok()
}

/// Jeton de rafraîchissement : 48 octets aléatoires en base64url (comme NestJS).
pub fn jeton_aleatoire() -> String {
    let mut octets = [0u8; 48];
    rand::thread_rng().fill_bytes(&mut octets);
    URL_SAFE_NO_PAD.encode(octets)
}

pub fn sha256_hex(v: &str) -> String {
    hex::encode(Sha256::digest(v.as_bytes()))
}

/// Empreinte d'un code à usage unique, liée à son destinataire (même calcul que NestJS).
pub fn hacher_code(secret: &str, identifiant: &str, code: &str) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("clé HMAC");
    mac.update(format!("{identifiant}:{code}").as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aller_retour() {
        let id = Uuid::new_v4();
        let j = signer("secret-de-test", id, Duration::from_secs(60));
        assert_eq!(verifier("secret-de-test", &j), Some(id));
        assert_eq!(verifier("autre-secret", &j), None);
        assert_eq!(verifier("secret-de-test", "n.importe.quoi"), None);
    }

    #[test]
    fn refuse_un_jeton_expire() {
        let j = signer("secret-de-test", Uuid::new_v4(), Duration::ZERO);
        std::thread::sleep(Duration::from_millis(1100));
        assert_eq!(verifier("secret-de-test", &j), None);
    }

    /// Jeton produit par @nestjs/jwt (jsonwebtoken) avec le secret « secret-de-test » :
    /// { sub: "0b3d…", iat: 1700000000, exp: 4102444800 }.
    #[test]
    fn accepte_un_jeton_de_nestjs() {
        let id = Uuid::parse_str("0b3d2a4e-1f6c-4c1e-9a7b-2d4f6e8a0c1b").unwrap();
        let nest =
            signer_comme_nest("secret-de-test", &id.to_string(), 1_700_000_000, 4_102_444_800);
        assert_eq!(verifier("secret-de-test", &nest), Some(id));
    }

    /// Reproduit à la main le format exact de jsonwebtoken (Node) : en-tête {"alg","typ"}.
    fn signer_comme_nest(secret: &str, sub: &str, iat: u64, exp: u64) -> String {
        let entete = URL_SAFE_NO_PAD.encode(r#"{"alg":"HS256","typ":"JWT"}"#);
        let corps = URL_SAFE_NO_PAD.encode(format!(r#"{{"sub":"{sub}","iat":{iat},"exp":{exp}}}"#));
        let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
        mac.update(format!("{entete}.{corps}").as_bytes());
        let signature = URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
        format!("{entete}.{corps}.{signature}")
    }

    #[test]
    fn empreintes_identiques_a_node() {
        // createHash("sha256").update("abc").digest("hex")
        assert_eq!(
            sha256_hex("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        // createHmac("sha256", "key").update("The quick brown fox jumps over the lazy dog")
        let mut mac = Hmac::<Sha256>::new_from_slice(b"key").unwrap();
        mac.update(b"The quick brown fox jumps over the lazy dog");
        assert_eq!(
            hex::encode(mac.finalize().into_bytes()),
            "f7bc83f430538424b13298e6aa6fb143ef4d59a14946175997479dbc2d1a3cd8"
        );
        assert_eq!(hacher_code("s", "a@b.dz", "123456").len(), 64);
        assert_eq!(jeton_aleatoire().len(), 64);
    }
}
