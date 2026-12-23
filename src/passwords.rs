//! Taugt ein neues Passwort? Es schützt die Wallet-Datei, wenn jemand sie stiehlt. Dann
//! kann er in Ruhe raten, und er fängt mit genau dem an, was hier abgelehnt wird.

pub const MIN_PASSWORD: usize = 10;

/// Anfänge und Kerne beliebter Passwörter, klein geschrieben.
const POPULAR: [&str; 60] = [
    "password", "passwort", "passw0rt", "passw0rd", "kennwort", "geheim", "secret", "admin", "administrator", "hallo",
    "welcome", "willkommen", "qwertz", "qwerty", "asdfgh", "yxcvbn", "zxcvbn", "qwertzuiop", "qwertyuiop", "letmein",
    "iloveyou", "ichliebedich", "schatz", "schatzi", "sonne", "sommer", "winter", "fruehling", "frühling", "herbst",
    "fussball", "fußball", "football", "baseball", "dragon", "monkey", "master", "shadow", "superman", "batman",
    "princess", "prinzessin", "sunshine", "michael", "daniel", "thomas", "andreas", "alexander", "berlin", "hamburg",
    "muenchen", "münchen", "deutschland", "bitcoin", "marbles", "murmel", "murmeln", "wallet", "crypto", "computer",
];

/// `Err` mit einem Satz für den Benutzer.
pub fn check(password: &str) -> Result<(), String> {
    let count = password.chars().count();
    if count < MIN_PASSWORD {
        let left = MIN_PASSWORD - count;
        return Err(format!("Noch {left} Zeichen. Am besten sind drei oder vier zufällige Wörter"));
    }
    let lower: Vec<char> = password.to_lowercase().chars().collect();
    let weak = |why: &str| Err(format!("{why} Nimm lieber drei oder vier zufällige Wörter"));

    let mut different = lower.clone();
    different.sort_unstable();
    different.dedup();
    if different.len() < 5 {
        return weak("Das wiederholt sich zu oft.");
    }
    // Ziffern allein sind mit einer Grafikkarte schnell durchprobiert.
    if lower.iter().all(|c| !c.is_alphabetic()) && count < 20 {
        return weak("Nur Zahlen sind zu leicht zu erraten.");
    }
    // abcdef, 987654, qwertz: Schritte zum Nachbarn zählen nicht als eigene Zeichen.
    let rows = ["1234567890", "qwertzuiopü", "qwertyuiop", "asdfghjklöä", "yxcvbnm", "zxcvbnm"].map(|r| r.chars().collect::<Vec<_>>());
    let beside = |a: char, b: char| {
        (a as i64 - b as i64).abs() <= 1
            || rows.iter().any(|r| r.windows(2).any(|w| (w[0], w[1]) == (a, b) || (w[1], w[0]) == (a, b)))
    };
    let jumps = lower.windows(2).filter(|w| !beside(w[0], w[1])).count();
    if jumps < 5 {
        return weak("Das ist eine einfache Reihe auf der Tastatur.");
    }
    // Was bleibt, wenn man beliebte Wörter wegnimmt, muss für sich allein tragen.
    let mut rest: String = lower.iter().collect();
    let mut popular = POPULAR;
    popular.sort_by_key(|w| std::cmp::Reverse(w.len()));
    for word in popular {
        rest = rest.replace(word, "");
    }
    let letters = rest.chars().filter(|c| c.is_alphabetic()).count();
    if rest.chars().count() < count && letters < 6 {
        return weak("Das steht auf jeder Liste beliebter Passwörter.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::check;

    #[test]
    fn popular_passwords_are_refused_and_good_ones_pass() {
        for bad in [
            "", "kurz", "neun9neun", "1234567890", "0987654321", "20162017201820", "aaaaaaaaaaaa", "abababababab",
            "Passwort123", "Passwort2026!", "qwertzuiop", "QWERTZ123456", "abcdefghijkl", "Sommer2026!!", "MarblesWallet1",
            "geheim-geheim", "hallohallo1!", "Schatz.1987.",
        ] {
            assert!(check(bad).is_err(), "{bad}");
        }
        for good in [
            "nur zum Testen", "lampe tiger wolke rad", "Kx9#vLq2mPz!", "richtig langes pferd", "blauersonnenschirmimregal",
            "geheim ist nur der dackel", "зима близко 42",
        ] {
            assert_eq!(check(good), Ok(()), "{good}");
        }
    }
}
