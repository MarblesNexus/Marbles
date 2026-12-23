# If the signatures break

Marbles signs payments with ML-DSA-65. No attack we know of comes close to breaking it. This page says what happens if
that changes, so that nobody has to invent a plan on the worst possible day. Decided on 26 December 2026.

## In short

1. A **new version** switches ML-DSA off from an announced block. There is no automatic trigger and no button for miners.
2. The app shows an **urgent notice** in red, at the top, with one button to update.
3. From then on wallets pay with the **backup key** every address already hides. It uses SLH-DSA, which relies on hash functions only.
4. Channels and shared accounts have a **backup way** too.

Your 24 words stay the same. Whoever misses the date loses nothing on ordinary addresses.

## When

One of these is enough:

- somebody publishes a forged signature that the chain would accept, or
- two independent expert groups consider ML-DSA-65 breakable in practice.

**Why no automatic trigger?** A program that switches by itself gives somebody a switch. A vote of miners can be bought cheaply
while the network is young. Waiting for a proof on the chain does not help either, because a thief would not provide one.
After the switch nothing is urgent any more: the backup way never expires. A false alarm therefore costs larger payments, not coins.

**Nobody is forced.** Everyone decides whether to install the new version. If most miners refuse, the chain can split.

## What happens then

| When | What |
|---|---|
| at once, after installing | The wallet pays with the backup key only. It empties addresses whose everyday key has already been shown, such as the address used for mining |
| in the seven days that follow | Channels and shared accounts are paid out the backup way. Both sides or enough members have to take part |
| from the announced block | Nodes that run the new version reject ML-DSA |
| afterwards | No deadline. Ordinary addresses can be moved at any time. Marble Run rests until there is a new fast signature |

An address that has never paid shows neither key, only a hash. A payment with the backup key does not reveal the everyday key.

## What has a backup way

| Money | Backup way | How |
|---|---|---|
| Wallet addresses | from the start | `marbles rescue ADDRESS AMOUNT`, one SLH-DSA signature, about 8,140 bytes |
| Shared accounts | the keys have been in the address from the start, usable from 0.7.1 | `marbles shared-rescue ACCOUNT ADDRESS AMOUNT`, then `shared-sign` as usual |
| Channels, if both sides had 0.7.1 or later when they opened it | both sides together | `close-rescue`, two SLH-DSA signatures, about 16,100 bytes |
| All other channels | none | close them and open new ones |

**Channels in detail.** When a channel is opened, both sides name a second key. The deposit then has one more condition: both
together, with SLH-DSA. Paying costs nothing extra, ordinary closing 32 bytes. Somebody who has chosen the backup way is never talked back
into the ordinary one. If blocks are full, either side can raise the fee alone. The key of a customer is new for every channel. A host
uses one key for all channels, because everybody knows who a host is anyway.

## What it does not solve

- **The days before the switch.** The other side of a channel has known your everyday key from the start. Whoever can break ML-DSA can
  take that channel until the switch, backup way or not. That is why channels are closed first. An address that has never paid is safe.
- **The other side has disappeared.** Closing alone needs ML-DSA in every step. After the switch such a channel is locked, but not
  lost: its keys come from the 24 words. Whoever breaks ML-DSA can compute a key, but not the words behind it. A later
  version could ask for a proof of that. This has not been built or reviewed.
- **Payments on their way.** While a payment through hosts hangs, the channel cannot be closed the backup way. Usually that takes seconds,
  at worst until the payment expires.
- **Shared accounts that need 13 or more signatures.** Their emergency payment is larger than the 100,000 bytes nodes pass on today. That
  is a setting, not a rule of the chain, so the new version can raise it.
- **Taking back a whole group at once** still needs ML-DSA. A host gets the money by unfolding the group and closing every place, which is larger.
- **Marble Run itself.** A payment needs up to eight signatures, and SLH-DSA takes about 0.2 seconds for each. That is too slow for everyday use.
- **First contact with a host** uses ML-KEM, which also relies on lattices. Recorded conversations could become readable. Nobody can pay with them.

## What is ready and what is not

| | |
|---|---|
| Backup keys of the wallet and `rescue` | ready |
| Backup way for channels and shared accounts | built for 0.7.1, tests in `tests/channel.rs`, `tests/group.rs`, `tests/instant.rs`, `tests/wallet.rs` |
| Urgent notice | built for 0.7.1, signed separately. An ordinary notice can never be turned into an urgent one |
| The version that switches ML-DSA off | **not built.** It has to be rehearsed on the test network before launch |
| Moving money by itself in the apps | **not built.** `rescue` exists in the terminal only |

**What we do not want:** a trigger inside the program, a quick switch for miners, one signature for many addresses, or SLH-DSA for everyday payments.
