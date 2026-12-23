<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/marbles-logo-dunkler-hintergrund.svg">
    <img src="assets/marbles-logo.svg" alt="Marbles" width="420">
  </picture>
</p>

<p align="center">
  <b>Digital cash for ordinary computers.</b><br>
  Mined on the processor you already have, signed with post-quantum signatures, paid within seconds.
</p>

<p align="center">
  <a href="https://marbles.nexus">Website and downloads</a> ·
  <a href="WHITEPAPER.pdf">Whitepaper</a> ·
  <a href="KNOWN-ISSUES.md">Known issues</a> ·
  <a href="EMERGENCY.md">If the signatures break</a> ·
  <a href="REVIEW.md">Review it, or let your AI do it</a> ·
  <a href="SECURITY.md">Report a flaw</a> ·
  <a href="README.de.md">Deutsch</a>
</p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/wallet-dark.png">
    <img src="assets/wallet-light.png" alt="The Marbles app with the balance, its course over six days, and a list of payments" width="780">
  </picture>
  <br><sub>The desktop app, shown with sample data</sub>
</p>

> [!WARNING]
> **This is a test network.** Coins have no value. Rules may change and the chain may restart. Nobody independent
> has reviewed the code yet, and the real network will not start before that has happened.

Marbles is a peer-to-peer currency without an operator, written from scratch in Rust. It is not a fork and not a
token. It is meant for paying: small amounts, small fees, and an app that needs no manual.

## The rules

| | |
|---|---|
| Ticker | MRBLS |
| Supply | at most 50,000,000. No premine, no developer tax, no sale |
| Reward | 1/2^23 of the coins not yet issued, about 6 MRBLS at first. It falls smoothly and halves roughly every eleven years |
| Mining | RandomX with its own salt, see [vendor/README.md](vendor/README.md) |
| Blocks | one per minute on average, at most 1 MB |
| Difficulty | adjusted after every block against a fixed schedule (ASERT) |
| Signatures | ML-DSA-65 (FIPS 204). Every wallet address also hides an SLH-DSA backup key (FIPS 205) |
| Model | unspent outputs as in Bitcoin, the chain with the most work wins |
| Proofs | every header commits to all unspent coins and to the whole history |
| Rewrites | a stronger chain that would replace more than 10 blocks first has to stay ahead in public for a while |

The price of post-quantum signatures: a simple payment takes about 5.5 kB, so the chain itself manages only about
three per second. That is why there is a second layer.

## Paying within seconds

Small payments go through a second layer called Marble Run: payment channels with hosts in between. A host
can delay a payment, but it cannot take it. The wallet shows two amounts: the **vault** on the
chain, for which your 24 words are always enough, and **Marble Run**, which you top up yourself. It picks the way itself. How it
works and where it could break is in [MARBLE-RUN.md](MARBLE-RUN.md).

## Try it

Ready-made apps for Windows, macOS (Apple silicon) and Linux are on [marbles.nexus](https://marbles.nexus).
Each one is a full node with a wallet, and mining is one switch.

To build it yourself you need Rust, CMake and a C++ compiler:

```sh
cargo build --release
./target/release/marbles                       # opens the wallet on the test network
./target/release/marbles --net regtest --light # a play network on this computer only
```

Without a wallet window:

```sh
./target/release/marbles wallet-new
./target/release/marbles run --mine
./target/release/marbles status                # in a second terminal
```

`marbles --help` lists everything else. The programs speak English and German.

**A public node** on a rented Linux server takes one line, and `-s host` at its end makes it a host for Marble Run
too. A host first asks where its earnings should go, how much should stay on the server and whether it should mine its first
Marbles itself. Read [the script](tools/website/node.sh) first:

```sh
curl -fsSL https://marbles.nexus/node.sh | sudo sh
```

## Who learns what about you

- Amounts and addresses on the chain are public. The wallet uses a new address for every payment.
- Your payments travel through Tor, which is built in ([Arti](https://arti.torproject.org)). Blocks are
  loaded directly, so the nodes you are connected to see your IP address, but not what you pay.
- Your address is only passed on if you start with `--public` or listen on a public address yourself.

## Built with AI

One person started Marbles and decides where it goes. Most of the code, the tests and these documents were written by an
AI model. The reviews so far were done by AI models too, which is why we do not count them as independent. Please read the
code with that in mind.

## Finding your way around

The comments and some of the longer documents are in German for now.

| Where | What |
|---|---|
| `src/chain.rs`, `src/types.rs`, `src/params.rs` | consensus rules, format, parameters |
| `src/crypto.rs`, `src/conditions.rs` | hashes, addresses, signatures, who may spend |
| `src/difficulty.rs`, `src/pow.rs` | difficulty, RandomX |
| `src/net.rs`, `src/node.rs`, `src/mempool.rs` | network, sync, waiting payments |
| `src/channel.rs`, `src/instant/` | the second layer |
| `src/wallet.rs`, `src/signer.rs`, `src/helper.rs` | wallet, signing kept apart from the node |
| `src/light/` | the light wallet and its proofs |
| `app/` | the apps, all on top of the same core |
| `tests/` | attacks on consensus, network, wallet and channels |
| `sim/` | simulations behind the design decisions |

```sh
cargo test                                              # everything, takes a while
MARBLES_ROUNDS=20 cargo test --release --test random    # random chains, checked by a second calculation
```

`tools/chaos.py` and `tools/chaos-instant.py` run several nodes that mine and pay while being killed at random.

## Helping

The most useful thing right now is a pair of fresh eyes on the consensus rules, the cryptography or the
channels. [REVIEW.md](REVIEW.md) says where to look and what has to hold, with a text to hand to your own AI. Public
nodes and hosts run by different people help a lot too.

## License

[MIT](LICENSE). `vendor/randomx-rs` and the other third-party packages have their own licenses,
`tools/lizenzen.py` collects their texts.
