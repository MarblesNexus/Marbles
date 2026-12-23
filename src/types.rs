//! Transaktionen und Blöcke.

use crate::codec::{DecodeError, Reader};
use crate::conditions::Spend;
use crate::crypto::{Address, Hash, merkle_root, tagged_hash};
use crate::params::{Params, SLOWEST_CLOCK};

pub const TX_VERSION: u32 = 1;
/// Nummer des Blockformats, steht im untersten Byte der Version. Die übrigen 24 Bits
/// sind frei: Damit melden Miner später, dass sie für eine neue Regel bereit sind.
pub const BLOCK_VERSION: u32 = 1;
pub const BLOCK_VERSION_MASK: u32 = 0xff;
/// Bytes pro Input. Die Freigabe kommt je Adresse nur einmal dazu.
pub const INPUT_SIZE: usize = 36;
/// Bytes pro Output: Betrag und Adresse.
pub const OUTPUT_SIZE: usize = 8 + Address::LEN;
/// Version, Höhe und die drei Anzahlen.
pub const TX_OVERHEAD: usize = 24;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct OutPoint {
    pub txid: Hash,
    pub index: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TxOutput {
    pub amount: u64,
    pub to: Address,
}

impl TxOutput {
    pub(crate) fn put(&self, b: &mut Vec<u8>) {
        b.extend(self.amount.to_le_bytes());
        b.extend(self.to.to_bytes());
    }

    pub(crate) fn read(r: &mut Reader) -> Result<Self, DecodeError> {
        Ok(TxOutput { amount: r.u64()?, to: Address::from_bytes(r.array()?) })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transaction {
    pub version: u32,
    /// Coinbase: Blockhöhe (macht ihre ID eindeutig). Sonst immer 0.
    pub height: u64,
    /// Ausgegebene Guthaben.
    pub inputs: Vec<OutPoint>,
    pub outputs: Vec<TxOutput>,
    /// Eine Freigabe je beteiligter Adresse, in der Reihenfolge ihres ersten
    /// Auftretens in `inputs`. Inhalt siehe `conditions`.
    pub unlocks: Vec<Vec<u8>>,
}

impl Transaction {
    pub fn coinbase(height: u64, amount: u64, to: Address) -> Self {
        let outputs = if amount == 0 { vec![] } else { vec![TxOutput { amount, to }] };
        Transaction { version: TX_VERSION, height, inputs: vec![], outputs, unlocks: vec![] }
    }

    pub fn is_coinbase(&self) -> bool {
        self.inputs.is_empty()
    }

    /// Alles außer den Freigaben.
    pub(crate) fn body(&self) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend(self.version.to_le_bytes());
        b.extend(self.height.to_le_bytes());
        b.extend((self.inputs.len() as u32).to_le_bytes());
        for i in &self.inputs {
            b.extend(i.txid.0);
            b.extend(i.index.to_le_bytes());
        }
        b.extend((self.outputs.len() as u32).to_le_bytes());
        self.outputs.iter().for_each(|o| o.put(&mut b));
        b
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut b = self.body();
        b.extend(self.witness());
        b
    }

    pub fn read(r: &mut Reader) -> Result<Self, DecodeError> {
        let mut tx = Self::read_body(r)?;
        tx.unlocks = Self::read_unlocks(r)?;
        Ok(tx)
    }

    pub(crate) fn read_body(r: &mut Reader) -> Result<Self, DecodeError> {
        let (version, height) = (r.u32()?, r.u64()?);
        let mut inputs = Vec::new();
        for _ in 0..r.count(INPUT_SIZE)? {
            inputs.push(OutPoint { txid: Hash(r.array()?), index: r.u32()? });
        }
        let mut outputs = Vec::new();
        for _ in 0..r.count(OUTPUT_SIZE)? {
            outputs.push(TxOutput::read(r)?);
        }
        Ok(Transaction { version, height, inputs, outputs, unlocks: vec![] })
    }

    pub(crate) fn read_unlocks(r: &mut Reader) -> Result<Vec<Vec<u8>>, DecodeError> {
        let mut unlocks = Vec::new();
        for _ in 0..r.count(4)? {
            let len = r.count(1)?;
            unlocks.push(r.bytes(len)?.to_vec());
        }
        Ok(unlocks)
    }

    /// ID ohne Signaturen: Niemand kann sie nachträglich verändern.
    pub fn txid(&self) -> Hash {
        tagged_hash("marbles/txid", &[&self.body()])
    }

    pub(crate) fn witness(&self) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend((self.unlocks.len() as u32).to_le_bytes());
        for u in &self.unlocks {
            b.extend((u.len() as u32).to_le_bytes());
            b.extend(u);
        }
        b
    }

    /// Hash über Inhalt und Signaturen, darauf baut die Merkle-Root auf. Beide Teile
    /// sind getrennt gehasht: Wer alte Signaturen löscht und nur ihren Hash behält,
    /// kann den Inhalt weiter gegen den Block-Kopf prüfen.
    pub fn full_hash(&self) -> Hash {
        self.full_hash_with(&self.witness_hash())
    }

    pub fn witness_hash(&self) -> Hash {
        tagged_hash("marbles/tx-witness", &[&self.witness()])
    }

    /// Wie `full_hash`, wenn von den Freigaben nur noch der Hash da ist.
    pub fn full_hash_with(&self, witness: &Hash) -> Hash {
        tagged_hash("marbles/tx-full", &[&self.txid().0, &witness.0])
    }

    /// Was die Freigaben unterschreiben. `spent` sind die Outputs aller Inputs.
    pub fn spend(&self, params: &Params, spent: &[TxOutput]) -> Spend {
        let mut coins = Vec::with_capacity(spent.len() * OUTPUT_SIZE);
        for o in spent {
            coins.extend(o.amount.to_le_bytes());
            coins.extend(o.to.to_bytes());
        }
        Spend {
            network_id: params.network_id,
            txid: self.txid(),
            coins: tagged_hash("marbles/spent-coins", &[&coins]),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    pub version: u32,
    pub height: u64,
    /// Stand der ruhigen Uhr nach diesem Block, siehe `params::CLOCK_WINDOW`. Nie mehr als die Höhe.
    pub clock: u64,
    pub prev: Hash,
    pub merkle: Hash,
    /// Fingerabdruck aller Vorgänger samt ihrer Arbeit, siehe `history`.
    pub history: Hash,
    /// Fingerabdruck aller offenen Guthaben VOR diesem Block, siehe `coins`.
    pub coins: Hash,
    pub time: u64,
    pub difficulty: u64,
    pub nonce: u64,
}

impl Header {
    pub const LEN: usize = 172;

    pub fn encode(&self) -> Vec<u8> {
        let mut b = Vec::with_capacity(Self::LEN);
        b.extend(self.version.to_le_bytes());
        b.extend(self.height.to_le_bytes());
        b.extend(self.clock.to_le_bytes());
        b.extend(self.prev.0);
        b.extend(self.merkle.0);
        b.extend(self.history.0);
        b.extend(self.coins.0);
        b.extend(self.time.to_le_bytes());
        b.extend(self.difficulty.to_le_bytes());
        b.extend(self.nonce.to_le_bytes());
        b
    }

    pub fn read(r: &mut Reader) -> Result<Self, DecodeError> {
        Ok(Header {
            version: r.u32()?,
            height: r.u64()?,
            clock: r.u64()?,
            prev: Hash(r.array()?),
            merkle: Hash(r.array()?),
            history: Hash(r.array()?),
            coins: Hash(r.array()?),
            time: r.u64()?,
            difficulty: r.u64()?,
            nonce: r.u64()?,
        })
    }

    pub fn id(&self) -> Hash {
        tagged_hash("marbles/block", &[&self.encode()])
    }

    /// Kann die Uhr nach `parent` so stehen? Ob sie wirklich schlagen durfte, zeigt erst der Inhalt.
    pub fn clock_follows(&self, parent: &Header) -> bool {
        let ticked = parent.clock.checked_add(1) == Some(self.clock);
        ticked || self.clock == parent.clock && !self.height.is_multiple_of(SLOWEST_CLOCK)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block {
    pub header: Header,
    pub txs: Vec<Transaction>,
}

impl Block {
    pub fn genesis(params: &Params) -> Self {
        let txs = vec![Transaction { version: TX_VERSION, height: 0, inputs: vec![], outputs: vec![], unlocks: vec![] }];
        let header = Header {
            version: BLOCK_VERSION,
            height: 0,
            clock: 0,
            // Ein Netz ohne `birth` hat denselben ersten Block wie vor dessen Einführung.
            prev: tagged_hash("marbles/genesis", &[&params.network_id.to_le_bytes()[..], params.birth.as_ref().map_or(&[], |b| b)]),
            merkle: Self::merkle_of(&txs),
            history: Hash::default(),
            coins: Hash::default(),
            time: params.genesis_time,
            difficulty: 1,
            nonce: 0,
        };
        Block { header, txs }
    }

    pub fn merkle_of(txs: &[Transaction]) -> Hash {
        merkle_root(&txs.iter().map(Transaction::full_hash).collect::<Vec<_>>())
    }

    /// Merkle-Root aus dem Inhalt und den Hashes der Freigaben.
    pub fn merkle_with(&self, witness: &[Hash]) -> Hash {
        let leaves = self.txs.iter().zip(witness).map(|(tx, w)| tx.full_hash_with(w));
        merkle_root(&leaves.collect::<Vec<_>>())
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut b = self.header.encode();
        b.extend((self.txs.len() as u32).to_le_bytes());
        for tx in &self.txs {
            b.extend(tx.encode());
        }
        b
    }

    pub fn decode(data: &[u8]) -> Result<Self, DecodeError> {
        let mut r = Reader::new(data);
        let header = Header::read(&mut r)?;
        let mut txs = Vec::new();
        for _ in 0..r.count(TX_OVERHEAD)? {
            txs.push(Transaction::read(&mut r)?);
        }
        r.finish()?;
        Ok(Block { header, txs })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn block_roundtrip_and_strict_decoding() {
        let mut block = Block::genesis(&Params::testnet());
        block.txs.push(Transaction {
            version: 1,
            height: 0,
            inputs: vec![OutPoint { txid: Hash([3; 32]), index: 9 }],
            outputs: vec![TxOutput { amount: 1, to: Address { version: 7, hash: [6; 32] } }],
            unlocks: vec![vec![], vec![4; 70]],
        });
        let mut data = block.encode();
        assert_eq!(block.header.encode().len(), Header::LEN);
        assert_eq!(Block::decode(&data).unwrap(), block);
        for len in 0..data.len() {
            assert!(Block::decode(&data[..len]).is_err());
        }
        data.push(0);
        assert!(Block::decode(&data).is_err());
    }

    #[test]
    fn networks_have_different_genesis() {
        assert_ne!(
            Block::genesis(&Params::testnet()).header.id(),
            Block::genesis(&Params::regtest()).header.id()
        );
        // Sonst könnte jemand vor dem Start minen.
        let real = |birth| Block::genesis(&Params::mainnet(birth)).header.id();
        assert_ne!(real([1; 32]), real([2; 32]));
        // Daran darf sich nie etwas ändern.
        assert_eq!(Block::genesis(&Params::testnet()).header.id().to_string(), "2bd0f0905a63f432b15b33b5e737dd02be563df6443f8f715f93f821346b00b5");
    }
}
