//! Auskunft für Apps aus einem früheren Netz.
//!
//! Beginnt ein Netz neu, rufen die alten Apps weiter dieselben Einstiegs-Nodes an und passen dort nicht mehr dazu. Statt
//! nur aufzulegen, sagen wir ihnen, dass es eine neue Version gibt. Mehr nicht: Blöcke und Zahlungen tauschen
//! wir mit ihnen nicht aus, und von der übrigen Node bekommt dieses Gespräch nichts mit.

use crate::net::{Hello, Message};
use crate::release::{Newest, Version, newer};
use std::io::{self, BufRead, ErrorKind, Write};

/// So viele Nachrichten hören wir uns an. Bis zur Frage nach der Version sind es keine fünf.
const PATIENCE: usize = 20;
/// Und so viele Bytes. Eine alte App braucht ein paar tausend, Blöcke nimmt hier niemand an.
const MOST: u64 = 200_000;

/// Kommt der Anrufer aus einem früheren Netz? Dessen Nummer steht vor jeder Nachricht.
pub fn network(caller: &mut impl BufRead, former: &[u32]) -> Option<u32> {
    let start = *caller.fill_buf().ok()?.first_chunk()?;
    former.iter().copied().find(|n| n.to_le_bytes() == start)
}

/// Redet mit ihm, bis er auflegt oder es zu lange dauert. `newest`: die neuesten Versionen, von denen wir wissen.
pub fn answer(caller: impl io::Read, mut to: impl Write, network: u32, newest: &Newest) -> io::Result<()> {
    let mut nonce = [0; 8];
    getrandom::fill(&mut nonce).map_err(|e| io::Error::other(e.to_string()))?;
    let (nonce, mut caller) = (u64::from_le_bytes(nonce), caller.take(MOST));
    for _ in 0..PATIENCE {
        let answer = match Message::read(&mut caller, network) {
            // Seine Kette haben wir nicht, sonst legte er aber gleich auf. Mit Höhe 0 fragt er auch nicht danach.
            Ok(Message::Hello(his)) => Message::Hello(Hello { height: 0, work: 0, nonce, port: 0, complete_from: u64::MAX, ..his }),
            Ok(Message::GetLeaf { tip, index }) if let Some((known, urgent)) = Version::asked(&tip, index) => {
                newer(newest, known, urgent).map_or(Message::Leaf(None), |r| Message::Release(Box::new(r.clone())))
            }
            Ok(_) => continue,
            // Manche Nachricht sah damals anders aus.
            Err(e) if e.kind() == ErrorKind::InvalidData => continue,
            Err(e) => return Err(e),
        };
        to.write_all(&answer.frame(network))?;
    }
    Ok(())
}
