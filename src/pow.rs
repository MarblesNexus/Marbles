//! Proof-of-Work mit unserer RandomX-Variante (siehe `vendor/README.md`).

use crate::crypto::{Hash, tagged_hash};
use randomx_rs::{RandomXCache, RandomXDataset, RandomXFlag, RandomXVM};
use std::cell::RefCell;

/// Eingabe für einen Arbeitsnachweis: RandomX-Schlüssel und Block-Kopf.
pub type PowInput = (Hash, Vec<u8>);

pub trait Pow {
    /// Liefert die Hashes in der Reihenfolge der Eingaben.
    fn hash_all(&self, inputs: &[PowInput]) -> Result<Vec<Hash>, String>;
}

/// So viele Arbeitsnachweise stimmen, bevor der erste falsche kommt. Rechnet in wachsenden
/// Gruppen: Wer erfundene schickt, kostet uns kaum mehr als einen einzigen.
pub fn count_good(pow: &dyn Pow, inputs: &[PowInput], is_good: impl Fn(usize, &Hash) -> bool) -> Result<usize, String> {
    let (mut done, mut group) = (0, 1);
    while done < inputs.len() {
        let end = inputs.len().min(done + group);
        for hash in pow.hash_all(&inputs[done..end])? {
            if !is_good(done, &hash) {
                return Ok(done);
            }
            done += 1;
        }
        group *= 4;
    }
    Ok(done)
}

/// Auf dem iPhone darf keine App selbst erzeugten Maschinencode ausführen. Es geht dort
/// langsamer, mit demselben Ergebnis.
fn flags() -> RandomXFlag {
    let flags = RandomXFlag::get_recommended_flags();
    if cfg!(target_os = "ios") { flags & !RandomXFlag::FLAG_JIT } else { flags }
}

#[derive(Clone)]
pub(crate) enum Memory {
    /// Rund 256 MB, langsam.
    Light(RandomXCache),
    /// Gut 2 GB, um ein Vielfaches schneller.
    Fast(RandomXDataset),
}

/// SAFETY: Cache und Dataset werden in `build` fertig aufgebaut und danach nur
/// noch gelesen. RandomX erlaubt ausdrücklich, dass mehrere VMs sie teilen, und
/// die Zeiger stecken in einem `Arc`. Jeder Thread legt seine eigene VM an.
pub(crate) struct Shared(Memory);
unsafe impl Sync for Shared {}

impl Shared {
    pub(crate) fn build(seed: &Hash, fast: bool) -> Result<Self, String> {
        let cache = RandomXCache::new(flags(), &seed.0).map_err(|e| e.to_string())?;
        Ok(Shared(if fast {
            Memory::Fast(RandomXDataset::new(RandomXFlag::FLAG_DEFAULT, cache, 0).map_err(|e| e.to_string())?)
        } else {
            Memory::Light(cache)
        }))
    }

    pub(crate) fn vm(&self) -> Result<RandomXVM, String> {
        let flags = flags();
        match self.0.clone() {
            Memory::Light(cache) => RandomXVM::new(flags, Some(cache), None),
            Memory::Fast(data) => RandomXVM::new(flags | RandomXFlag::FLAG_FULL_MEM, None, Some(data)),
        }
        .map_err(|e| e.to_string())
    }
}

pub(crate) fn vm_hash(vm: &RandomXVM, input: &[u8]) -> Result<Hash, String> {
    let out = vm.calculate_hash(input).map_err(|e| e.to_string())?;
    Ok(Hash(out.try_into().map_err(|_| "falsche Hash-Länge")?))
}

/// Prüft Arbeitsnachweise, bei vielen auf einmal mit mehreren Threads.
#[derive(Default)]
pub struct RandomX {
    current: RefCell<Option<(Hash, Shared)>>,
}

impl Pow for RandomX {
    fn hash_all(&self, inputs: &[PowInput]) -> Result<Vec<Hash>, String> {
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
        let mut current = self.current.borrow_mut();
        let mut out = Vec::with_capacity(inputs.len());
        for group in inputs.chunk_by(|a, b| a.0 == b.0) {
            let seed = group[0].0;
            if current.as_ref().is_none_or(|(s, _)| *s != seed) {
                *current = None; // alten Speicher zuerst freigeben
                *current = Some((seed, Shared::build(&seed, false)?));
            }
            let shared = &current.as_ref().expect("eben gesetzt").1;
            let threads = cores.div_ceil(2).min(8).min(group.len());
            let results: Vec<Result<Vec<Hash>, String>> = std::thread::scope(|scope| {
                let parts: Vec<_> = group
                    .chunks(group.len().div_ceil(threads))
                    .map(|part| {
                        scope.spawn(move || {
                            let vm = shared.vm()?;
                            part.iter().map(|(_, input)| vm_hash(&vm, input)).collect()
                        })
                    })
                    .collect();
                parts.into_iter().map(|p| p.join().unwrap_or(Err("Prüf-Thread abgestürzt".into()))).collect()
            });
            for part in results {
                out.extend(part?);
            }
        }
        Ok(out)
    }
}

/// Billiger Ersatz für Tests der Konsensregeln. Nie in einem echten Netz nutzen.
pub struct TestPow;

impl Pow for TestPow {
    fn hash_all(&self, inputs: &[PowInput]) -> Result<Vec<Hash>, String> {
        Ok(inputs.iter().map(|(seed, data)| tagged_hash("marbles/test-pow", &[&seed.0, data])).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Eingaben des offiziellen RandomX-Testvektors. Der offizielle Hash 639183aa…
    /// wurde mit dem unveränderten Quelltext bestätigt, bevor das Salt für Marbles
    /// geändert wurde. Dieser Wert hält unsere Variante fest.
    #[test]
    fn marbles_variant_is_stable() {
        let flags = RandomXFlag::get_recommended_flags();
        let cache = RandomXCache::new(flags, b"test key 000").unwrap();
        let vm = RandomXVM::new(flags, Some(cache), None).unwrap();
        assert_eq!(
            vm_hash(&vm, b"This is a test").unwrap().to_string(),
            "e5adb1bbe0e0f6b0751850ce3f03363812b1f75ded7320943bf7493d54b4a306"
        );
    }

    /// Zählt mit, wie viel gerechnet wurde.
    struct Counting(std::cell::Cell<usize>);
    impl Pow for Counting {
        fn hash_all(&self, inputs: &[PowInput]) -> Result<Vec<Hash>, String> {
            self.0.set(self.0.get() + inputs.len());
            TestPow.hash_all(inputs)
        }
    }

    #[test]
    fn invented_work_is_cheap_to_refuse() {
        let inputs: Vec<_> = (0..200u8).map(|i| (Hash([0; 32]), vec![i])).collect();
        let right = TestPow.hash_all(&inputs).unwrap();
        for (bad, most) in [(0, 1), (1, 5), (4, 5), (5, 21), (40, 85), (199, 200), (200, 200)] {
            let pow = Counting(Default::default());
            let good = count_good(&pow, &inputs, |i, hash| *hash == right[i] && i != bad).unwrap();
            assert_eq!((good, pow.0.get()), (bad, most), "falsch ist Nummer {bad}");
        }
        assert_eq!(count_good(&TestPow, &[], |_, _| false), Ok(0));
    }

    #[test]
    fn parallel_hashing_keeps_order() {
        let pow = RandomX::default();
        let inputs: Vec<_> = (0..11u8).map(|i| (Hash([i / 8; 32]), vec![i])).collect();
        let together = pow.hash_all(&inputs).unwrap();
        for (i, one) in inputs.iter().enumerate().rev() {
            assert_eq!(pow.hash_all(std::slice::from_ref(one)).unwrap(), [together[i]]);
        }
    }
}
