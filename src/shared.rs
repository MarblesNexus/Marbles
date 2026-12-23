//! Gemeinsame Konten: Mehrere Wallets müssen eine Zahlung unterschreiben.
//!
//! Ein Entwurf wandert als Textdatei von einem zum nächsten. Jeder prüft ihn gegen
//! seine eigene Kette, der Letzte verschickt ihn.
//!
//! Fällt ML-DSA, geht dasselbe mit den Ersatzschlüsseln aller Beteiligten. Welcher Weg gilt, steht im Entwurf.

use crate::codec::{DecodeError, Reader};
use crate::conditions::{Condition, KeyId, address_of, assemble, check_part, part, unlock_size};
use crate::crypto::{Address, Hash, key_sizes, tagged_hash};
use crate::mempool::{MAX_TX_SIZE, Mempool, fee_at};
use crate::params::Params;
use crate::types::{INPUT_SIZE, OUTPUT_SIZE, OutPoint, TX_OVERHEAD, TX_VERSION, Transaction, TxOutput};
use crate::wallet::{Funds, Key, Wallet, is_mature};
use std::path::Path;

/// Was die anderen von einem Teilnehmer brauchen. Kein Geheimnis.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Member {
    pub everyday: KeyId,
    pub backup: KeyId,
}

impl Member {
    const LEN: usize = 66;

    fn to_bytes(self) -> Vec<u8> {
        [&[self.everyday.scheme], &self.everyday.hash.0[..], &[self.backup.scheme], &self.backup.hash.0].concat()
    }

    fn read(r: &mut Reader) -> Result<Self, DecodeError> {
        let mut id = || Ok(KeyId { scheme: r.u8()?, hash: Hash(r.array()?) });
        let m = Member { everyday: id()?, backup: id()? };
        // Für unbekannte Verfahren gälte jede Unterschrift.
        let known = |k: &KeyId| key_sizes(k.scheme).is_some();
        if known(&m.everyday) && known(&m.backup) { Ok(m) } else { Err(DecodeError) }
    }

    fn checksum(self, params: &Params) -> [u8; 4] {
        let h = tagged_hash("marbles/member-checksum", &[params.address_prefix.as_bytes(), &self.to_bytes()]);
        [h.0[0], h.0[1], h.0[2], h.0[3]]
    }

    pub fn encode(self, params: &Params) -> String {
        let (data, sum) = (hex::encode(self.to_bytes()), hex::encode(self.checksum(params)));
        format!("{}key1{data}{sum}", params.address_prefix)
    }

    pub fn decode(text: &str, params: &Params) -> Option<Self> {
        let raw = hex::decode(text.strip_prefix(params.address_prefix)?.strip_prefix("key1")?).ok()?;
        let member = Member::read(&mut Reader::new(raw.get(..Self::LEN)?)).ok()?;
        (raw[Self::LEN..] == member.checksum(params)).then_some(member)
    }
}

/// `required` von `members` müssen unterschreiben.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    pub required: u8,
    members: Vec<Member>,
}

impl Account {
    /// Die Reihenfolge der Teilnehmer spielt keine Rolle.
    pub fn new(required: u8, mut members: Vec<Member>) -> Option<Self> {
        members.sort_unstable();
        let account = Account { required, members };
        address_of(&account.conditions()).is_some().then_some(account)
    }

    /// Wie bei jeder Wallet: ein Weg für den Alltag, einer für den Notfall.
    fn conditions(&self) -> [Condition; 2] {
        let ids = |pick: fn(&Member) -> KeyId| self.members.iter().map(pick).collect();
        [
            Condition::keys(self.required, ids(|m| m.everyday)),
            Condition::keys(self.required, ids(|m| m.backup)),
        ]
    }

    pub fn address(&self) -> Address {
        address_of(&self.conditions()).expect("in new geprüft")
    }

    pub fn members(&self) -> &[Member] {
        &self.members
    }

    pub fn contains(&self, member: &Member) -> bool {
        self.members.contains(member)
    }

    /// Eine Zeile in `shared.txt`, zugleich der Befehl zum Neuanlegen.
    pub fn encode(&self, params: &Params) -> String {
        let members: Vec<_> = self.members.iter().map(|m| m.encode(params)).collect();
        format!("{} {}", self.required, members.join(" "))
    }

    pub fn decode(line: &str, params: &Params) -> Option<Self> {
        let (required, members) = line.split_once(' ')?;
        let members = members.split_whitespace().map(|m| Member::decode(m, params)).collect::<Option<_>>()?;
        Account::new(required.parse().ok()?, members)
    }
}

/// Die hier angelegten Konten, je Zeile eines in `shared.txt`.
pub fn accounts(dir: &Path, params: &Params) -> Result<Vec<Account>, String> {
    let path = dir.join("shared.txt");
    let text = match std::fs::read_to_string(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        other => other.map_err(|e| e.to_string())?,
    };
    text.lines().map(|l| Account::decode(l, params).ok_or(format!("{} beschädigt", path.display()))).collect()
}

pub fn save_accounts(dir: &Path, params: &Params, all: &[Account]) -> Result<(), String> {
    let text: String = all.iter().map(|a| a.encode(params) + "\n").collect();
    crate::contacts::replace(&dir.join("shared.txt"), text.as_bytes()).map_err(|e| e.to_string())
}

/// Zahlung, der noch Unterschriften fehlen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Draft {
    /// Womit alle unterschreiben, zugleich die Nummer der Bedingung.
    key: Key,
    account: Account,
    tx: Transaction,
    parts: Vec<(u8, Vec<u8>)>,
}

/// Je Schlüssel einer. Den zweiten kennen Wallets ab 0.7.1, ältere lehnen ihn ab.
const HEADERS: [(Key, &str); 2] = [(Key::Everyday, "marbles-draft-v1:"), (Key::Backup, "marbles-rescue-v1:")];

impl Draft {
    /// Ist das der Text eines Entwurfs?
    pub fn is(text: &str) -> bool {
        HEADERS.iter().any(|(_, header)| text.starts_with(header))
    }

    pub fn new(key: Key, chain: &impl Funds, pool: &Mempool, account: Account, to: Address, amount: u64) -> Result<Self, String> {
        let home = account.address();
        let mut coins: Vec<_> = chain
            .utxos_of(home)
            .into_iter()
            .filter(|(at, u)| is_mature(chain, u) && !pool.is_spent(at))
            // Was weniger wert ist als seine eigene Gebühr, hilft nicht.
            .filter(|(_, u)| u.output.amount > fee_at(chain.rate(), INPUT_SIZE, 0, 0))
            .collect();
        coins.sort_by_key(|(_, u)| std::cmp::Reverse(u.output.amount));
        let unlock = unlock_size(&account.conditions(), key as usize);
        // Trifft Ersatzschlüssel ab 13 nötigen Unterschriften. Besser jetzt sagen, als nachdem alle unterschrieben haben.
        if unlock + TX_OVERHEAD + INPUT_SIZE + 2 * OUTPUT_SIZE > MAX_TX_SIZE {
            return Err("Mit so vielen Unterschriften wäre die Zahlung zu groß, Nodes gäben sie nicht weiter".into());
        }
        let fee = |inputs: usize| fee_at(chain.rate(), unlock + TX_OVERHEAD + inputs * INPUT_SIZE + 2 * OUTPUT_SIZE, inputs, 2);
        let (mut total, mut inputs) = (0u64, vec![]);
        while inputs.is_empty() || total < amount.saturating_add(fee(inputs.len())) {
            let (at, utxo) = coins.get(inputs.len()).ok_or("nicht genug verfügbares Guthaben (inklusive Gebühr)")?;
            total += utxo.output.amount;
            inputs.push(*at);
        }
        let mut outputs = vec![TxOutput { amount, to }];
        let change = total - amount - fee(inputs.len());
        if change > 0 {
            outputs.push(TxOutput { amount: change, to: home });
        }
        let tx = Transaction { version: TX_VERSION, height: 0, inputs, outputs, unlocks: vec![] };
        Ok(Draft { key, account, tx, parts: vec![] })
    }

    pub fn key(&self) -> Key {
        self.key
    }

    pub fn account(&self) -> &Account {
        &self.account
    }

    pub fn inputs(&self) -> &[OutPoint] {
        &self.tx.inputs
    }

    pub fn outputs(&self) -> &[TxOutput] {
        &self.tx.outputs
    }

    pub fn signatures(&self) -> usize {
        self.parts.len()
    }

    /// Beträge kommen immer aus der eigenen Kette, nie aus dem Entwurf.
    fn spent(&self, chain: &impl Funds) -> Result<Vec<TxOutput>, String> {
        let home = self.account.address();
        let coin = |at: &OutPoint| chain.utxo(at).map(|u| u.output).filter(|o| o.to == home);
        let spent = self.tx.inputs.iter().map(coin).collect::<Option<Vec<_>>>();
        spent.ok_or("Der Entwurf passt nicht zur Kette (schon bezahlt, oder deine Node ist nicht aktuell)".into())
    }

    pub fn fee(&self, chain: &impl Funds) -> Result<u64, String> {
        let total = |outputs: &[TxOutput]| outputs.iter().try_fold(0u64, |sum, o| sum.checked_add(o.amount));
        let fee = total(&self.spent(chain)?).zip(total(&self.tx.outputs)).and_then(|(i, o)| i.checked_sub(o));
        fee.ok_or("Der Entwurf gibt mehr aus als vorhanden".into())
    }

    /// Unterschreibt. Liefert die fertige Zahlung, sobald genug zusammen sind.
    pub fn sign(&mut self, chain: &impl Funds, wallet: &Wallet) -> Result<Option<Transaction>, String> {
        let (conditions, way) = (self.account.conditions(), self.key as usize);
        let spend = self.tx.spend(chain.params(), &self.spent(chain)?);
        if !self.parts.iter().all(|p| check_part(&conditions, way, p, &spend)) {
            return Err("Eine Unterschrift im Entwurf ist ungültig".into());
        }
        let key = if self.key == Key::Backup { wallet.shared_backup_key() } else { wallet.shared_key() };
        let mine = part(&conditions, way, &key, &spend)?;
        if self.parts.iter().any(|(i, _)| *i == mine.0) {
            return Err("Du hast schon unterschrieben, jetzt ist jemand anderes dran".into());
        }
        self.parts.push(mine);
        if self.parts.len() < usize::from(self.account.required) {
            return Ok(None);
        }
        let mut tx = self.tx.clone();
        tx.unlocks = vec![assemble(&conditions, way, &[], None, self.parts.clone())];
        Ok(Some(tx))
    }

    pub fn encode(&self) -> String {
        let mut b = vec![self.account.required, self.account.members.len() as u8];
        self.account.members.iter().for_each(|m| b.extend(m.to_bytes()));
        b.extend(self.tx.encode());
        b.push(self.parts.len() as u8);
        for (i, data) in &self.parts {
            b.push(*i);
            b.extend((data.len() as u32).to_le_bytes());
            b.extend(data);
        }
        format!("{}{}", HEADERS[self.key as usize].1, hex::encode(b))
    }

    pub fn decode(text: &str) -> Option<Self> {
        let (key, raw) = HEADERS.iter().find_map(|(key, header)| Some((*key, text.trim().strip_prefix(header)?)))?;
        let raw = hex::decode(raw).ok()?;
        let mut r = Reader::new(&raw);
        let (required, count) = (r.u8().ok()?, r.u8().ok()?);
        let members = (0..count).map(|_| Member::read(&mut r)).collect::<Result<_, _>>().ok()?;
        let account = Account::new(required, members)?;
        let tx = Transaction::read(&mut r).ok()?;
        let mut parts = vec![];
        for _ in 0..r.u8().ok()? {
            let i = r.u8().ok()?;
            let len = r.count(1).ok()?;
            parts.push((i, r.bytes(len).ok()?.to_vec()));
        }
        r.finish().ok()?;
        (tx.unlocks.is_empty() && !tx.inputs.is_empty()).then_some(Draft { key, account, tx, parts })
    }
}
