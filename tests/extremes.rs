//! Extremwerte in jedem Feld, von einer Node, die das Opfer selbst angerufen hat. Ihr glaubt es mehr als Fremden.
//! Eine eigene Datei, weil auch Abstürze in Nebenthreads zählen, und die sieht nur, wer den ganzen Prozess belauscht.

use marbles::chain::Chain;
use marbles::crypto::tagged_hash;
use marbles::dial::Links;
use marbles::net::{Compact, Hello, Message, PROTOCOL};
use marbles::node::{Config, spawn};
use marbles::params::Params;
use marbles::pow::TestPow;
use marbles::types::{Block, Header};
use marbles::wallet::{Wallet, WalletFile};
use std::io::Write;
use std::net::{TcpListener, TcpStream};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

mod common;
use common::{Dice, rounds};

static PANICS: Mutex<Vec<String>> = Mutex::new(Vec::new());

const ODD: [u64; 12] =
    [0, 1, 2, 60, 1 << 32, u32::MAX as u64, i64::MAX as u64 - 1, i64::MAX as u64, 1 << 63, (1 << 63) + 1, u64::MAX - 1, u64::MAX];
/// So viele Blöcke der echten Kette bekommt das Opfer zuerst. Danach folgt der verbogene.
const GOOD: usize = 3;
const FIELDS: usize = 6;

fn odd(dice: &mut Dice) -> u64 {
    ODD[dice.roll(ODD.len())]
}

fn change(block: &mut Block, field: usize, value: u64) {
    let Header { time, height, clock, difficulty, nonce, .. } = &mut block.header;
    match field {
        0 => *time = value,
        1 => *height = value,
        2 => *clock = value,
        3 => *difficulty = value,
        4 => *nonce = value,
        _ => {
            block.txs[0].outputs[0].amount = value;
            block.header.merkle = Block::merkle_of(&block.txs);
        }
    }
}

/// Ändert ein Stück einer fertigen Nachricht, die Prüfsumme stimmt danach wieder.
fn bend(frame: &[u8], dice: &mut Dice) -> Vec<u8> {
    let mut data = frame[13..].to_vec();
    let at = dice.roll(data.len() - 7);
    data[at..at + 8].copy_from_slice(&odd(dice).to_le_bytes());
    [&frame[..9], &tagged_hash("marbles/frame", &[&data]).0[..4], &data].concat()
}

fn called(trap: &TcpListener) -> TcpStream {
    for _ in 0..1000 {
        if let Ok((s, _)) = trap.accept() {
            s.set_nonblocking(false).unwrap();
            return s;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("kein Anruf");
}

struct World {
    net: u32,
    chain: Vec<Block>,
}

impl World {
    /// Eine frische Node ruft uns an, übernimmt drei Blöcke und bekommt dann diese Nachrichten. Nach dem ersten Verstoß
    /// legt sie auf und sperrt uns, deshalb für jeden Fall eine neue. Liefert, ob sie danach noch lebt.
    fn attack(&self, name: &str, hello: (u64, u128, u64), messages: &[Vec<u8>]) -> bool {
        let dir = std::env::temp_dir().join(format!("marbles-extreme-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        WalletFile::create(&dir.join("wallet.txt"), "nur zum Testen").unwrap();
        let trap = TcpListener::bind("127.0.0.1:0").unwrap();
        trap.set_nonblocking(true).unwrap();
        let node = spawn(Config {
            params: Params::regtest(),
            dir: dir.clone(),
            listen: None,
            onion: None,
            links: Links::to(&[trap.local_addr().unwrap()]),
            max_peers: 64,
            public: false,
            mine: None,
            tor: None,
            make_pow: || Box::new(TestPow),
            prune: false,
            verbose: false,
        })
        .unwrap();
        let mut s = called(&trap);
        let (height, work, complete_from) = hello;
        let genesis = self.chain[0].header.prev;
        s.write_all(&Message::Hello(Hello { protocol: PROTOCOL, genesis, height, work, nonce: 77, port: 1, complete_from }).frame(self.net)).unwrap();
        s.write_all(&Message::Headers(self.chain[..GOOD].iter().map(|b| b.header.clone()).collect()).frame(self.net)).unwrap();
        // Erst liefern, was sie bestellt.
        let mut left = GOOD;
        s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        while left > 0 && complete_from == 0 {
            let wanted = match Message::read(&mut s, self.net).expect("bis hier war alles in Ordnung") {
                Message::GetBlocks(ids) => ids,
                Message::GetCompact(id) => vec![id],
                _ => continue,
            };
            for id in wanted {
                let block = self.chain.iter().find(|b| b.header.id() == id).unwrap();
                s.write_all(&Message::Block(Box::new(block.clone())).frame(self.net)).unwrap();
                left -= 1;
            }
        }
        let mut drain = s.try_clone().unwrap();
        let reader = std::thread::spawn(move || {
            // Bis sie auflegt oder unsere Schlussfrage beantwortet hat.
            let (net, mut answers) = (Params::regtest().network_id, 0);
            while let Ok(message) = Message::read(&mut drain, net) {
                answers += usize::from(matches!(&message, Message::Headers(h) if h.first().is_some_and(|h| h.height == 0)));
                if answers == 1 {
                    break;
                }
            }
        });
        let last = Message::GetRange { from: 0, count: 1 }.frame(self.net);
        for frame in messages.iter().chain([&last]) {
            if s.write_all(frame).is_err() {
                break;
            }
        }
        reader.join().unwrap();
        let alive = node.command("status").is_ok();
        drop(node);
        let _ = std::fs::remove_dir_all(&dir);
        alive
    }

    /// Jeder Wert in jedem Feld, als Kopf und als Block.
    fn case(&self, n: usize) -> bool {
        let mut block = self.chain[GOOD].clone();
        change(&mut block, n / ODD.len(), ODD[n % ODD.len()]);
        let compact = Message::Compact(Box::new(Compact::new(&block).unwrap()));
        let all = [Message::Headers(vec![block.header.clone()]), compact, Message::Block(Box::new(block))];
        self.attack(&format!("fest-{n}"), (12, 1 << 40, 0), &all.map(|m| m.frame(self.net)))
    }

    fn random(&self, n: usize) -> bool {
        let mut dice = Dice::new("extreme", n);
        let hello = match dice.roll(3) {
            0 => (odd(&mut dice), u128::from(odd(&mut dice)) * u128::from(odd(&mut dice)), odd(&mut dice)),
            _ => (12, 1 << 40, 0),
        };
        let ids: Vec<_> = self.chain.iter().map(|b| b.header.id()).collect();
        let to = self.chain[0].txs[0].outputs[0].to;
        let messages = (0..12).map(|_| {
            let mut block = self.chain[GOOD].clone();
            for _ in 0..dice.roll(3) {
                change(&mut block, dice.roll(FIELDS), odd(&mut dice));
            }
            let message = match dice.roll(12) {
                0 | 1 => Message::Headers(vec![block.header]),
                2 => Message::Headers(vec![]),
                3 => Message::Headers(self.chain[GOOD..].iter().map(|b| b.header.clone()).collect()),
                4 | 5 => Message::GetRange { from: odd(&mut dice).max(1), count: odd(&mut dice) as u32 },
                6 | 7 => Message::GetLeaf { tip: ids[GOOD - 1], index: odd(&mut dice) },
                8 => Message::GetLeafAtWork { tip: ids[dice.roll(GOOD)], work: u128::from(odd(&mut dice)) * u128::from(odd(&mut dice)) },
                9 => Message::GetBlockTxs(ids[dice.roll(GOOD)], vec![odd(&mut dice) as u32]),
                10 => Message::Locate(ids.clone()),
                _ => Message::GetCoins(vec![to]),
            };
            let frame = message.frame(self.net);
            if dice.roll(4) == 0 && frame.len() > 21 { bend(&frame, &mut dice) } else { frame }
        });
        let messages: Vec<_> = messages.collect();
        self.attack(&format!("zufall-{n}"), hello, &messages)
    }
}

#[test]
fn extreme_values_never_stop_the_node() {
    std::panic::set_hook(Box::new(|info| {
        eprintln!("{info}");
        PANICS.lock().unwrap().push(info.to_string());
    }));
    let to = Wallet::from_seed(&[1; 32]).address();
    let mut chain = Chain::new(Params::regtest(), Box::new(TestPow));
    let blocks = (0..12).map(|_| {
        let block = chain.template(vec![], 0, to, 1);
        chain.accept(block.clone(), u64::MAX / 2).unwrap();
        block
    });
    let world = World { net: Params::regtest().network_id, chain: blocks.collect() };
    let fixed = FIELDS * ODD.len();
    let (next, all) = (AtomicUsize::new(0), fixed + rounds(100));
    let dead = Mutex::new(vec![]);
    std::thread::scope(|s| {
        for _ in 0..8 {
            s.spawn(|| {
                while let n = next.fetch_add(1, Ordering::Relaxed)
                    && n < all
                {
                    if !(if n < fixed { world.case(n) } else { world.random(n - fixed) }) {
                        dead.lock().unwrap().push(n);
                    }
                }
            });
        }
    });
    // Nicht festhalten: Scheitert die Prüfung, schreibt sie selbst noch hinein.
    let panics = std::mem::take(&mut *PANICS.lock().unwrap());
    let dead = dead.into_inner().unwrap();
    assert!(panics.is_empty() && dead.is_empty(), "beendet in {dead:?}: {panics:#?}");
}
