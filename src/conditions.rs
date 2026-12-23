//! Wer darf ein Guthaben ausgeben? Eine Adresse ist die Merkle-Root einer Liste von
//! Bedingungen. Zum Ausgeben zeigt man genau eine davon und erfüllt sie ganz, die
//! anderen bleiben verborgen. Bewusst feste Bausteine statt einer Skriptsprache.
//!
//! Unbekannte Nummern (Adresse, Bedingung, Signaturverfahren) gelten in Blöcken als
//! erfüllt. So kann eine spätere Version dort Regeln ergänzen, ohne dass alte Nodes
//! abgehängt werden. Bis dahin gehören solche Coins jedem: Die Wallet verschickt
//! nichts dorthin, und Nodes leiten solche Zahlungen nicht weiter.

use crate::codec::{DecodeError, Reader};
use crate::crypto::{Address, Hash, KeyPair, key_sizes, sha256, tagged_hash, verify};
use crate::types::{OUTPUT_SIZE, TxOutput};

/// Adressen mit Bedingungen, wie sie hier stehen.
pub const ADDRESS_VERSION: u8 = 1;
const CONDITION_VERSION: u8 = 1;
pub const MAX_KEYS: usize = 15;
pub const MAX_SECRETS: usize = 512;
/// Reicht für 65.536 Bedingungen pro Adresse.
const MAX_DEPTH: usize = 16;

const HAS_HEIGHT: u8 = 1;
const HAS_AGE: u8 = 2;
const HAS_SECRET: u8 = 4;
const HAS_SALT: u8 = 8;
const HAS_FIXED: u8 = 16;
const HAS_STATE: u8 = 32;

/// Fingerabdruck eines öffentlichen Schlüssels samt Verfahren.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct KeyId {
    pub scheme: u8,
    pub hash: Hash,
}

impl KeyId {
    pub fn of(scheme: u8, public: &[u8]) -> Self {
        KeyId { scheme, hash: tagged_hash("marbles/key", &[&[scheme], public]) }
    }
}

/// Vorgeschriebene erste Outputs der Zahlung. Weitere Inputs und Outputs dürfen dazu,
/// damit jeder die Gebühr nachlegen kann. Was der Coin mehr enthält, als hier verteilt
/// wird, gehört dem, der die Zahlung einreicht.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fixed {
    pub count: u8,
    pub hash: Hash,
}

impl Fixed {
    /// 1 bis 255 Outputs.
    pub fn new(outputs: &[TxOutput]) -> Option<Self> {
        let count = u8::try_from(outputs.len()).ok().filter(|n| *n > 0)?;
        let mut data = Vec::with_capacity(outputs.len() * OUTPUT_SIZE);
        for o in outputs {
            data.extend(o.amount.to_le_bytes());
            data.extend(o.to.to_bytes());
        }
        Some(Fixed { count, hash: tagged_hash("marbles/fixed-outputs", &[&data]) })
    }

    fn fits(&self, outputs: &[TxOutput]) -> bool {
        outputs.get(..self.count.into()).and_then(Self::new) == Some(*self)
    }
}

/// Stand eines Kanals. Die Unterschriften gelten hier nicht für eine bestimmte Zahlung,
/// sondern für jede, die einen älteren Stand desselben Kanals ersetzt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChannelState {
    /// Zufällig und für jeden Kanal neu, sonst gelten Unterschriften des einen im anderen.
    pub channel: Hash,
    /// Nur höhere Nummern sind erlaubt.
    pub above: u64,
}

/// Alles Angegebene muss gleichzeitig erfüllt sein.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Condition {
    /// So viele der `keys` müssen unterschreiben. Keiner nur bei festen Outputs.
    pub required: u8,
    /// Aufsteigend sortiert, keiner doppelt.
    pub keys: Vec<KeyId>,
    /// Frühestens, wenn die ruhige Uhr so steht. 0: sofort.
    pub after_clock: u64,
    /// Frühestens so viele ihrer Schläge nach Eingang des Guthabens. 0: sofort.
    pub after_ticks: u32,
    /// SHA-256 von je 32 Bytes langen Geheimcodes, die alle gezeigt werden müssen.
    pub secrets: Vec<Hash>,
    /// Zufall, der gleiche Bedingungen in verschiedenen Adressen unkenntlich macht.
    pub salt: Option<Hash>,
    pub fixed: Option<Fixed>,
    pub state: Option<ChannelState>,
}

impl Condition {
    pub fn keys(required: u8, mut keys: Vec<KeyId>) -> Self {
        keys.sort_unstable();
        Condition { required, keys, after_clock: 0, after_ticks: 0, secrets: vec![], salt: None, fixed: None, state: None }
    }

    /// Jeder darf auszahlen, aber nur genau so.
    pub fn fixed(outputs: &[TxOutput]) -> Option<Self> {
        let fixed = Some(Fixed::new(outputs)?);
        Some(Condition { fixed, ..Self::keys(0, vec![]) })
    }

    fn is_valid(&self) -> bool {
        let signed = (1..=self.keys.len()).contains(&usize::from(self.required));
        let unsigned = self.required == 0 && self.keys.is_empty() && self.fixed.is_some() && self.state.is_none();
        (signed || unsigned)
            && self.secrets.len() <= MAX_SECRETS
            && self.fixed.is_none_or(|f| f.count > 0)
            && self.keys.len() <= MAX_KEYS
            && self.keys.windows(2).all(|w| w[0] < w[1])
    }

    pub fn encode(&self) -> Vec<u8> {
        let flag = |on: bool, bit: u8| if on { bit } else { 0 };
        let flags = flag(self.after_clock > 0, HAS_HEIGHT)
            | flag(self.after_ticks > 0, HAS_AGE)
            | flag(!self.secrets.is_empty(), HAS_SECRET)
            | flag(self.salt.is_some(), HAS_SALT)
            | flag(self.fixed.is_some(), HAS_FIXED)
            | flag(self.state.is_some(), HAS_STATE);
        let mut b = vec![CONDITION_VERSION, flags, self.required, self.keys.len() as u8];
        for k in &self.keys {
            b.push(k.scheme);
            b.extend(k.hash.0);
        }
        if self.after_clock > 0 {
            b.extend(self.after_clock.to_le_bytes());
        }
        if self.after_ticks > 0 {
            b.extend(self.after_ticks.to_le_bytes());
        }
        if !self.secrets.is_empty() {
            b.extend((self.secrets.len() as u16).to_le_bytes());
        }
        self.secrets.iter().chain(&self.salt).for_each(|h| b.extend(h.0));
        if let Some(f) = self.fixed {
            b.push(f.count);
            b.extend(f.hash.0);
        }
        if let Some(s) = self.state {
            b.extend(s.channel.0);
            b.extend(s.above.to_le_bytes());
        }
        b
    }

    /// Nur für `CONDITION_VERSION`. Jede Bedingung hat genau eine gültige Form.
    pub(crate) fn decode(data: &[u8]) -> Result<Self, DecodeError> {
        let mut r = Reader::new(data);
        let [_, flags, required, count] = r.array()?;
        let keys = (0..count)
            .map(|_| Ok(KeyId { scheme: r.u8()?, hash: Hash(r.array()?) }))
            .collect::<Result<_, DecodeError>>()?;
        let has = |bit| flags & bit != 0;
        let c = Condition {
            required,
            keys,
            after_clock: if has(HAS_HEIGHT) { r.u64()? } else { 0 },
            after_ticks: if has(HAS_AGE) { r.u32()? } else { 0 },
            secrets: if has(HAS_SECRET) {
                let count = u16::from_le_bytes(r.array()?);
                (0..count).map(|_| Ok(Hash(r.array()?))).collect::<Result<_, DecodeError>>()?
            } else {
                vec![]
            },
            salt: if has(HAS_SALT) { Some(Hash(r.array()?)) } else { None },
            fixed: if has(HAS_FIXED) { Some(Fixed { count: r.u8()?, hash: Hash(r.array()?) }) } else { None },
            state: if has(HAS_STATE) { Some(ChannelState { channel: Hash(r.array()?), above: r.u64()? }) } else { None },
        };
        r.finish()?;
        if c.is_valid() && c.encode() == data { Ok(c) } else { Err(DecodeError) }
    }
}

fn leaf(condition: &[u8]) -> Hash {
    tagged_hash("marbles/condition", &[condition])
}

/// Fingerabdruck einer Bedingung, wie er auch als Nachbar im Weg zur Adresse steht.
pub fn fingerprint(condition: &Condition) -> Hash {
    leaf(&condition.encode())
}

/// Kleinerer Hash zuerst: Der Beweis braucht dadurch keine Richtungsangaben.
fn node(a: &Hash, b: &Hash) -> Hash {
    tagged_hash("marbles/condition-node", &[&a.min(b).0, &a.max(b).0])
}

/// Adresse aus einer Bedingung und dem Fingerabdruck ihrer einzigen Nachbarin.
pub fn address_beside(condition: &Condition, neighbour: &Hash) -> Address {
    Address { version: ADDRESS_VERSION, hash: node(&fingerprint(condition), neighbour).0 }
}

/// Adresse aus einer Bedingung und allen Nachbarn auf dem Weg nach oben.
pub fn address_through(condition: &Condition, path: &[Hash]) -> Address {
    Address { version: ADDRESS_VERSION, hash: path.iter().fold(fingerprint(condition), |at, side| node(&at, side)).0 }
}

/// Adresse, deren Guthaben jede einzelne der `conditions` freigeben kann.
pub fn address_of(conditions: &[Condition]) -> Option<Address> {
    let valid = !conditions.is_empty()
        && conditions.len() <= 1 << MAX_DEPTH
        && conditions.iter().all(Condition::is_valid);
    let mut level: Vec<Hash> = conditions.iter().map(|c| leaf(&c.encode())).collect();
    while level.len() > 1 {
        level = level.chunks(2).map(|c| if let [a, b] = c { node(a, b) } else { c[0] }).collect();
    }
    valid.then(|| Address { version: ADDRESS_VERSION, hash: level[0].0 })
}

/// Nachbarn der Bedingung `index` auf dem Weg nach oben.
pub(crate) fn path_to(conditions: &[Condition], mut index: usize) -> Vec<Hash> {
    let mut level: Vec<Hash> = conditions.iter().map(|c| leaf(&c.encode())).collect();
    let mut path = vec![];
    while level.len() > 1 {
        path.extend(level.get(index ^ 1));
        level = level.chunks(2).map(|c| if let [a, b] = c { node(a, b) } else { c[0] }).collect();
        index /= 2;
    }
    path
}

/// Die Zahlung, für die freigegeben wird. Alles davon ist mit unterschrieben.
#[derive(Debug, Clone, Copy)]
pub struct Spend {
    pub network_id: u32,
    pub txid: Hash,
    /// Hash über Betrag und Adresse ALLER ausgegebenen Guthaben. Fehlte einer, könnte
    /// ein verseuchter PC eine Hardware-Wallet über die Gebühr täuschen (wie
    /// CVE-2020-14199 bei Bitcoin).
    pub coins: Hash,
}

impl Spend {
    /// Was unterschrieben wird. Enthält die Bedingung, damit eine Unterschrift nicht
    /// auf einem anderen Weg derselben Adresse gilt.
    fn message(&self, address: &Address, leaf: &Hash) -> Hash {
        tagged_hash(
            "marbles/sighash",
            &[&self.network_id.to_le_bytes(), &self.txid.0, &self.coins.0, &address.to_bytes(), &leaf.0],
        )
    }
}

/// Neuer Stand eines Kanals, dem die Unterschriften zustimmen: seine Nummer und die ersten
/// Outputs der Zahlung. Coins und Gebühr sind bewusst nicht dabei.
///
/// `note` prüft die Kette nicht, sie zeigt sie nur öffentlich. Die Adresse eines Standes
/// besteht aus zwei Bedingungen, und wer ihn ersetzen will, muss den Fingerabdruck der
/// anderen kennen. Stünde er nicht hier, müsste jeder alle alten Stände aufheben, und wer
/// einen vergisst, könnte sich gegen genau den nicht wehren.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Update {
    pub network_id: u32,
    pub number: u64,
    pub outputs: Fixed,
    pub note: Hash,
}

impl Update {
    fn message(&self, channel: &Hash) -> Hash {
        tagged_hash(
            "marbles/channel-update",
            &[
                &self.network_id.to_le_bytes(),
                &channel.0,
                &self.number.to_le_bytes(),
                &[self.outputs.count],
                &self.outputs.hash.0,
                &self.note.0,
            ],
        )
    }
}

/// Unterschrift eines Schlüssels: seine Nummer in der Bedingung, dazu Schlüssel und Signatur.
pub type Part = (u8, Vec<u8>);

fn message_for(conditions: &[Condition], index: usize, spend: &Spend) -> Result<Hash, &'static str> {
    let address = address_of(conditions).ok_or("ungültige Bedingungen")?;
    let condition = conditions.get(index).ok_or("Bedingung fehlt")?;
    if condition.state.is_some() {
        return Err("Bedingung verlangt einen neuen Kanalstand");
    }
    Ok(spend.message(&address, &leaf(&condition.encode())))
}

fn update_message(condition: &Condition, update: &Update) -> Result<Hash, &'static str> {
    Ok(update.message(&condition.state.ok_or("Bedingung gehört zu keinem Kanal")?.channel))
}

fn sign(condition: &Condition, key: &KeyPair, message: &Hash) -> Result<Part, &'static str> {
    let i = condition.keys.binary_search(&key.id()).map_err(|_| "Schlüssel gehört nicht dazu")?;
    Ok((i as u8, [key.public.clone(), key.sign(message)?].concat()))
}

fn is_signed(condition: &Condition, part: &Part, message: &Hash) -> bool {
    let Some(id) = condition.keys.get(usize::from(part.0)) else { return false };
    let split = key_sizes(id.scheme).and_then(|(public, _)| part.1.split_at_checked(public));
    split.is_some_and(|(public, sig)| KeyId::of(id.scheme, public) == *id && verify(id.scheme, public, message, sig))
}

pub fn part(conditions: &[Condition], index: usize, key: &KeyPair, spend: &Spend) -> Result<Part, &'static str> {
    let message = message_for(conditions, index, spend)?;
    sign(&conditions[index], key, &message)
}

/// Wie `part`, wenn von den anderen Bedingungen nur die Fingerabdrücke bekannt sind.
pub fn part_at(condition: &Condition, path: &[Hash], key: &KeyPair, spend: &Spend) -> Result<Part, &'static str> {
    if condition.state.is_some() {
        return Err("Bedingung verlangt einen neuen Kanalstand");
    }
    sign(condition, key, &spend.message(&address_through(condition, path), &fingerprint(condition)))
}

pub fn check_part(conditions: &[Condition], index: usize, part: &Part, spend: &Spend) -> bool {
    message_for(conditions, index, spend).is_ok_and(|message| is_signed(&conditions[index], part, &message))
}

/// Unterschrift unter einen neuen Kanalstand. Gilt für jede Bedingung mit demselben Kanal
/// und Schlüssel, deren Nummer niedriger ist.
pub fn update_part(condition: &Condition, key: &KeyPair, update: &Update) -> Result<Part, &'static str> {
    sign(condition, key, &update_message(condition, update)?)
}

pub fn check_update_part(condition: &Condition, part: &Part, update: &Update) -> bool {
    update_message(condition, update).is_ok_and(|message| is_signed(condition, part, &message))
}

/// Fügt genau so viele Unterschriften, wie Bedingung `index` verlangt, zur Freigabe zusammen.
/// `update` nur, wenn die Bedingung zu einem Kanal gehört.
pub fn assemble(
    conditions: &[Condition],
    index: usize,
    secrets: &[[u8; 32]],
    update: Option<&Update>,
    parts: Vec<Part>,
) -> Vec<u8> {
    assemble_at(&conditions[index], &path_to(conditions, index), secrets, update, parts)
}

/// Wie `assemble`, wenn von den anderen Bedingungen nur die Fingerabdrücke bekannt sind.
pub fn assemble_at(
    condition: &Condition,
    path: &[Hash],
    secrets: &[[u8; 32]],
    update: Option<&Update>,
    mut parts: Vec<Part>,
) -> Vec<u8> {
    let encoded = condition.encode();
    let mut b = vec![path.len() as u8];
    path.iter().for_each(|h| b.extend(h.0));
    b.extend((encoded.len() as u16).to_le_bytes());
    b.extend(encoded);
    b.extend(secrets.iter().flatten());
    if let Some(u) = update {
        b.extend(u.number.to_le_bytes());
        b.push(u.outputs.count);
        b.extend(u.note.0);
    }
    parts.sort_unstable();
    for (i, data) in parts {
        b.push(i);
        b.extend(data);
    }
    b
}

/// Größe einer Freigabe samt ihrer Längenangabe, für die Gebühr.
/// Alle Schlüssel der Bedingung müssen dasselbe bekannte Verfahren nutzen.
pub fn unlock_size(conditions: &[Condition], index: usize) -> usize {
    let c = &conditions[index];
    let signed = c.keys.first().map_or(0, |k| {
        let (public, signature) = key_sizes(k.scheme).expect("eigenes Verfahren");
        usize::from(c.required) * (1 + public + signature)
    });
    4 + 1 + 32 * path_to(conditions, index).len()
        + 2 + c.encode().len()
        + 32 * c.secrets.len()
        + c.state.map_or(0, |_| 41)
        + signed
}

/// Freigabe über Bedingung `index`. Überzählige `signers` werden nicht gebraucht.
pub fn unlock(
    conditions: &[Condition],
    index: usize,
    secrets: &[[u8; 32]],
    signers: &[&KeyPair],
    spend: &Spend,
) -> Result<Vec<u8>, &'static str> {
    let required = usize::from(conditions.get(index).ok_or("Bedingung fehlt")?.required);
    let mut parts: Vec<Part> = vec![];
    for key in signers {
        if parts.len() < required
            && let Ok(p) = part(conditions, index, key, spend)
            && parts.iter().all(|(i, _)| *i != p.0)
        {
            parts.push(p);
        }
    }
    if parts.len() < required {
        return Err("zu wenige passende Schlüssel");
    }
    if conditions[index].state.is_some() {
        return Err("Bedingung verlangt einen neuen Kanalstand");
    }
    Ok(assemble(conditions, index, secrets, None, parts))
}

/// Die Geheimcodes, die eine Freigabe zeigt. So erfährt sie jeder aus der Kette.
pub fn secrets_in(unlock: &[u8]) -> Vec<[u8; 32]> {
    let read = || -> Result<_, DecodeError> {
        let mut r = Reader::new(unlock);
        let depth = usize::from(r.u8()?);
        r.bytes(32 * depth)?;
        let len = u16::from_le_bytes(r.array()?);
        let condition = Condition::decode(r.bytes(len.into())?)?;
        condition.secrets.iter().map(|_| r.array()).collect()
    };
    read().unwrap_or_default()
}

/// Nummer und Notiz des Kanalstandes, den eine Freigabe einreicht.
pub fn update_in(unlock: &[u8]) -> Option<(u64, Hash)> {
    state_in(unlock).map(|(_, number, note)| (number, note))
}

/// Gibt diese Freigabe Geld an vorgeschriebene Ziele aus? So klappt man eine Gruppe auf.
pub fn is_split(unlock: &[u8]) -> bool {
    let read = || {
        let mut r = Reader::new(unlock);
        let depth = usize::from(r.u8()?);
        r.bytes(32 * depth)?;
        let len = u16::from_le_bytes(r.array()?);
        Condition::decode(r.bytes(len.into())?)
    };
    read().is_ok_and(|c| c.fixed.is_some())
}

/// Wie viele Ausgänge schreibt diese Freigabe vor? Bei einem Stand oder seiner Auszahlung bezahlt alles Weitere, wer sie
/// einreicht, und niemand hat es unterschrieben. `None`: eine gewöhnliche Zahlung.
pub(crate) fn prescribed(unlock: &[u8]) -> Option<usize> {
    let read = || {
        let mut r = Reader::new(unlock);
        let depth = usize::from(r.u8()?);
        r.bytes(32 * depth)?;
        let len = u16::from_le_bytes(r.array()?);
        let c = Condition::decode(r.bytes(len.into())?)?;
        if let Some(fixed) = c.fixed {
            return Ok(Some(fixed.count));
        }
        if c.state.is_none() {
            return Ok(None);
        }
        r.bytes(32 * c.secrets.len())?;
        r.u64()?;
        r.u8().map(Some)
    };
    let count: Result<_, DecodeError> = read();
    count.ok().flatten().map(usize::from)
}

/// Wie `update_in`, davor die Kennung des Kanals.
pub fn state_in(unlock: &[u8]) -> Option<(Hash, u64, Hash)> {
    let read = || -> Result<_, DecodeError> {
        let mut r = Reader::new(unlock);
        let depth = usize::from(r.u8()?);
        r.bytes(32 * depth)?;
        let len = u16::from_le_bytes(r.array()?);
        let condition = Condition::decode(r.bytes(len.into())?)?;
        r.bytes(32 * condition.secrets.len())?;
        let state = condition.state.ok_or(DecodeError)?;
        let number = r.u64()?;
        r.u8()?;
        Ok((state.channel, number, Hash(r.array()?)))
    };
    read().ok()
}

/// Ein eingereichter Kanalstand, wie er in der Freigabe steht. Geprüft ist daran noch nichts.
pub(crate) struct Submitted {
    pub condition: Condition,
    pub number: u64,
    /// So viele Outputs gehören zum Stand.
    pub outputs: u8,
    pub note: Hash,
    pub parts: Vec<Part>,
}

/// Wie `state_in`, dazu die Bedingung und alle Unterschriften.
pub(crate) fn submitted(unlock: &[u8]) -> Option<Submitted> {
    let read = || -> Result<_, DecodeError> {
        let mut r = Reader::new(unlock);
        let depth = usize::from(r.u8()?);
        r.bytes(32 * depth)?;
        let len = u16::from_le_bytes(r.array()?);
        let condition = Condition::decode(r.bytes(len.into())?)?;
        r.bytes(32 * condition.secrets.len())?;
        condition.state.ok_or(DecodeError)?;
        let (number, outputs, note) = (r.u64()?, r.u8()?, Hash(r.array()?));
        let mut part = || {
            let i = r.u8()?;
            let id = condition.keys.get(usize::from(i)).ok_or(DecodeError)?;
            let (public, signature) = key_sizes(id.scheme).ok_or(DecodeError)?;
            Ok((i, r.bytes(public + signature)?.to_vec()))
        };
        let parts = (0..condition.required).map(|_| part()).collect::<Result<_, DecodeError>>()?;
        r.finish()?;
        Ok(Submitted { condition, number, outputs, note, parts })
    };
    read().ok()
}

/// Umstände einer Zahlung, die nicht unterschrieben sind.
#[derive(Debug, Clone, Copy)]
pub struct Scene<'a> {
    pub outputs: &'a [TxOutput],
    /// Stand der ruhigen Uhr.
    pub clock: u64,
    /// Ihr Stand beim jüngsten Guthaben dieser Adresse in der Zahlung.
    pub newest: u64,
    /// Gehört dieser Adresse der erste Input und sonst keiner?
    pub leads: bool,
}

pub const LOCKED: &str = "Zeitsperre noch aktiv";
pub const WAITING: &str = "Wartezeit noch nicht um";

/// Prüft eine Freigabe. Liefert `false`, wenn dabei etwas Unbekanntes hingenommen wurde.
pub fn check(address: &Address, data: &[u8], spend: &Spend, scene: &Scene) -> Result<bool, &'static str> {
    if address.version != ADDRESS_VERSION {
        return Ok(false);
    }
    const FORM: &str = "Freigabe hat falsche Form";
    let mut r = Reader::new(data);
    let depth = usize::from(r.u8().map_err(|_| FORM)?);
    if depth > MAX_DEPTH {
        return Err(FORM);
    }
    let path = r.bytes(32 * depth).map_err(|_| FORM)?;
    let len = u16::from_le_bytes(r.array().map_err(|_| FORM)?);
    let encoded = r.bytes(usize::from(len)).map_err(|_| FORM)?;
    let leaf = leaf(encoded);
    let root = path.chunks(32).fold(leaf, |at, side| node(&at, &Hash(side.try_into().expect("32 Bytes"))));
    if root.0 != address.hash {
        return Err("Bedingung passt nicht zur Adresse");
    }
    match encoded.first() {
        Some(&CONDITION_VERSION) => {}
        Some(_) => return Ok(false),
        None => return Err(FORM),
    }

    let c = Condition::decode(encoded).map_err(|_| "ungültige Bedingung")?;
    if scene.clock < c.after_clock {
        return Err(LOCKED);
    }
    if scene.clock < scene.newest.saturating_add(u64::from(c.after_ticks)) {
        return Err(WAITING);
    }
    // Sonst könnten zwei Guthaben dieselben Outputs als ihre ausgeben, und wer die Zahlung
    // einreicht, behielte eines davon.
    if (c.fixed.is_some() || c.state.is_some()) && !scene.leads {
        return Err("Guthaben mit festen Outputs muss allein an erster Stelle stehen");
    }
    if c.fixed.is_some_and(|f| !f.fits(scene.outputs)) {
        return Err("Outputs sind anders vorgeschrieben");
    }
    for hash in &c.secrets {
        if sha256(r.bytes(32).map_err(|_| FORM)?) != *hash {
            return Err("Geheimcode falsch");
        }
    }
    let mut update = None;
    if let Some(state) = c.state {
        let (number, count) = (r.u64().map_err(|_| FORM)?, r.u8().map_err(|_| FORM)?);
        if number <= state.above {
            return Err("Kanalstand ist veraltet");
        }
        let outputs = scene.outputs.get(..count.into()).and_then(Fixed::new).ok_or(FORM)?;
        let note = Hash(r.array().map_err(|_| FORM)?);
        update = Some(Update { network_id: spend.network_id, number, outputs, note }.message(&state.channel));
    }
    let mut known = true;
    let mut signatures = Vec::with_capacity(c.required.into());
    let mut next = 0;
    for _ in 0..c.required {
        let i = usize::from(r.u8().map_err(|_| FORM)?);
        // Aufsteigend, sonst könnte derselbe Schlüssel doppelt zählen.
        if i < next || i >= c.keys.len() {
            return Err(FORM);
        }
        next = i + 1;
        let id = c.keys[i];
        let Some((public, signature)) = key_sizes(id.scheme) else {
            let len = r.u32().map_err(|_| FORM)? as usize;
            r.bytes(len).map_err(|_| FORM)?;
            known = false;
            continue;
        };
        let public = r.bytes(public).map_err(|_| FORM)?;
        if KeyId::of(id.scheme, public) != id {
            return Err("Schlüssel passt nicht zur Bedingung");
        }
        signatures.push((id.scheme, public, r.bytes(signature).map_err(|_| FORM)?));
    }
    r.finish().map_err(|_| FORM)?;
    // Zuletzt der teuerste Schritt.
    let message = update.unwrap_or_else(|| spend.message(address, &leaf));
    if signatures.iter().all(|(scheme, public, sig)| verify(*scheme, public, &message, sig)) {
        Ok(known)
    } else {
        Err("Signatur falsch")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conditions(n: u8) -> Vec<Condition> {
        (0..n).map(|i| Condition::keys(1, vec![KeyId::of(1, &[i])])).collect()
    }

    #[test]
    fn encoding_is_unique_and_strict() {
        let key = |i: u8| KeyId::of(1, &[i]);
        for bits in 0..64 {
            let mut c = Condition::keys(2, vec![key(1), key(2), key(3)]);
            c.after_clock = if bits & 1 != 0 { 7 } else { 0 };
            c.after_ticks = if bits & 2 != 0 { 9 } else { 0 };
            c.secrets = vec![Hash([1; 32]); if bits & 4 != 0 { 1 + bits } else { 0 }];
            c.salt = (bits & 8 != 0).then_some(Hash([2; 32]));
            c.fixed = (bits & 16 != 0).then_some(Fixed { count: 3, hash: Hash([3; 32]) });
            c.state = (bits & 32 != 0).then_some(ChannelState { channel: Hash([4; 32]), above: 0 });
            let data = c.encode();
            assert_eq!(Condition::decode(&data).unwrap(), c);
            assert!((0..data.len()).all(|n| Condition::decode(&data[..n]).is_err()));
        }
        let bad = |c: Condition| {
            assert!(Condition::decode(&c.encode()).is_err());
            assert_eq!(address_of(&[c]), None);
        };
        bad(Condition::keys(0, vec![key(1)]));
        bad(Condition::keys(2, vec![key(1)]));
        bad(Condition::keys(1, vec![key(1), key(1)]));
        bad(Condition::keys(1, (0..16).map(key).collect()));
        let fixed = Some(Fixed { count: 1, hash: Hash([3; 32]) });
        let free = Condition { fixed, ..Condition::keys(0, vec![]) };
        assert_eq!(Condition::decode(&free.encode()).unwrap(), free);
        bad(Condition::keys(0, vec![]));
        bad(Condition { fixed, ..Condition::keys(0, vec![key(1)]) });
        bad(Condition { fixed: Some(Fixed { count: 0, hash: Hash([3; 32]) }), ..Condition::keys(1, vec![key(1)]) });
        bad(Condition { state: Some(ChannelState { channel: Hash([4; 32]), above: 0 }), ..free });
        bad(Condition { secrets: vec![Hash([1; 32]); MAX_SECRETS + 1], ..Condition::keys(1, vec![key(1)]) });
        for unknown in [64, 128] {
            let mut data = Condition::keys(1, vec![key(1)]).encode();
            data[1] = unknown;
            assert!(Condition::decode(&data).is_err());
        }
        // Gesetztes Merkmal mit Wert 0 wäre eine zweite Schreibweise für "keins".
        let mut data = Condition::keys(1, vec![key(1)]).encode();
        data[1] = HAS_AGE;
        data.extend([0; 4]);
        assert!(Condition::decode(&data).is_err());
    }

    #[test]
    fn every_path_leads_to_the_address() {
        for n in 1..20 {
            let all = conditions(n);
            let address = address_of(&all).unwrap();
            for i in 0..usize::from(n) {
                let root = path_to(&all, i).iter().fold(leaf(&all[i].encode()), |at, h| node(&at, h));
                assert_eq!(root.0, address.hash);
            }
        }
        assert_eq!(address_of(&[]), None);
    }
}
