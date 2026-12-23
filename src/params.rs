//! Netzwerk- und Konsensparameter.

/// Hash des ersten Bitcoin-Blocks mit einer Uhrzeit ab `START`, so geschrieben, wie ihn jeder
/// Block-Explorer zeigt. Er steht im ersten Block des echten Netzes und beweist, dass vorher niemand
/// heimlich minen konnte. Solange hier `None` steht, gibt es das echte Netz noch nicht, und alles läuft
/// im Testnetz. Eintragen mit `tools/start.py`, am Tag des Starts und mit neuer Versionsnummer.
const BIRTH: Option<&str> = None;
/// Angekündigte Uhrzeit des Starts. Noch gibt es keine, denn vorher müssen Fremde alles geprüft haben. Bis
/// dahin steht hier der 1.1.2100 als Platzhalter, damit `tools/start.py` nichts eintragen kann.
pub const START: u64 = 4_102_444_800;

/// Kleinste Einheiten pro MRBLS.
pub const COIN: u64 = 100_000_000;
/// Mehr Coins wird es nie geben. Zugleich Obergrenze für jeden Betrag.
pub const MAX_MONEY: u64 = 50_000_000 * COIN;
/// So viele Blöcke lang (rund ein Tag) bleibt die Belohnung gleich.
pub const REWARD_EPOCH: u64 = 1440;
/// Jeder Block schüttet 1/2^23 des noch übrigen Vorrats aus. Das halbiert die
/// Belohnung etwa alle 11 Jahre, aber gleitend statt in Sprüngen.
const EMISSION_SHIFT: u32 = 23;

/// Eine Zahlung belegt wegen ML-DSA rund 5,5 kB, das ergibt etwa 180 pro Block.
pub const MAX_BLOCK_SIZE: usize = 1_000_000;
/// Um so viele offene Guthaben darf ein Block den Bestand höchstens vergrößern. Jede
/// Node muss alle aufheben, sonst könnte man sie billig mit Kleinstbeträgen fluten.
pub const MAX_NEW_COINS: usize = 1000;
/// Die ruhige Uhr: Fristen auf der Kette zählen nicht Blöcke, sondern ihre Schläge, und in vollen Zeiten
/// schlägt sie langsamer. Wollen sehr viele Kanäle auf einmal auf die Kette, etwa weil ein großer
/// Vermittler verschwunden ist, bekommt so jeder rechtzeitig seinen Platz, siehe `sim/rush.py`.
/// Ruhig ist es, solange der Median so vieler Blöcke nicht größer ist. Eine Mehrheit
/// braucht es nicht, um sie anzutreiben: Mit 20, 30 oder 40 % leeren Blöcken in vollen Zeiten geht sie rund 1,1, 1,5 und
/// 2,7-mal so schnell, siehe `sim/rush.py`. Schneller als ein Schlag je Block wird sie nie.
pub const CLOCK_WINDOW: usize = 11;
pub const CALM_SIZE: usize = MAX_BLOCK_SIZE / 4 * 3;
/// Mit jedem so vielten Block schlägt sie immer. Wer das Netz mit Absicht füllt, hält niemanden länger
/// als um dieses Vielfache auf.
pub const SLOWEST_CLOCK: u64 = 8;
/// So weit darf ein Block-Zeitstempel in der Zukunft liegen (Sekunden).
pub const MAX_FUTURE_SECS: u64 = 180;
/// Der Zeitstempel muss über dem Median so vieler Vorgänger liegen.
pub const MEDIAN_WINDOW: usize = 11;
/// Halbwertszeit der Schwierigkeitsanpassung in Sekunden, siehe `sim/difficulty.py`. Kürzer
/// hülfe einem Angreifer mit falschen Uhrzeiten, länger bliebe ein kleines Netz tagelang
/// langsam, nachdem ein sehr starker Miner wieder gegangen ist.
pub const HALF_LIFE: u64 = 2 * 3600;
/// So viele Blöcke lassen sich schnell zurücknehmen (rund 2 Tage). Für mehr wird
/// der Stand aus der Blockdatei neu aufgebaut.
pub const KEEP_UNDO: usize = 2880;

/// Der RandomX-Schlüssel wechselt alle `SEED_EPOCH` Blöcke, mit Vorlauf.
pub const SEED_EPOCH: u64 = 2048;
pub const SEED_LAG: u64 = 64;

/// Bremse gegen späte Umschreibungen, Werte aus `sim/reorg.py`. Ersetzt ein Zweig
/// mehr als `FREE_REORG` Blöcke, muss er erst eine Weile öffentlich vorne liegen.
/// Das ist kein Konsens: Danach gewinnt immer die Kette mit der meisten Arbeit. Von selbst zerfällt das Netz deshalb
/// nicht auf Dauer. Ist es aber einmal in zwei etwa gleich starke Hälften geteilt, kann eine Minderheit das tagelang
/// aufrechterhalten, indem sie immer auf der Seite mint, die gerade hinten liegt (gemessen am 27.12.2026).
pub const FREE_REORG: u64 = 10;
/// Wartezeit als Vielfaches der umgeschriebenen Zeit.
pub const REORG_WAIT_FACTOR: u64 = 3;
pub const MAX_REORG_WAIT: u64 = 24 * 3600;
/// Nach einem Neustart mindestens so lange. Die Node war nicht dabei und erfährt erst
/// jetzt, ob ihre eigene Kette inzwischen wieder vorne liegt.
pub const RESTART_WAIT: u64 = 600;
/// So lange nach einer Umschreibung raten wir zu mehr Geduld.
pub const UNREST: u64 = 24 * 3600;
/// Ab so vielen ersetzten Blöcken. Ein bis zwei kommen auch im normalen Betrieb vor.
pub const UNREST_DEPTH: u64 = 3;
/// Mit so viel mal mehr Arbeit gilt ein Zweig sofort. Das trifft Nodes, die eine Weile
/// allein gemint oder als Neuling eine falsche Kette bekommen haben und dann das echte Netz
/// finden. Wer mehr als `FREE_REORG` der ersetzten Blöcke selbst hat entstehen sehen, wartet
/// trotzdem: In einem kleinen Netz hat schon ein einzelner Server zehnfache Leistung.
pub const OVERWHELMING_WORK: u128 = 10;
/// Höchstens ein Block je so vielen Sekunden zählt als miterlebt. Sonst ließen sich einem
/// Neuling viele auf einmal unterschieben.
pub const WATCH_GAP: u64 = 30;
/// Und nur, wenn er nicht älter ist (Sekunden).
pub const WATCH_AGE: u64 = 600;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Params {
    pub name: &'static str,
    /// Geht in Genesis und jede Signatur ein: Transaktionen gelten nur in einem Netz.
    pub network_id: u32,
    /// Nummern früherer Netze. Wer von dort anruft, erfährt nur noch von der neuen Version, siehe `former`.
    pub former: &'static [u32],
    /// Aus diesem Netz nehmen die Wallets mit hierher, siehe `store::prepare`. Ins echte Netz niemand: Dort
    /// beginnt jeder mit einer neuen, deren Wörter nie zum Ausprobieren dienten.
    pub before: Option<&'static str>,
    pub address_prefix: &'static str,
    /// Muss der angekündigte Startzeitpunkt sein. Liegt er früher, kann der erste Miner Block 1
    /// zurückdatieren: Das Netz hält sich dann für verspätet und senkt die Schwierigkeit.
    pub genesis_time: u64,
    /// Steht im ersten Block und war vor `genesis_time` niemandem bekannt.
    pub birth: Option<[u8; 32]>,
    /// So viel Arbeit steckt mindestens in der echten Kette. Zeigt man einer neuen Node eine mit
    /// weniger, warnt sie und mint nicht. Kein Konsens und kein Kontrollpunkt: Es nennt keinen Block, und
    /// welche Kette gilt, entscheidet weiter die meiste Arbeit. Mit jeder Version nachziehen.
    pub min_work: u128,
    pub target_secs: u64,
    pub initial_difficulty: u64,
    pub min_difficulty: u64,
    pub fixed_difficulty: bool,
    pub coinbase_maturity: u64,
    pub default_port: u16,
    /// Wartezeit in Blöcken, wenn jemand einen Kanal allein schließt. So lange darf der andere
    /// offline sein, ohne etwas zu verlieren. Länger ist nicht einfach besser: Verstummt unterwegs
    /// jemand, liegt eine Zahlung gut das Dreifache fest. 0: In diesem Netz gibt es keine Kanäle.
    pub channel_delay: u32,
    /// Hier finden neue Nodes die ersten Adressen: Domains oder Onion-Adressen von Nodes
    /// verschiedener Leute, die sich nicht absprechen. Sie haben keine Sonderrechte, und wer
    /// schon genug andere kennt, fragt sie nicht.
    pub entries: &'static [&'static str],
    /// Vermittler für Sofortzahlungen, die jede Wallet kennt, siehe `instant::host`. Auch sie
    /// haben keine Sonderrechte: Jeder kann einer sein, und jeder darf andere nehmen.
    pub hosts: &'static [&'static str],
    /// Damit sind Hinweise auf neue Versionen unterschrieben und die Prüfsummen der Pakete,
    /// siehe `release` und `update`. Über Kette und Guthaben sagt der Schlüssel nichts.
    pub release_key: [u8; 32],
    /// Geht statt `network_id` in diese Unterschriften ein. Bleibt für immer die von `testnet2`: Die Programme von
    /// damals prüfen damit. Mit einer neuen Zahl könnte aus einem alten Netz niemand mehr mit einem Klick aktualisieren.
    pub release_id: u32,
    /// Hier liegen die fertigen Pakete, siehe `update`.
    pub downloads: &'static str,
}

impl Params {
    /// Das Netz, in dem Marbles ohne weitere Angaben läuft.
    pub fn usual() -> Self {
        BIRTH.map_or_else(Self::testnet, |b| Self::mainnet(read_birth(b)))
    }

    /// Das echte Netz.
    pub fn mainnet(birth: [u8; 32]) -> Self {
        Params {
            name: "mainnet",
            network_id: 0x4d42_4c01,
            former: &[0x4d42_5402, 0x4d42_5403],
            before: None,
            address_prefix: "marble",
            genesis_time: START,
            birth: Some(birth),
            min_work: 0,
            // Bei 30.000 Hashes/s kämen in der ersten Stunde rund 55 Blöcke, bei 300.000 rund 270.
            initial_difficulty: 2_000_000,
            // Dieselben Wallets wie im Testnetz. Nur die Prüfziffern am Ende gehören zum Netz.
            hosts: &[
                "node.marbles.nexus:17557+e1b8ba87719d6f46d1aa09560e3863572e7d3f68c60b4445a139ab25d14685e0845878d0",
                "5pvpryeuvw2tatr677x5qpfuvxwg4ee6nxzfl64rx4pechnk4pi5exad.onion:17557+e1b8ba87719d6f46d1aa09560e3863572e7d3f68c60b4445a139ab25d14685e0d758f869",
            ],
            ..Self::testnet()
        }
    }

    /// Öffentliches Testnetz. Coins darin haben keinen Wert. Die Zahl im Namen steigt mit jedem
    /// Neustart, so bekommt jedes Netz seinen eigenen Datenordner. Die Wallet kommt mit, siehe `before`.
    pub fn testnet() -> Self {
        Params {
            name: "testnet3",
            network_id: 0x4d42_5403,
            former: &[0x4d42_5402],
            before: Some("testnet2"),
            address_prefix: "tmarble",
            genesis_time: 1_798_272_600, // 2026-12-26 08:10 UTC
            birth: None,
            min_work: 0,
            target_secs: 60,
            initial_difficulty: 50_000,
            min_difficulty: 1_000,
            fixed_difficulty: false,
            coinbase_maturity: 100,
            default_port: 17555,
            channel_delay: 4_320,
            entries: &[
                "node.marbles.nexus",
                "5pvpryeuvw2tatr677x5qpfuvxwg4ee6nxzfl64rx4pechnk4pi5exad.onion",
            ],
            hosts: &[
                "node.marbles.nexus:17557+e1b8ba87719d6f46d1aa09560e3863572e7d3f68c60b4445a139ab25d14685e0ab7eaf3c",
                "5pvpryeuvw2tatr677x5qpfuvxwg4ee6nxzfl64rx4pechnk4pi5exad.onion:17557+e1b8ba87719d6f46d1aa09560e3863572e7d3f68c60b4445a139ab25d14685e04e382db3",
            ],
            release_key: [
                0x35, 0x4d, 0x4a, 0xef, 0xf2, 0xc0, 0x8e, 0x04, 0x6c, 0xd0, 0x7f, 0xc0, 0x53, 0x33, 0xa2, 0xe5,
                0xad, 0x6e, 0x04, 0xdf, 0xda, 0x84, 0x70, 0x09, 0xc7, 0xea, 0x2d, 0xec, 0x68, 0x22, 0x51, 0x45,
            ],
            release_id: 0x4d42_5402,
            downloads: "https://marbles.nexus/download",
        }
    }

    /// Lokales Netz zum Ausprobieren: Blöcke entstehen sofort.
    pub fn regtest() -> Self {
        Params {
            name: "regtest",
            network_id: 0x4d42_5203,
            former: &[0x4d42_5202],
            before: None,
            address_prefix: "rmarble",
            genesis_time: 1_797_897_600,
            birth: None,
            min_work: 0,
            target_secs: 60,
            initial_difficulty: 1,
            min_difficulty: 1,
            fixed_difficulty: true,
            coinbase_maturity: 5,
            default_port: 17556,
            channel_delay: 10,
            entries: &[],
            hosts: &[],
            // Gehört zu den Zahlen 7, 7, 7 …, damit Tests unterschreiben können.
            release_key: [
                0x53, 0xfb, 0x7e, 0x57, 0xbc, 0x8c, 0x44, 0x46, 0x86, 0x98, 0x2f, 0x40, 0xc3, 0xec, 0xd3, 0xb9,
                0x91, 0xb2, 0xf6, 0x08, 0xd1, 0xe9, 0x13, 0x3c, 0x9d, 0xeb, 0x79, 0x2c, 0x37, 0x22, 0xb6, 0xd6,
            ],
            release_id: 0x4d42_5202,
            downloads: "http://127.0.0.1:17558/download",
        }
    }

    pub fn by_name(name: &str) -> Option<Self> {
        match name {
            "mainnet" => BIRTH.map(|b| Self::mainnet(read_birth(b))),
            "testnet3" => Some(Self::testnet()),
            "regtest" => Some(Self::regtest()),
            _ => None,
        }
    }
}

fn read_birth(text: &str) -> [u8; 32] {
    let raw = hex::decode(text).expect("64 Hexziffern");
    raw.try_into().expect("64 Hexziffern")
}

/// Neu geschaffene Coins in einem Block. Genesis schafft nichts (kein Premine).
///
/// Verteilt wird immer nur aus dem Rest, deshalb ist `MAX_MONEY` nicht
/// überschreitbar. Nur Ganzzahlen: Jede Node muss exakt dasselbe ausrechnen.
pub fn block_reward(height: u64) -> u64 {
    if height == 0 {
        return 0;
    }
    let mut left = MAX_MONEY;
    for _ in 0..(height - 1) / REWARD_EPOCH {
        let reward = left >> EMISSION_SHIFT;
        if reward == 0 {
            return 0;
        }
        left -= reward * REWARD_EPOCH;
    }
    left >> EMISSION_SHIFT
}

/// Höhe des Blocks, dessen ID der RandomX-Schlüssel für `height` ist.
pub fn seed_height(height: u64) -> u64 {
    if height <= SEED_EPOCH + SEED_LAG {
        0
    } else {
        (height - SEED_LAG - 1) / SEED_EPOCH * SEED_EPOCH
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supply_never_exceeds_cap() {
        let (mut supply, mut last, mut epoch) = (0u64, u64::MAX, 0);
        loop {
            // Jeden 1000. Tag gegen die Konsensfunktion prüfen, dazwischen rechnen.
            let reward = (MAX_MONEY - supply) >> EMISSION_SHIFT;
            if epoch % 1000 == 0 || reward == 0 {
                assert_eq!(block_reward(epoch * REWARD_EPOCH + 1), reward);
                assert_eq!(block_reward((epoch + 1) * REWARD_EPOCH), reward);
            }
            assert!(reward <= last);
            if reward == 0 {
                break;
            }
            last = reward;
            supply += reward * REWARD_EPOCH;
            epoch += 1;
        }
        assert!(supply <= MAX_MONEY);
        assert!(supply > MAX_MONEY - COIN);
        assert_eq!(block_reward(0), 0);
        assert_eq!(block_reward(1), 596_046_447);
        assert_eq!(block_reward(u64::MAX), 0);
    }

    /// Fällt spätestens am Tag des Starts auf, bevor jemand das Programm bekommt.
    #[test]
    fn the_real_network_starts_on_time() {
        let params = Params::usual();
        assert_eq!(Params::by_name(params.name).as_ref(), Some(&params));
        assert_eq!(Params::by_name("mainnet").is_some(), BIRTH.is_some());
        if let Some(birth) = BIRTH {
            // Bitcoin-Hashes beginnen mit vielen Nullen.
            assert!(params.name == "mainnet" && birth.starts_with("0000000000000000") && read_birth(birth) != [0; 32]);
        }
        let main = Params::mainnet([7; 32]);
        assert!(main.birth.is_some() && !main.fixed_difficulty && main.initial_difficulty >= main.min_difficulty);
        for other in [Params::testnet(), Params::regtest()] {
            assert!(main.network_id != other.network_id && main.address_prefix != other.address_prefix && main.name != other.name);
        }
        // Wer noch im Testnetz ist, erfährt vom echten Netz und kann dorthin aktualisieren.
        let test = Params::testnet();
        assert!(main.former.contains(&test.network_id) && test.former.iter().all(|n| main.former.contains(n)));
        for p in [main, test, Params::regtest()] {
            assert!(!p.former.contains(&p.network_id));
            // 0.6.2 prüft jede Unterschrift mit dieser Zahl. Sie darf sich nie ändern.
            assert!(p.release_id == 0x4d42_5402 || p.name == "regtest");
        }
    }

    #[test]
    fn seed_changes_with_lag() {
        assert_eq!(seed_height(1), 0);
        assert_eq!(seed_height(2112), 0);
        assert_eq!(seed_height(2113), 2048);
        assert_eq!(seed_height(4160), 2048);
        assert_eq!(seed_height(4161), 4096);
    }
}
