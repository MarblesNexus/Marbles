//! Nachrichten zwischen Nodes und ihre Übertragung über TCP.
//!
//! Alles, was hier ankommt, kann von einem Angreifer stammen. Deshalb hat jede
//! Nachricht eine Obergrenze, die vor dem Lesen des Inhalts geprüft wird.

use crate::codec::{DecodeError, Reader};
use crate::coins::CoinsProof;
use crate::crypto::{Address, Hash, tagged_hash};
use crate::history::HistoryProof;
use crate::params::MAX_BLOCK_SIZE;
use crate::release::Release;
use crate::types::{Block, Header, TX_OVERHEAD, Transaction};
use std::io::{self, Read};
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::time::{Duration, Instant};

pub const PROTOCOL: u32 = 6;
/// Höchstzahl an IDs in einer Nachricht.
pub const MAX_IDS: usize = 500;
/// Höchstzahl an Block-Köpfen in einer Nachricht.
pub const MAX_HEADERS: usize = 200;
/// Höchstzahl gleichzeitig angefragter Blöcke pro Peer.
pub const MAX_BLOCK_REQUEST: usize = 8;
pub const MAX_ADDRS: usize = 100;
/// Höchstzahl an Adressen in einer Frage nach Guthaben.
pub const MAX_COIN_ADDRESSES: usize = 100;
const FRAME_HEADER: usize = 13;
const MAX_SMALL: usize = 110_000;
/// So lange darf eine angefangene Nachricht dauern. Länger warten wir auch auf keinen Block.
const MESSAGE_TIME: Duration = Duration::from_secs(120);
/// So viel Platz bekommt eine Nachricht auf einmal, mehr erst, wenn er gefüllt ist.
const PIECE: usize = 16_384;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hello {
    pub protocol: u32,
    pub genesis: Hash,
    pub height: u64,
    pub work: u128,
    /// Zufallszahl der Node, um Verbindungen zu sich selbst zu erkennen.
    pub nonce: u64,
    /// 0, wenn die Node keine Verbindungen annimmt.
    pub port: u16,
    /// Ab dieser Höhe kann die Node Blöcke mit Signaturen liefern.
    pub complete_from: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    Hello(Hello),
    Ping,
    GetAddrs,
    Addrs(Vec<SocketAddr>),
    /// "Was kommt in deiner Kette nach dem ersten dieser Blöcke, den du kennst?"
    Locate(Vec<Hash>),
    Headers(Vec<Header>),
    GetBlocks(Vec<Hash>),
    Block(Box<Block>),
    TxIds(Vec<Hash>),
    GetTxs(Vec<Hash>),
    Tx(Box<Transaction>),
    /// Wie `GetBlocks` für einen einzelnen Block, dessen Zahlungen wir wohl schon kennen.
    GetCompact(Hash),
    Compact(Box<Compact>),
    /// Zahlungen eines Blocks nach ihrer Position.
    GetBlockTxs(Hash, Vec<u32>),
    BlockTxs(Hash, Vec<Transaction>),
    /// Für leichte Wallets, siehe `light`: bis zu `count` Köpfe der besten Kette ab Höhe
    /// `from`, liegt sie zu hoch, die Spitze. Antwort: `Headers`.
    GetRange { from: u64, count: u32 },
    /// Welcher Block liegt unter `tip` auf Höhe `index`? Antwort: `Leaf`.
    GetLeaf { tip: Hash, index: u64 },
    /// In welchem Block unter `tip` überschreitet die Gesamtarbeit `work`?
    GetLeafAtWork { tip: Hash, work: u128 },
    /// `None`: `tip` gehört nicht (mehr) zur besten Kette, oder so einen Block gibt es nicht.
    Leaf(Option<Box<HistoryProof>>),
    /// Alle Guthaben dieser Adressen.
    GetCoins(Vec<Address>),
    /// Beweise für die ersten Adressen der Frage, so viele, wie hineinpassen. Sie gelten
    /// gegen den Fingerabdruck im Kopf `tip`, also für den Stand vor diesem Block.
    Coins { tip: Hash, proofs: Vec<CoinsProof> },
    /// Es gibt eine neue Version. Nur an Nodes, die danach gefragt haben, siehe `release`.
    Release(Box<Release>),
}

/// Block, der seine Zahlungen nur nennt. Nur die Coinbase kann niemand vorher kennen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Compact {
    pub header: Header,
    pub coinbase: Transaction,
    pub txids: Vec<Hash>,
}

impl Compact {
    /// `None`, wenn der Block nicht in eine kleine Nachricht passt.
    pub fn new(block: &Block) -> Option<Self> {
        let (coinbase, rest) = block.txs.split_first()?;
        let size = Header::LEN + coinbase.encode().len() + 4 + 32 * rest.len();
        (size <= MAX_SMALL).then(|| Compact {
            header: block.header.clone(),
            coinbase: coinbase.clone(),
            txids: rest.iter().map(Transaction::txid).collect(),
        })
    }
}

const BLOCK_KIND: u8 = 7;
const COMPACT_KIND: u8 = 12;
const BLOCK_TXS_KIND: u8 = 14;
const COINS_KIND: u8 = 20;

fn put_ids(b: &mut Vec<u8>, ids: &[Hash]) {
    b.extend((ids.len() as u32).to_le_bytes());
    ids.iter().for_each(|id| b.extend(id.0));
}

fn read_ids(r: &mut Reader, max: usize) -> Result<Vec<Hash>, DecodeError> {
    let n = r.count(32)?;
    if n > max {
        return Err(DecodeError);
    }
    (0..n).map(|_| Ok(Hash(r.array()?))).collect()
}

impl Message {
    fn payload(&self) -> (u8, Vec<u8>) {
        let mut b = Vec::new();
        let kind = match self {
            Message::Hello(h) => {
                b.extend(h.protocol.to_le_bytes());
                b.extend(h.genesis.0);
                b.extend(h.height.to_le_bytes());
                b.extend(h.work.to_le_bytes());
                b.extend(h.nonce.to_le_bytes());
                b.extend(h.port.to_le_bytes());
                b.extend(h.complete_from.to_le_bytes());
                0
            }
            Message::Ping => 1,
            Message::GetAddrs => 2,
            Message::Addrs(addrs) => {
                b.extend((addrs.len() as u32).to_le_bytes());
                for a in addrs {
                    let ip = match a.ip() {
                        IpAddr::V4(v4) => v4.to_ipv6_mapped(),
                        IpAddr::V6(v6) => v6,
                    };
                    b.extend(ip.octets());
                    b.extend(a.port().to_le_bytes());
                }
                3
            }
            Message::Locate(ids) => {
                put_ids(&mut b, ids);
                4
            }
            Message::Headers(headers) => {
                b.extend((headers.len() as u32).to_le_bytes());
                headers.iter().for_each(|h| b.extend(h.encode()));
                5
            }
            Message::GetBlocks(ids) => {
                put_ids(&mut b, ids);
                6
            }
            Message::Block(block) => {
                b = block.encode();
                BLOCK_KIND
            }
            Message::TxIds(ids) => {
                put_ids(&mut b, ids);
                8
            }
            Message::GetTxs(ids) => {
                put_ids(&mut b, ids);
                9
            }
            Message::Tx(tx) => {
                b = tx.encode();
                10
            }
            Message::GetCompact(id) => {
                b.extend(id.0);
                11
            }
            Message::Compact(c) => {
                b.extend(c.header.encode());
                b.extend(c.coinbase.encode());
                put_ids(&mut b, &c.txids);
                COMPACT_KIND
            }
            Message::GetBlockTxs(id, positions) => {
                b.extend(id.0);
                b.extend((positions.len() as u32).to_le_bytes());
                positions.iter().for_each(|p| b.extend(p.to_le_bytes()));
                13
            }
            Message::BlockTxs(id, txs) => {
                b.extend(id.0);
                b.extend((txs.len() as u32).to_le_bytes());
                txs.iter().for_each(|tx| b.extend(tx.encode()));
                BLOCK_TXS_KIND
            }
            Message::GetRange { from, count } => {
                b.extend(from.to_le_bytes());
                b.extend(count.to_le_bytes());
                15
            }
            Message::GetLeaf { tip, index } => {
                b.extend(tip.0);
                b.extend(index.to_le_bytes());
                16
            }
            Message::GetLeafAtWork { tip, work } => {
                b.extend(tip.0);
                b.extend(work.to_le_bytes());
                17
            }
            Message::Leaf(proof) => {
                if let Some(proof) = proof {
                    proof.write(&mut b);
                }
                18
            }
            Message::GetCoins(addresses) => {
                b.extend((addresses.len() as u32).to_le_bytes());
                addresses.iter().for_each(|a| b.extend(a.to_bytes()));
                19
            }
            Message::Coins { tip, proofs } => {
                b.extend(tip.0);
                b.extend((proofs.len() as u32).to_le_bytes());
                proofs.iter().for_each(|p| p.write(&mut b));
                COINS_KIND
            }
            Message::Release(release) => {
                b = release.encode();
                if release.urgent { 22 } else { 21 }
            }
        };
        (kind, b)
    }

    fn parse(kind: u8, data: &[u8]) -> Result<Self, DecodeError> {
        let mut r = Reader::new(data);
        let message = match kind {
            0 => Message::Hello(Hello {
                protocol: r.u32()?,
                genesis: Hash(r.array()?),
                height: r.u64()?,
                work: u128::from_le_bytes(r.array()?),
                nonce: r.u64()?,
                port: u16::from_le_bytes(r.array()?),
                complete_from: r.u64()?,
            }),
            1 => Message::Ping,
            2 => Message::GetAddrs,
            3 => {
                let n = r.count(18)?;
                if n > MAX_ADDRS {
                    return Err(DecodeError);
                }
                let mut addrs = Vec::with_capacity(n);
                for _ in 0..n {
                    let ip = IpAddr::V6(Ipv6Addr::from(r.array::<16>()?)).to_canonical();
                    addrs.push(SocketAddr::new(ip, u16::from_le_bytes(r.array()?)));
                }
                Message::Addrs(addrs)
            }
            4 => Message::Locate(read_ids(&mut r, MAX_IDS)?),
            5 => {
                let n = r.count(Header::LEN)?;
                if n > MAX_HEADERS {
                    return Err(DecodeError);
                }
                Message::Headers((0..n).map(|_| Header::read(&mut r)).collect::<Result<_, _>>()?)
            }
            6 => Message::GetBlocks(read_ids(&mut r, MAX_BLOCK_REQUEST)?),
            BLOCK_KIND => return Ok(Message::Block(Box::new(Block::decode(data)?))),
            8 => Message::TxIds(read_ids(&mut r, MAX_IDS)?),
            9 => Message::GetTxs(read_ids(&mut r, MAX_IDS)?),
            10 if data.len() >= TX_OVERHEAD => Message::Tx(Box::new(Transaction::read(&mut r)?)),
            11 => Message::GetCompact(Hash(r.array()?)),
            COMPACT_KIND => Message::Compact(Box::new(Compact {
                header: Header::read(&mut r)?,
                coinbase: Transaction::read(&mut r)?,
                txids: read_ids(&mut r, MAX_SMALL / 32)?,
            })),
            13 => {
                let id = Hash(r.array()?);
                let n = r.count(4)?;
                Message::GetBlockTxs(id, (0..n).map(|_| r.u32()).collect::<Result<_, _>>()?)
            }
            BLOCK_TXS_KIND => {
                let id = Hash(r.array()?);
                let n = r.count(TX_OVERHEAD)?;
                Message::BlockTxs(id, (0..n).map(|_| Transaction::read(&mut r)).collect::<Result<_, _>>()?)
            }
            15 => Message::GetRange { from: r.u64()?, count: r.u32()? },
            16 => Message::GetLeaf { tip: Hash(r.array()?), index: r.u64()? },
            17 => Message::GetLeafAtWork { tip: Hash(r.array()?), work: u128::from_le_bytes(r.array()?) },
            18 if data.is_empty() => Message::Leaf(None),
            18 => Message::Leaf(Some(Box::new(HistoryProof::read(&mut r)?))),
            19 => {
                let n = r.count(Address::LEN)?;
                if n > MAX_COIN_ADDRESSES {
                    return Err(DecodeError);
                }
                Message::GetCoins((0..n).map(|_| Ok(Address::from_bytes(r.array()?))).collect::<Result<_, _>>()?)
            }
            COINS_KIND => {
                let tip = Hash(r.array()?);
                let n = r.count(8)?;
                if n > MAX_COIN_ADDRESSES {
                    return Err(DecodeError);
                }
                Message::Coins { tip, proofs: (0..n).map(|_| CoinsProof::read(&mut r)).collect::<Result<_, _>>()? }
            }
            21 | 22 => Message::Release(Box::new(Release::read(&mut r, kind == 22)?)),
            _ => return Err(DecodeError),
        };
        r.finish()?;
        Ok(message)
    }

    /// Rahmen: Netz-ID, Art, Länge, Prüfsumme, Inhalt.
    pub fn frame(&self, network_id: u32) -> Vec<u8> {
        let (kind, data) = self.payload();
        let mut f = Vec::with_capacity(FRAME_HEADER + data.len());
        f.extend(network_id.to_le_bytes());
        f.push(kind);
        f.extend((data.len() as u32).to_le_bytes());
        f.extend(checksum(&data));
        f.extend(data);
        f
    }

    /// So viele Antworten mit Blockinhalt darf der andere darauf schicken, siehe `read_ordered`.
    pub fn orders(&self) -> usize {
        match self {
            Message::GetBlocks(ids) => ids.len(),
            Message::GetCompact(_) | Message::GetBlockTxs(..) => 1,
            _ => 0,
        }
    }

    pub fn read(from: &mut impl Read, network_id: u32) -> io::Result<Self> {
        Self::read_within(from, network_id, MESSAGE_TIME, || true)
    }

    /// `take` verbraucht eine Bestellung, `false`: Es gibt keine. Große Nachrichten nehmen wir nur auf Bestellung an.
    /// Sonst füllte jemand mit vielen Verbindungen, die alle ein Megabyte anfangen, den Speicher.
    pub fn read_ordered(from: &mut impl Read, network_id: u32, take: impl FnOnce() -> bool) -> io::Result<Self> {
        Self::read_within(from, network_id, MESSAGE_TIME, take)
    }

    fn read_within(from: &mut impl Read, network_id: u32, time: Duration, take: impl FnOnce() -> bool) -> io::Result<Self> {
        let bad = |why| io::Error::new(io::ErrorKind::InvalidData, why);
        let mut h = [0u8; FRAME_HEADER];
        from.read_exact(&mut h)?;
        if h[..4] != network_id.to_le_bytes() {
            return Err(bad("falsches Netz"));
        }
        let len = u32::from_le_bytes([h[5], h[6], h[7], h[8]]) as usize;
        let big = matches!(h[4], BLOCK_KIND | BLOCK_TXS_KIND | COINS_KIND);
        if len > if big { MAX_BLOCK_SIZE } else { MAX_SMALL } {
            return Err(bad("Nachricht zu groß"));
        }
        // Ein Block kommt auch in kurzer Form, dann ist die Bestellung ebenfalls erledigt.
        if (big || h[4] == COMPACT_KIND) && !take() && big {
            return Err(bad("nicht bestellt"));
        }
        let data = read_body(from, len, Instant::now() + time)?;
        if checksum(&data) != h[9..] {
            return Err(bad("Prüfsumme falsch"));
        }
        Message::parse(h[4], &data).map_err(|_| bad("Nachricht unlesbar"))
    }
}

/// Der Speicher wächst mit dem, was wirklich ankommt, und wer nur tröpfelt, wird nicht ewig bedient.
fn read_body(from: &mut impl Read, len: usize, until: Instant) -> io::Result<Vec<u8>> {
    let mut data = vec![];
    while data.len() < len {
        if Instant::now() >= until {
            return Err(io::ErrorKind::TimedOut.into());
        }
        let at = data.len();
        data.resize(len.min(at + PIECE), 0);
        let read = match from.read(&mut data[at..]) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => 0,
            Err(e) => return Err(e),
        };
        data.truncate(at + read);
    }
    Ok(data)
}

fn checksum(data: &[u8]) -> [u8; 4] {
    let h = tagged_hash("marbles/frame", &[data]);
    [h.0[0], h.0[1], h.0[2], h.0[3]]
}

/// Im öffentlichen Internet erreichbar? Sonst könnten Fremde unsere Node dazu
/// bringen, Geräte im Heimnetz anzuwählen.
pub fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            !(v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_multicast()
                || a == 0
                || a >= 240
                || (a == 100 && (64..128).contains(&b)))
        }
        IpAddr::V6(v6) => (v6.segments()[0] & 0xe000) == 0x2000,
    }
}

/// Was wir als einen einzelnen Teilnehmer zählen. Bei IPv6 bekommt jeder Anschluss
/// Trillionen Adressen, einzelne zu sperren wäre dort wirkungslos.
pub fn host(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(v6) => IpAddr::V6(Ipv6Addr::from_bits(v6.to_bits() >> 64 << 64)),
        v4 => v4,
    }
}

/// Netzbereich einer Adresse. Wer viele Adressen in einem Bereich mietet, soll
/// nicht alle unsere Verbindungen stellen können.
pub fn network_group(ip: IpAddr) -> Vec<u8> {
    match ip.to_canonical() {
        IpAddr::V4(v4) => v4.octets()[..2].to_vec(),
        IpAddr::V6(v6) => v6.octets()[..4].to_vec(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::params::Params;

    #[test]
    fn frames_roundtrip_and_reject_damage() {
        let net = Params::regtest().network_id;
        let ids = vec![Hash([1; 32]), Hash([2; 32])];
        let hello = Hello { protocol: 1, genesis: ids[0], height: 5, work: 1 << 90, nonce: 7, port: 9, complete_from: 3 };
        let genesis = Block::genesis(&Params::regtest());
        for m in [
            Message::Hello(hello),
            Message::Ping,
            Message::GetAddrs,
            Message::Addrs(vec!["1.2.3.4:5".parse().unwrap(), "[2001:db8::1]:6".parse().unwrap()]),
            Message::Locate(ids.clone()),
            Message::Headers(vec![]),
            Message::Headers(vec![genesis.header.clone(); 2]),
            Message::GetBlocks(ids.clone()),
            Message::TxIds(ids.clone()),
            Message::GetTxs(ids),
            Message::Tx(Box::new(genesis.txs[0].clone())),
            Message::GetCompact(Hash([3; 32])),
            Message::Compact(Box::new(Compact::new(&genesis).unwrap())),
            Message::GetBlockTxs(Hash([3; 32]), vec![1, 5]),
            Message::BlockTxs(Hash([3; 32]), genesis.txs.clone()),
            Message::GetRange { from: 7, count: 8 },
            Message::GetLeaf { tip: Hash([3; 32]), index: 4 },
            Message::GetLeafAtWork { tip: Hash([3; 32]), work: 1 << 80 },
            Message::Leaf(None),
            Message::Leaf(Some(Box::new(HistoryProof {
                index: 1, count: 2, id: Hash([4; 32]), work: 9, path: vec![Hash([5; 32])], peaks: vec![],
            }))),
            Message::GetCoins(vec![Address { version: 1, hash: [8; 32] }]),
            Message::Release(Box::new(crate::release::Release::sign(&Params::regtest(), &crate::crypto::KeyPair::slh_dsa(&[7; 32]), crate::release::Version([1, 2, 3]), false).unwrap())),
            Message::Release(Box::new(crate::release::Release::sign(&Params::regtest(), &crate::crypto::KeyPair::slh_dsa(&[7; 32]), crate::release::Version([1, 2, 3]), true).unwrap())),
            Message::Coins { tip: Hash([3; 32]), proofs: vec![CoinsProof { coins: vec![], path: vec![(3, Hash([6; 32]))] }] },
            Message::Block(Box::new(genesis)),
        ] {
            let f = m.frame(net);
            assert_eq!(Message::read(&mut &f[..], net).unwrap(), m);
            assert!(Message::read(&mut &f[..], net + 1).is_err());
            for i in 0..f.len() {
                let mut broken = f.clone();
                broken[i] ^= 0x80;
                if let Ok(read) = Message::read(&mut &broken[..], net) {
                    // Nur die Art ist nicht durch die Prüfsumme gedeckt.
                    assert!(i == 4 && read != m);
                }
            }
        }
    }

    #[test]
    fn limits_are_enforced() {
        let net = 1;
        let many = Message::GetBlocks(vec![Hash::default(); MAX_BLOCK_REQUEST + 1]).frame(net);
        assert!(Message::read(&mut &many[..], net).is_err());
        let mut huge = Message::Ping.frame(net);
        huge[5..9].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(
            Message::read(&mut &huge[..], net).unwrap_err().to_string(),
            "Nachricht zu groß"
        );
    }

    #[test]
    fn big_messages_need_an_order_and_dripping_ones_end() {
        let net = 1;
        let block = Message::Block(Box::new(Block::genesis(&Params::regtest())));
        let frame = block.frame(net);
        assert_eq!(Message::read_ordered(&mut &frame[..], net, || true).unwrap(), block);
        // Schon nach dem Rahmen ist Schluss, der Inhalt wird nicht mehr gelesen.
        let mut rest = &frame[..];
        assert_eq!(Message::read_ordered(&mut rest, net, || false).unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert_eq!(rest.len(), frame.len() - FRAME_HEADER);
        // Kleine brauchen keine.
        assert_eq!(Message::read_ordered(&mut &Message::Ping.frame(net)[..], net, || panic!()).unwrap(), Message::Ping);

        struct Drip<'a>(&'a [u8]);
        impl Read for Drip<'_> {
            fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
                std::thread::sleep(Duration::from_millis(2));
                let n = buffer.len().min(1);
                self.0.read(&mut buffer[..n])
            }
        }
        let slow = Message::TxIds(vec![Hash([1; 32]); 100]).frame(net);
        let end = Message::read_within(&mut Drip(&slow), net, Duration::from_millis(100), || true);
        assert_eq!(end.unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert!(Message::read_within(&mut Drip(&slow[..300]), net, MESSAGE_TIME, || true).is_err(), "bricht mittendrin ab");
    }

    #[test]
    fn one_ipv6_line_counts_as_one() {
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        assert_eq!(host(ip("2001:db8:1:2::1")), host(ip("2001:db8:1:2:ffff::9")));
        assert_ne!(host(ip("2001:db8:1:2::1")), host(ip("2001:db8:1:3::1")));
        assert_eq!(host(ip("::ffff:1.2.3.4")), ip("1.2.3.4"));
        assert_ne!(host(ip("1.2.3.4")), host(ip("1.2.3.5")));
    }

    #[test]
    fn private_addresses_are_not_public() {
        for ip in ["127.0.0.1", "192.168.0.1", "10.0.0.1", "100.64.0.1", "0.0.0.0", "::1", "fe80::1", "fd00::1", "::ffff:10.0.0.1"] {
            assert!(!is_public(ip.parse().unwrap()), "{ip}");
        }
        assert!(is_public("8.8.8.8".parse().unwrap()));
        assert!(is_public("2606:4700::1".parse().unwrap()));
    }
}
