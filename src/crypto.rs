//! Hashes, Adressen und quantensichere Signaturen.

use crate::conditions::{ADDRESS_VERSION, KeyId};
use fips204::ml_dsa_65;
use fips204::traits::{KeyGen, SerDes, Signer, Verifier};
use fips205::slh_dsa_sha2_128s as slh;
use fips205::traits::{
    KeyGen as SlhKeyGen, SerDes as SlhSerDes, Signer as SlhSigner, Verifier as SlhVerifier,
};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

const SIG_CONTEXT: &[u8] = b"marbles-tx-v2";

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct Hash(pub [u8; 32]);

impl std::fmt::Display for Hash {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&hex::encode(self.0))
    }
}
impl std::fmt::Debug for Hash {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

/// SHA-256 mit Zweck-Kennung, damit Hashes verschiedener Zwecke nie kollidieren.
pub fn tagged_hash(tag: &str, parts: &[&[u8]]) -> Hash {
    let mut h = Sha256::new();
    h.update([u8::try_from(tag.len()).expect("Tag zu lang")]);
    h.update(tag.as_bytes());
    for p in parts {
        h.update(p);
    }
    Hash(h.finalize().into())
}

/// Merkle-Root. Blätter und Knoten haben eigene Tags, und ein einzelner Knoten
/// wird hochgereicht statt verdoppelt: Das schließt Bitcoins CVE-2012-2459 aus.
pub fn merkle_root(items: &[Hash]) -> Hash {
    if items.is_empty() {
        return Hash::default();
    }
    let mut level: Vec<Hash> = items
        .iter()
        .map(|h| tagged_hash("marbles/leaf", &[&h.0]))
        .collect();
    while level.len() > 1 {
        level = level
            .chunks(2)
            .map(|c| match c {
                [l, r] => tagged_hash("marbles/node", &[&l.0, &r.0]),
                _ => c[0],
            })
            .collect();
    }
    level[0]
}

/// SHA-256 ohne Zweck-Kennung, damit Geheimcodes auch auf anderen Ketten gelten.
pub fn sha256(data: &[u8]) -> Hash {
    Hash(Sha256::digest(data).into())
}

/// Eine Adresse ist die Merkle-Root ihrer Bedingungen, siehe `conditions`.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Address {
    pub version: u8,
    pub hash: [u8; 32],
}

impl Address {
    pub const LEN: usize = 33;

    pub fn to_bytes(&self) -> [u8; Self::LEN] {
        let mut b = [self.version; Self::LEN];
        b[1..].copy_from_slice(&self.hash);
        b
    }

    /// Nimmt auch unbekannte Versionen an, siehe `conditions`.
    pub fn from_bytes(b: [u8; Self::LEN]) -> Self {
        let [version, hash @ ..] = b;
        Address { version, hash }
    }

    fn checksum(&self, prefix: &str) -> [u8; 4] {
        let h = tagged_hash("marbles/address-checksum", &[prefix.as_bytes(), &self.to_bytes()]);
        [h.0[0], h.0[1], h.0[2], h.0[3]]
    }

    pub fn encode(&self, prefix: &str) -> String {
        format!("{prefix}1{}{}", hex::encode(self.to_bytes()), hex::encode(self.checksum(prefix)))
    }

    /// Prüft Netz-Präfix und Prüfsumme: Tippfehler verbrennen kein Geld. Unbekannte
    /// Versionen lehnt sie ab, dorthin gesendete Coins könnte sich jeder nehmen.
    pub fn decode(text: &str, prefix: &str) -> Option<Self> {
        let raw = hex::decode(text.strip_prefix(prefix)?.strip_prefix('1')?).ok()?;
        let address = Address::from_bytes(raw.get(..Self::LEN)?.try_into().ok()?);
        (address.version == ADDRESS_VERSION && raw[Self::LEN..] == address.checksum(prefix)).then_some(address)
    }
}

/// ML-DSA-65 (FIPS 204, Gitter): für den Alltag. Eine Stufe über der kleinsten, als Reserve,
/// falls Angriffe auf Gitter besser werden.
pub const SCHEME_ML_DSA_65: u8 = 1;
/// SLH-DSA-SHA2-128s (FIPS 205, nur Hashes): Reserve, falls Gitter gebrochen werden.
pub const SCHEME_SLH_DSA_128S: u8 = 2;

/// Länge von öffentlichem Schlüssel und Signatur, `None` für unbekannte Verfahren.
pub fn key_sizes(scheme: u8) -> Option<(usize, usize)> {
    match scheme {
        SCHEME_ML_DSA_65 => Some((ml_dsa_65::PK_LEN, ml_dsa_65::SIG_LEN)),
        SCHEME_SLH_DSA_128S => Some((slh::PK_LEN, slh::SIG_LEN)),
        _ => None,
    }
}

enum Secret {
    MlDsa(Box<ml_dsa_65::PrivateKey>),
    SlhDsa(Box<slh::PrivateKey>),
}

pub struct KeyPair {
    secret: Secret,
    pub public: Vec<u8>,
}

impl KeyPair {
    pub fn ml_dsa(seed: &[u8; 32]) -> Self {
        let (public, secret) = <ml_dsa_65::KG as KeyGen>::keygen_from_seed(seed);
        KeyPair { secret: Secret::MlDsa(Box::new(secret)), public: public.into_bytes().to_vec() }
    }

    pub fn slh_dsa(seed: &[u8; 32]) -> Self {
        let part = |n: u8| -> [u8; slh::N] {
            let h = Zeroizing::new(tagged_hash("marbles/slh-dsa-seed", &[seed, &[n]]).0);
            h[..slh::N].try_into().expect("16 Bytes")
        };
        let (a, b, c) = (Zeroizing::new(part(0)), Zeroizing::new(part(1)), part(2));
        let (public, secret) = <slh::KG as SlhKeyGen>::keygen_from_seed(&a, &b, &c);
        KeyPair { secret: Secret::SlhDsa(Box::new(secret)), public: SlhSerDes::into_bytes(public).to_vec() }
    }

    pub fn id(&self) -> KeyId {
        let scheme = match self.secret {
            Secret::MlDsa(_) => SCHEME_ML_DSA_65,
            Secret::SlhDsa(_) => SCHEME_SLH_DSA_128S,
        };
        KeyId::of(scheme, &self.public)
    }

    pub fn sign(&self, msg: &Hash) -> Result<Vec<u8>, &'static str> {
        match &self.secret {
            Secret::MlDsa(key) => key.try_sign(&msg.0, SIG_CONTEXT).map(|s| s.to_vec()),
            Secret::SlhDsa(key) => SlhSigner::try_sign(&**key, &msg.0, SIG_CONTEXT, true).map(|s| s.to_vec()),
        }
    }
}

/// Falsche Längen und unbekannte Verfahren sind ungültig.
pub fn verify(scheme: u8, public: &[u8], msg: &Hash, sig: &[u8]) -> bool {
    let checked = || match scheme {
        SCHEME_ML_DSA_65 => {
            let key = ml_dsa_65::PublicKey::try_from_bytes(public.try_into().ok()?).ok()?;
            Some(key.verify(&msg.0, sig.try_into().ok()?, SIG_CONTEXT))
        }
        SCHEME_SLH_DSA_128S => {
            let key = <slh::PublicKey as SlhSerDes>::try_from_bytes(public.try_into().ok()?).ok()?;
            Some(SlhVerifier::verify(&key, &msg.0, sig.try_into().ok()?, SIG_CONTEXT))
        }
        _ => None,
    };
    checked().unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sign_and_verify() {
        for (scheme, make) in [
            (SCHEME_ML_DSA_65, KeyPair::ml_dsa as fn(&[u8; 32]) -> KeyPair),
            (SCHEME_SLH_DSA_128S, KeyPair::slh_dsa),
        ] {
            let (a, b, msg) = (make(&[1; 32]), make(&[2; 32]), Hash([7; 32]));
            assert_eq!(a.public, make(&[1; 32]).public, "gleiche Wörter, gleicher Schlüssel");
            let mut sig = a.sign(&msg).unwrap();
            assert_eq!(key_sizes(scheme), Some((a.public.len(), sig.len())));
            assert!(verify(scheme, &a.public, &msg, &sig));
            assert!(!verify(scheme, &b.public, &msg, &sig));
            assert!(!verify(scheme, &a.public, &Hash([8; 32]), &sig));
            assert!(!verify(3 - scheme, &a.public, &msg, &sig));
            assert!(!verify(scheme, &a.public, &msg, &sig[1..]));
            sig[100] ^= 1;
            assert!(!verify(scheme, &a.public, &msg, &sig));
        }
    }

    #[test]
    fn address_detects_typos_and_wrong_network() {
        let a = Address { version: ADDRESS_VERSION, hash: [0xa5; 32] };
        let text = a.encode("tmarble");
        assert_eq!(Address::decode(&text, "tmarble"), Some(a));
        assert_eq!(Address::decode(&text, "rmarble"), None);
        assert_eq!(Address::decode("tmarbles1", "tmarble"), None);
        let future = Address { version: 2, ..a };
        assert_eq!(Address::decode(&future.encode("tmarble"), "tmarble"), None);
        for i in 7..text.len() {
            let mut t = text.clone().into_bytes();
            t[i] = if t[i] == b'0' { b'1' } else { b'0' };
            assert_eq!(Address::decode(std::str::from_utf8(&t).unwrap(), "tmarble"), None);
        }
    }

    #[test]
    fn merkle_has_no_duplicate_leaf_ambiguity() {
        let h: Vec<Hash> = (0..3).map(|i| Hash([i; 32])).collect();
        assert_ne!(merkle_root(&h), merkle_root(&[h[0], h[1], h[2], h[2]]));
    }
}
