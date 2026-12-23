# Reviewing Marbles, by hand or with an AI

Marbles was largely written by an AI model, and only AI models have looked for flaws so far. A different model, or a
person, sees different things. This page says where to look, what has to hold, and how to try it out.

**A good finding is a test that fails.** Run it yourself before you report it. AI models also describe flaws that do not
exist, and a test settles that quickly.

## Give this to your AI

> Read REVIEW.md, KNOWN-ISSUES.md and MARBLE-RUN.md in this repository. Pick one rule from "What has to hold" and try to
> break it. Read the code that enforces it, not only the comments. When you suspect a flaw, write a test in `tests/` that
> passes if the rule holds and fails because of the flaw, and run it. Report only what you have reproduced. Say which
> version you tested, and list separately what you only suspect.

The comments are in German. That is no obstacle for an AI model, and the names in the code are English.

## Where to look

| Where | The question |
|---|---|
| `src/channel.rs`, `src/instant/` | Can one side of a channel take more than its share? Can a host keep a payment, or lose money to a customer? |
| `src/chain.rs`, `src/types.rs` | Can anyone create coins, spend a coin twice, or make two honest nodes disagree about a block? |
| `src/conditions.rs`, `src/crypto.rs` | Can anyone spend a coin without fulfilling its condition, or reuse a signature somewhere else? |
| `src/net.rs`, `src/node.rs`, `src/mempool.rs` | Can a stranger stop a node from afar, fill its memory or disk, or cut it off? |
| `src/wallet.rs`, `src/signer.rs`, `src/light/` | Can a stranger or a lying node make a wallet pay too much, pay twice, or show coins that are not there? |
| `src/update.rs`, `src/release.rs` | Can anyone but the holder of the signing key get a program installed, or make wallets show an urgent warning? |

`src/channel.rs` and `src/instant/` are the newest and least tested. If you have time for one thing, take these.

## What has to hold

**Money**

1. All coins together are never more than the rewards paid so far, and never more than 50,000,000 MRBLS.
2. A coin is spent at most once, and only by somebody who fulfills one of its conditions.
3. A signature is valid for one payment on one network. The only exception is the numbered channel state, and it is valid for
   one channel only.
4. Whether a block is valid depends on the block and the chain before it. It must not depend on the computer, the order in
   which blocks arrived, or a restart. Clock and rewrite brake may delay a block, but never make an invalid one valid.

**Marble Run**

5. If one side publishes an outdated state, the other side or a watcher can replace it within the waiting period.
6. A payment through hosts arrives completely or comes back. A host can delay it, but not keep it.
7. No signature leaves the computer before the new state is on disk. A crash at any moment costs nobody money.
8. Every customer of a group can leave without the host and without the other customers.
9. A bill is paid at most once, even if the instant route fails halfway and the wallet switches to the chain.
10. The backup way of a channel ([EMERGENCY.md](EMERGENCY.md)) needs both sides, pays out exactly the newest state, and works
    without a single ML-DSA signature.

**Nodes and wallets**

11. No message from a stranger crashes a node or makes it use memory without a limit.
12. One honest connection is enough to learn about the chain with the most work.
13. A light wallet notices a wrong or incomplete answer as long as one of the nodes it asks is honest.
14. No payment goes out for more than the wallet showed.

If one of these is worded wrongly, or an important one is missing, that is a finding too.

## Run the tests

You need Rust, CMake and a C++ compiler.

```sh
cargo test                                   # everything, takes a while. On a Mac run `ulimit -n 20000` first
cargo test --test channel                    # only the channels
MARBLES_ROUNDS=20 cargo test --release --test random
```

| Test | What it does |
|---|---|
| `tests/consensus.rs`, `tests/random.rs` | rules, and random chains checked by a second calculation |
| `tests/covenants.rs` | attacks on the conditions Marble Run needs |
| `tests/channel.rs`, `tests/group.rs`, `tests/instant.rs` | cheating, crashes and silent hosts |
| `tests/attacks.rs`, `tests/network.rs` | floods, garbage and withheld blocks against running nodes |
| `tests/extremes.rs` | extreme values in every field, sent by a peer the node has called itself |
| `tests/light.rs`, `tests/wallet.rs` | lying nodes, damaged files, restoring |

They are also the quickest way to start: copy the case closest to your idea and change it.

## A play network of your own

`regtest` runs on your computer only. Blocks appear on command, so nobody has to wait for them.

```sh
cargo build --release
m="./target/release/marbles --net regtest --light --no-entries"

$m --data /tmp/a wallet-new                    # asks for a password, twice
$m --data /tmp/b wallet-new
$m --data /tmp/a run --listen 127.0.0.1:19001 &
$m --data /tmp/b run --listen 127.0.0.1:19002 --peer 127.0.0.1:19001 &

$m --data /tmp/a generate 10                   # ten blocks, the reward goes to a
$m --data /tmp/b status                        # b has them too
$m --data /tmp/a send "$($m --data /tmp/b address)" 1.5
$m --data /tmp/a generate 1
$m --data /tmp/b balance
```

`marbles --help` lists the rest, `marbles stop` ends a node. With `--host` and the command `instant` you can add channels.
`tools/chaos.py` and `tools/chaos-instant.py` do all of this by themselves and kill nodes and wallets while they pay:

```sh
python3 tools/chaos.py ./target/release/marbles /tmp/chaos 5          # five minutes
python3 tools/chaos-instant.py ./target/release/marbles /tmp/chaos2 5
```

The public test network may be attacked as well. Please leave alone the servers around it and other people's machines, see
[SECURITY.md](SECURITY.md).

## Report it

- **Serious:** anything that creates, steals or locks up coins, splits the chain or stops nodes from afar. Please write to
  <marbles.nexus@protonmail.com> first and give us time to fix it.
- **Everything else** can go straight into an issue.

Useful in every report: the version or commit, the rule that breaks, the test and its output, and whether you checked it
yourself or your AI claims it. Known limits are in [KNOWN-ISSUES.md](KNOWN-ISSUES.md).
"I looked at this for hours and found nothing" helps too, if you say what you looked at.
