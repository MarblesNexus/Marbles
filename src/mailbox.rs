//! Postfach einer Adresse: Damit kann ein Zahlender dem Empfänger künftig einen Geheimcode verschlossen mitschicken, ohne
//! vorher eine Rechnung zu brauchen. Das Postfach steckt in der Adresse selbst, deshalb kann niemand ein fremdes anhängen.
//!
//! - **`ek`** verschließt, der Schlüssel dazu bleibt beim Empfänger. Er ist zu lang für einen Text zum Weitergeben.
//! - **`secret`** steht nur in diesem Text, nie in der Kette. Wer ihn nicht hat, erkennt die Adresse nicht wieder.
//! - **Die Karte** zeigt später `ek` und beweist, dass er zur Adresse gehört.

use crate::conditions::{ADDRESS_VERSION, Condition, KeyId, address_beside};
use crate::crypto::{Address, Hash, SCHEME_ML_DSA_65, sha256, tagged_hash};
use chacha20poly1305::XChaCha20Poly1305;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use fips203::ml_kem_768::{CT_LEN, CipherText, DecapsKey, EK_LEN, EncapsKey, KG};
use fips203::traits::{Decaps, Encaps, KeyGen, SerDes};
use zeroize::Zeroizing;

pub const SECRET_LEN: usize = 16;
/// Wer es hat, erkennt die Adressen wieder. Deshalb steht es in keinem Protokoll und keinem Fehlerbericht.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Secret(pub [u8; SECRET_LEN]);

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("…")
    }
}

/// Bei so vielen Vermittlern darf ein Postfach liegen.
pub const MAX_HOSTS: usize = 2;
const CHECKSUM_LEN: usize = 4;

/// Alles hier kommt aus einem eigenen Zwischenschlüssel. So kann einmal ein Gerät Päckchen öffnen, das nicht an den Tresor kommt.
pub(crate) struct Mailbox {
    pub ek: EncapsKey,
    pub dk: DecapsKey,
    pub secret: Secret,
}

impl Mailbox {
    pub fn new(root: &[u8; 32], index: u32) -> Self {
        let part = |tag| Zeroizing::new(tagged_hash(tag, &[root, &index.to_le_bytes()]).0);
        let (ek, dk) = KG::keygen_from_seed(*part("marbles/box-key-d"), *part("marbles/box-key-z"));
        let secret = Secret(part("marbles/box-secret")[..SECRET_LEN].try_into().expect("16 Bytes"));
        Mailbox { ek, dk, secret }
    }

    /// Der Geheimcode aus einem Päckchen an die eigene Adresse `to`, falls er zu diesem Hash und genau diesem Betrag gehört.
    pub fn unwrap(&self, network: u32, parcel: &Parcel, to: &Address, amount: u64, hash: &Hash) -> Option<[u8; 32]> {
        let shared = self.dk.try_decaps(&CipherText::try_from_bytes(*parcel).ok()?).ok()?;
        let code = push_code(network, &Zeroizing::new(shared.into_bytes()), parcel, to, amount, &self.secret);
        (sha256(&code[..]) == *hash).then_some(*code)
    }

    /// Steht als Salz in der Alltagsbedingung.
    pub fn salt(&self) -> Hash {
        salt(&self.ek.clone().into_bytes(), &self.secret)
    }
}

/// Nummer eines Vermittlers, siehe `atlas`.
pub type Host = [u8; 32];
/// So lang ist eine Karte, wie sie beim Vermittler liegt.
pub const SEALED_CARD: usize = 24 + Card::LEN + 16;
/// Der verschlossene Teil eines Päckchens.
pub type Parcel = [u8; CT_LEN];

/// Unter dieser Nummer liegt die Karte bei diesem Vermittler. Bei jedem eine andere: Zwei Vermittler sollen daran nicht
/// erkennen, dass sie denselben Kunden haben.
pub fn number(secret: &Secret, host: &Host) -> [u8; 32] {
    number_of(&stem(secret, host))
}

/// Den zeigt, wer eine Karte ablegt, und daraus rechnet der Vermittler die Nummer selbst aus. Zur Zahl einer fremden
/// Rechnung findet niemand einen Vorläufer, also kann auch niemand sie belegen und die Rechnung damit stören.
pub fn stem(secret: &Secret, host: &Host) -> [u8; 32] {
    tagged_hash("marbles/box-stem", &[&secret.0, host]).0
}

pub fn number_of(stem: &[u8; 32]) -> [u8; 32] {
    tagged_hash("marbles/box-number", &[stem]).0
}

/// Damit zeigt der Besitzer, dass ihm eine Nummer gehört. Immer dasselbe: Auch eine alte Kopie, ein zweites Gerät und eine
/// wiederhergestellte Wallet kennen es. Nur aus dem Text zum Weitergeben ergibt es sich nicht.
pub(crate) fn owner(root: &[u8; 32], index: u32, host: &Host) -> [u8; 32] {
    tagged_hash("marbles/box-owner", &[root, &index.to_le_bytes(), host]).0
}

fn card_cipher(secret: &Secret, host: &Host) -> XChaCha20Poly1305 {
    let key = Zeroizing::new(tagged_hash("marbles/box-key", &[&secret.0, host]).0);
    XChaCha20Poly1305::new_from_slice(&key[..]).expect("32 Bytes")
}

/// Geheimcode einer Zahlung ohne Rechnung. Alles, was der Vermittler ändern könnte, steckt mit darin: Dann passt der Code
/// nicht mehr zum Hash, und niemand nimmt die Zahlung an.
fn push_code(network: u32, shared: &[u8; 32], parcel: &Parcel, to: &Address, amount: u64, secret: &Secret) -> Zeroizing<[u8; 32]> {
    let parts = [&network.to_le_bytes()[..], shared, parcel, &to.to_bytes(), &amount.to_le_bytes(), &secret.0];
    Zeroizing::new(tagged_hash("marbles/push-code", &parts).0)
}

/// Verschließt einen frischen Geheimcode für `to`. Liefert nur, was der Zahlende behalten darf: Kennte er den Code, hielte
/// seine Wallet eine zurückgewiesene Zahlung für angekommen.
pub fn wrap(network: u32, key: &EncapsKey, to: &Recipient, amount: u64) -> Option<(Hash, Box<Parcel>)> {
    let secret = to.mailbox.as_ref()?.secret;
    let (shared, parcel) = key.try_encaps().ok()?;
    let (shared, parcel) = (Zeroizing::new(shared.into_bytes()), Box::new(parcel.into_bytes()));
    let code = push_code(network, &shared, &parcel, &to.address, amount, &secret);
    Some((sha256(&code[..]), parcel))
}

/// Mit dem Geheimnis darin: Sonst könnte jemand dieselbe Adresse mit einem eigenen neu verpacken.
fn salt(ek: &[u8; EK_LEN], secret: &Secret) -> Hash {
    tagged_hash("marbles/box", &[ek, &secret.0])
}

/// Beweist, welches Postfach zu einer Adresse gehört. Von der Alltagsbedingung nennt sie nur den Fingerabdruck des einen
/// Schlüssels, der Rest steht fest. Eine Frist oder ein zweiter Schlüssel lassen sich darin gar nicht ausdrücken.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Card {
    ek: [u8; EK_LEN],
    everyday: Hash,
    /// Fingerabdruck des Ersatzwegs.
    neighbour: Hash,
}

impl Card {
    pub const LEN: usize = EK_LEN + 64;

    pub(crate) fn new(mailbox: &Mailbox, everyday: KeyId, neighbour: Hash) -> Self {
        Card { ek: mailbox.ek.clone().into_bytes(), everyday: everyday.hash, neighbour }
    }

    pub fn encode(&self) -> Vec<u8> {
        [&self.ek[..], &self.everyday.0, &self.neighbour.0].concat()
    }

    pub fn decode(data: &[u8]) -> Option<Self> {
        let (ek, rest) = data.split_first_chunk()?;
        let (everyday, neighbour) = rest.split_first_chunk()?;
        Some(Card { ek: *ek, everyday: Hash(*everyday), neighbour: Hash(neighbour.try_into().ok()?) })
    }

    /// So liegt sie bei `host`. Jedes Mal mit frischem Zufall.
    pub fn seal(&self, secret: &Secret, host: &Host) -> Option<Box<[u8; SEALED_CARD]>> {
        let mut nonce = [0; 24];
        getrandom::fill(&mut nonce).ok()?;
        let payload = Payload { msg: &self.encode(), aad: &number(secret, host) };
        let sealed = card_cipher(secret, host).encrypt(&nonce.into(), payload).ok()?;
        [&nonce[..], &sealed].concat().try_into().ok().map(Box::new)
    }

    pub fn open(sealed: &[u8; SEALED_CARD], secret: &Secret, host: &Host) -> Option<Self> {
        let (nonce, msg) = sealed.split_first_chunk::<24>()?;
        let payload = Payload { msg, aad: &number(secret, host) };
        Card::decode(&card_cipher(secret, host).decrypt(nonce.into(), payload).ok()?)
    }

    /// Womit sich für `to` etwas verschließen lässt. `None`: Die Karte gehört nicht zu diesem Text oder ist unbrauchbar.
    pub fn key_for(&self, to: &Recipient) -> Option<EncapsKey> {
        let secret = &to.mailbox.as_ref()?.secret;
        let key = KeyId { scheme: SCHEME_ML_DSA_65, hash: self.everyday };
        let everyday = Condition { salt: Some(salt(&self.ek, secret)), ..Condition::keys(1, vec![key]) };
        if address_beside(&everyday, &self.neighbour) != to.address {
            return None;
        }
        // Prüft auch, ob alle Zahlen darin im erlaubten Bereich liegen (FIPS 203, 7.2).
        EncapsKey::try_from_bytes(self.ek).ok()
    }
}

/// Was hinter einer langen Adresse noch steht.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Reach {
    pub secret: Secret,
    /// Nummern der Vermittler, bei denen das Postfach liegt. Nicht an die Adresse gebunden, denn sie können wechseln.
    hosts: Vec<[u8; 32]>,
}

impl Reach {
    /// Ein oder zwei, keiner doppelt.
    pub fn new(secret: Secret, hosts: Vec<[u8; 32]>) -> Option<Self> {
        let fits = (1..=MAX_HOSTS).contains(&hosts.len()) && (1..hosts.len()).all(|i| !hosts[..i].contains(&hosts[i]));
        fits.then_some(Reach { secret, hosts })
    }

    pub fn hosts(&self) -> &[[u8; 32]] {
        &self.hosts
    }
}

/// Ein Text, an den man zahlen kann: die kurze Adresse, wie es sie schon immer gibt, oder die lange mit Postfach.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Recipient {
    pub address: Address,
    pub mailbox: Option<Reach>,
}

impl From<Address> for Recipient {
    fn from(address: Address) -> Self {
        Recipient { address, mailbox: None }
    }
}

impl Recipient {
    /// Ohne Netz und Prüfsumme.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut b = self.address.to_bytes().to_vec();
        if let Some(m) = &self.mailbox {
            b.extend(m.secret.0);
            m.hosts.iter().for_each(|h| b.extend(h));
        }
        b
    }

    /// Eigenes Kennwort: Kurze und lange Form lassen sich nie verwechseln.
    fn checksum(prefix: &str, data: &[u8]) -> [u8; CHECKSUM_LEN] {
        let h = tagged_hash("marbles/long-address-checksum", &[prefix.as_bytes(), data]);
        h.0[..CHECKSUM_LEN].try_into().expect("4 Bytes")
    }

    pub fn encode(&self, prefix: &str) -> String {
        if self.mailbox.is_none() {
            return self.address.encode(prefix);
        }
        let data = self.to_bytes();
        format!("{prefix}1{}{}", hex::encode(&data), hex::encode(Self::checksum(prefix, &data)))
    }

    pub fn decode(text: &str, prefix: &str) -> Option<Self> {
        if let Some(address) = Address::decode(text, prefix) {
            return Some(address.into());
        }
        let raw = hex::decode(text.strip_prefix(prefix)?.strip_prefix('1')?).ok()?;
        let (data, checksum) = raw.split_last_chunk::<CHECKSUM_LEN>()?;
        let (address, rest) = data.split_first_chunk()?;
        let (secret, hosts) = rest.split_first_chunk()?;
        let address = Address::from_bytes(*address);
        let (hosts, rest) = hosts.as_chunks::<32>();
        let right = rest.is_empty() && address.version == ADDRESS_VERSION && *checksum == Self::checksum(prefix, data);
        let mailbox = Reach::new(Secret(*secret), hosts.to_vec()).filter(|_| right)?;
        Some(Recipient { address, mailbox: Some(mailbox) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::book::Own;
    use crate::wallet::Wallet;

    const PREFIX: &str = "tmarble";

    fn long(wallet: &Wallet, index: u32, hosts: &[u8]) -> Recipient {
        let hosts = hosts.iter().map(|h| [*h; 32]).collect();
        Recipient { address: wallet.address_at(Own::long(index)), mailbox: Reach::new(wallet.mailbox(index).secret, hosts) }
    }

    #[test]
    fn long_text_is_strict_and_never_mistaken_for_a_short_one() {
        let wallet = Wallet::from_seed(&[7; 32]);
        for (hosts, len) in [(&[1][..], 178), (&[1, 2], 242)] {
            let to = long(&wallet, 3, hosts);
            let text = to.encode(PREFIX);
            assert_eq!(text.len(), len);
            assert_eq!(Recipient::decode(&text, PREFIX), Some(to.clone()));
            assert_eq!(Address::decode(&text, PREFIX), None, "0.7.3 lehnt sie ab, statt daneben zu zahlen");
            assert_eq!(Recipient::decode(&text, "rmarble"), None);
            for i in PREFIX.len()..text.len() {
                let mut t = text.clone().into_bytes();
                t[i] = if t[i] == b'0' { b'1' } else { b'0' };
                assert_eq!(Recipient::decode(std::str::from_utf8(&t).unwrap(), PREFIX), None);
                assert_eq!(Recipient::decode(&text[..i], PREFIX), None);
            }
        }
        let short: Recipient = wallet.address_at(Own::short(3)).into();
        assert_eq!(Recipient::decode(&short.encode(PREFIX), PREFIX), Some(short));

        // Richtige Prüfsumme, aber kein erlaubter Inhalt.
        let sealed = |data: &[u8]| format!("{PREFIX}1{}{}", hex::encode(data), hex::encode(Recipient::checksum(PREFIX, data)));
        let good = long(&wallet, 3, &[1]).to_bytes();
        assert!(Recipient::decode(&sealed(&good), PREFIX).is_some());
        let mut future = good.clone();
        future[0] = 2;
        let same = [&good[..], &[1; 32]].concat();
        let three = [&good[..], &[2; 32], &[3; 32]].concat();
        for bad in [&future[..], &same, &three, &good[..33], &good[..49], &good[..80], &[&good[..], &[0]].concat()] {
            assert_eq!(Recipient::decode(&sealed(bad), PREFIX), None, "{} Bytes", bad.len());
        }
    }

    #[test]
    fn only_the_right_card_opens_a_mailbox() {
        let (wallet, other) = (Wallet::from_seed(&[7; 32]), Wallet::from_seed(&[8; 32]));
        let to = long(&wallet, 3, &[1]);
        let card = wallet.card(3);
        assert_eq!(Card::decode(&card.encode()), Some(card.clone()));
        assert_eq!(card.encode().len(), Card::LEN);

        // Was damit verschlossen ist, öffnet nur der Empfänger.
        let (shared, sealed) = card.key_for(&to).unwrap().try_encaps().unwrap();
        assert!(wallet.mailbox(3).dk.try_decaps(&sealed).unwrap() == shared);
        assert!(wallet.mailbox(4).dk.try_decaps(&sealed).unwrap() != shared);

        for wrong in [wallet.card(4), other.card(3)] {
            assert!(wrong.key_for(&to).is_none());
            // Auch kein einzelner Teil einer fremden Karte passt.
            for mixed in [
                Card { ek: wrong.ek, ..card.clone() },
                Card { everyday: wrong.everyday, ..card.clone() },
                Card { neighbour: wrong.neighbour, ..card.clone() },
            ] {
                assert!(mixed.key_for(&to).is_none());
            }
        }
        // Dieselbe Adresse, neu verpackt mit eigenem Geheimnis. Der Vermittler darf wechseln.
        let mut stolen = to.clone();
        stolen.mailbox.as_mut().unwrap().secret.0[0] ^= 1;
        assert!(card.key_for(&stolen).is_none());
        assert!(card.key_for(&long(&wallet, 3, &[9])).is_some());
        assert!(card.key_for(&to.address.into()).is_none(), "ohne Geheimnis gibt es kein Postfach");

        let raw = card.encode();
        assert!(Card::decode(&raw[1..]).is_none() && Card::decode(&[&raw[..], &[0]].concat()).is_none());
    }

    /// Der Empfänger könnte selbst einen Schlüssel eintragen, den es nicht geben darf. Dann passt alles andere.
    #[test]
    fn an_impossible_key_is_refused() {
        let key = KeyId { scheme: SCHEME_ML_DSA_65, hash: Hash([5; 32]) };
        let offer = |ek: [u8; EK_LEN]| {
            let everyday = Condition { salt: Some(salt(&ek, &Secret([6; 16]))), ..Condition::keys(1, vec![key]) };
            let to = Recipient { address: address_beside(&everyday, &Hash([4; 32])), mailbox: Reach::new(Secret([6; 16]), vec![[1; 32]]) };
            Card { ek, everyday: key.hash, neighbour: Hash([4; 32]) }.key_for(&to)
        };
        let good = Wallet::from_seed(&[7; 32]).mailbox(1).ek.into_bytes();
        assert!(offer(good).is_some());
        let mut bad = good;
        // Die erste Zahl ist 4095, erlaubt sind höchstens 3328.
        (bad[0], bad[1]) = (0xff, bad[1] | 0x0f);
        assert!(offer(bad).is_none());
    }

    /// Ein Vermittler, der irgendetwas an der Zahlung ändert, macht sie nur unbrauchbar.
    #[test]
    fn a_code_fits_only_its_own_payment() {
        let wallet = Wallet::from_seed(&[7; 32]);
        let (to, mailbox) = (long(&wallet, 3, &[1]), wallet.mailbox(3));
        let key = wallet.card(3).key_for(&to).unwrap();
        let (hash, parcel) = wrap(5, &key, &to, 100).unwrap();
        let code = mailbox.unwrap(5, &parcel, &to.address, 100, &hash).unwrap();
        assert_eq!(sha256(&code), hash);
        let (second, other) = wrap(5, &key, &to, 100).unwrap();
        assert!(second != hash && other != parcel, "jedes Mal frisch");

        assert_eq!(mailbox.unwrap(6, &parcel, &to.address, 100, &hash), None, "anderes Netz");
        assert_eq!(mailbox.unwrap(5, &parcel, &to.address, 99, &hash), None, "weniger");
        assert_eq!(mailbox.unwrap(5, &parcel, &wallet.address_at(Own::long(4)), 100, &hash), None);
        assert_eq!(mailbox.unwrap(5, &other, &to.address, 100, &hash), None, "vertauscht");
        assert_eq!(mailbox.unwrap(5, &parcel, &to.address, 100, &second), None);
        assert_eq!(wallet.mailbox(4).unwrap(5, &parcel, &to.address, 100, &hash), None);
        for i in (0..CT_LEN).step_by(97) {
            let mut bad = parcel.clone();
            bad[i] ^= 1;
            assert_eq!(mailbox.unwrap(5, &bad, &to.address, 100, &hash), None);
        }
        // Kennt jemand den geteilten Teil, etwa weil ML-KEM gebrochen ist, fehlt ihm noch das Geheimnis.
        let stranger = Mailbox { secret: Secret([0; 16]), ..wallet.mailbox(3) };
        assert_eq!(stranger.unwrap(5, &parcel, &to.address, 100, &hash), None);
        assert!(wrap(5, &key, &to.address.into(), 100).is_none());
    }

    #[test]
    fn two_hosts_cannot_tell_that_a_customer_is_the_same() {
        let wallet = Wallet::from_seed(&[7; 32]);
        let (secret, card, [a, b]) = (wallet.mailbox(3).secret, wallet.card(3), [[1; 32], [2; 32]]);
        assert_ne!(number(&secret, &a), number(&secret, &b));
        assert_ne!(number(&secret, &a), number(&wallet.mailbox(4).secret, &a));
        assert_ne!(wallet.box_owner(3, &a), wallet.box_owner(3, &b));
        assert_ne!(wallet.box_owner(3, &a), wallet.box_owner(4, &a));
        let sealed = [&a, &a, &b].map(|h| card.seal(&secret, h).unwrap());
        assert!(sealed[0] != sealed[1]);
        assert_eq!(Card::open(&sealed[0], &secret, &a), Some(card));
        assert_eq!(Card::open(&sealed[0], &secret, &b), None);
        assert_eq!(Card::open(&sealed[2], &secret, &a), None);
        assert_eq!(Card::open(&sealed[0], &Secret([0; 16]), &a), None);
    }
}
