# Marble Run: how instant payments work

This is the English description of the second layer, written for people who want to check it. The longer
German document, with the reasoning and the measurements, is [ZWEITE-EBENE.md](ZWEITE-EBENE.md). If a number here
and the code disagree, the code counts, and we would like to hear about it.

> The newest and least tested part of Marbles. Nobody independent has reviewed it. Test network only.

## In short

Two wallets lock coins in one output on the chain and then change its split between them as often as they like. Every
new split has a higher number and is signed by both. A higher number replaces a lower one on the chain, so an
outdated split costs nobody the deposit. That is the idea of [Eltoo](https://bitcoinops.org/en/topics/eltoo/), which
Bitcoin's rules do not allow.

Strangers pay each other through **hosts**. Anyone can be one by keeping a node online and putting in coins. A host
charges 0.05 percent per payment, at most 0.005 MRBLS. It can delay a payment. It must not be able to keep one.

A post-quantum signature with its key takes 5,261 bytes, and several cannot be merged into one. A hash takes 32.
The guiding rule is therefore: hashes instead of signatures wherever possible.

## What the chain provides

Three conditions were added to the consensus rules for this (`src/conditions.rs`):

| Condition | Meaning | Used for |
|---|---|---|
| Fixed payout | the coin may only go to outputs decided beforehand, no signature needed | many channels in one output |
| Loose signature with a number | valid for every older state of the same channel, not for one transaction only | new replaces old |
| Several secrets | up to 512 hash locks in one condition | taking back a whole group cheaply |

Their exact rules, each of which is needed:

1. **Fixed payout:** the first outputs of the transaction match the commitment exactly. Further inputs and outputs are
   allowed, so anyone can add a fee.
2. **Loose signature:** it covers the network, the channel ID, the number, the first outputs and a note of 32 bytes. The
   number has to be higher than the one in the condition being spent. The chain does not check the note, it only makes
   it public. It holds what is needed to replace that state.
3. A coin that uses either of them has to be the first input, and there may be only one such coin per address. Otherwise
   two coins could be spent with a single payout.
4. The channel ID is fresh and random for every channel.

## Life of a channel

1. **Opening.** Whoever deposits first needs the other side's signature on the first state. Without it the deposit does not
   go out, so nobody depends on the other to get the money back.
2. **Paying.** Both sign the next state. It is written to disk before a signature leaves the computer.
3. **Closing together.** One ordinary payment, no waiting.
4. **Closing alone.** One side publishes the newest state it knows. The waiting period of 4,320 blocks, about three days,
   begins. During that time a newer state replaces it. Afterwards it is paid out. While blocks are full, the period stretches,
   see [Everybody leaves at once](#everybody-leaves-at-once).

5. **Closing with backup keys.** Only if ML-DSA falls: both sign the same payout with SLH-DSA instead (`close-rescue`). The
   deposit has a condition of its own for that, which costs nothing while paying. See [EMERGENCY.md](EMERGENCY.md).

**Paying through hosts.** Every hop locks the amount with the hash of a secret that only the recipient knows. The
secret redeems the payment backwards along the way: all of it or nothing. At most four hosts in a row, at most ten
locked payments per channel, 200 between two hosts. If somebody stops answering, the locks are settled on the chain.

**First contact.** A host's address contains a fingerprint of its key. The first call agrees on a secret with ML-KEM-768.
Somebody who steals the host's key later can read recorded first calls, but cannot move money with them.

## Paying an address

A bill needs the recipient first: their wallet makes up the secret and hands out its hash. An address can also be paid
instantly without one. For now this works if both sides have a channel with **the same host**. Every other payment to an address
goes over the chain. Code: `src/mailbox.rs`, `src/instant/cards.rs`, `src/instant/direct.rs`.

**The address.** Newer wallets give every address a mailbox: an ML-KEM-768 key pair and a secret of 16 bytes, both derived from
the 24 words. A hash of the public key and the 16 bytes is part of the address itself, so nobody can attach a mailbox of their own
to somebody else's address. The text to hand out contains the address, the 16 bytes and the fingerprint of the host. On the test
network it has 178 characters instead of 82, or 242 with two hosts. Short addresses stay valid and are always paid on the chain.
Wallets up to 0.7.3 understand only those.

**The payment.**

1. The public key is too long for the text, so the recipient's host keeps it on a sealed card. The payer fetches the card, opens
   it with the 16 bytes and checks it against the address.
2. The payer's wallet seals a fresh shared secret with that key. The code that redeems the payment is a hash of it, the
   sealed parcel, the network, the address, the amount and the 16 bytes. The wallet then forgets the code. From now on only
   the recipient can compute it.
3. The amount is locked as with a bill, and the host passes on the sealed parcel with it.
4. The recipient's wallet opens the parcel, recomputes the code from its own address and the amount, and redeems only if everything
   fits. A host that changes the amount, the parcel or the mailbox gets nothing, and the payment goes back.

**If the host already knows that the recipient cannot be reached,** it does not wait but gives the money back. The payment then
leaves from the vault and needs about a minute, provided the vault holds enough, the password was entered and the network fee stays
within the limit shown before. The app says so before sending, and again when it happens. It does not tell the payer the reason.

**Never both.** The danger is a payment that arrives instantly and once more from the vault. Therefore:

- The order is written to disk in the same step as the lock. It counts as returned only with proof: a rejection in a state signed
  by both sides, or the outcome on the chain. A timeout or a lost connection is not proof.
- Without proof nothing leaves the vault. The app says that the money is still on its way and asks not to send it again.
- When the amount is locked, the order also names one coin in the vault. Every payment from the vault for this order has to spend
  that coin, so the chain accepts only one of them.
- If nothing has been locked after 45 seconds, the wallet pays from the vault. Once an amount has been locked, it switches to the
  vault by itself only within those 45 seconds. After that it asks.
- After restoring an old copy the wallet may not know how a payment ended. It then says so, does not pay again by itself, and asks you
  to check with the recipient first.

**What this costs.**

- The host's toll as with a bill, or the network fee if the payment leaves from the vault.
- The host sees who pays whom, when and how much, as with bills. It also sees that several payments go to the same address.
  If the address is public, it can link it to its customer. Give each contact their own address.
- A host that goes silent can block the amount. Close the channel by hand within the first six days and it is back after about nine.
  If you leave it to the wallet, it takes about twelve. If the recipient's app vanishes in the middle of a payment, it takes about six.
  All of this takes longer while blocks are full. Neither of them can keep the money.
- Somebody who has your address can find out whether your app is open by paying you. The smallest instant payment is 0.01 MRBLS,
  and after five rejected ones from the same payer the host answers by itself for up to ten minutes. Receiving instantly can be switched off.
- If ML-KEM falls, a host could redeem payments to addresses whose 16 bytes it knows, for example published ones.
- It is no receipt for third parties. A shop should use a bill.

## Groups

A customer has two channels with a host: one with their own deposit, and one place in a group for which the host pays, so
that somebody new can receive at once. Code: `src/group.rs`, `src/instant/team.rs`.

- One output holds up to 64 places. Its address is the root of a tree of fixed payouts, four branches per level,
  at most three levels.
- Every customer recomputes the path to their own place before it counts.
- **Leaving alone:** anyone can unfold the path to their place, one block per level, without the host and without coins
  of their own.
- **Moving out:** the customer locks the balance in the old place first, then the host locks the same amount in another
  channel. Both locks use the customer's *clearing secret*. Redeeming the new one reveals it.
- **Taking back:** once the host knows every clearing secret of a branch, it takes the branch back with one signature.
  If some are missing, it unfolds only those parts.

With 64 members, deposit and reclaim together take less than 350 bytes per place, compared with about 11,000 for a
separate channel. The channel with the customer's own deposit stays a separate output.

## Watchers

Somebody has to notice when an outdated state is published. A wallet uses two hosts, and each watches its
channel with the other one.

- A watcher stores the newest state encrypted. It can read it only when some state appears on the chain.
- It can replace an old state. It cannot redirect money, and it cannot redeem payments that are still locked.
- **If both hosts belong to the same operator, this protects nobody** who stays offline longer than the waiting period.
  On the test network that is the case today.

## When fees matter

Somebody can publish many old states in a row to delay the payout until a locked payment expires. Our side pays only the
minimum for two blocks, then multiplies its bid by four with every block, up to a tenth of what is at stake or 64 times
the minimum, whichever is more (`Bid` in `src/channel.rs`). If a foreign payment has been in the way for three blocks,
the bid is measured against that one instead. It rises with every block from three tenths to nine tenths of what is at stake,
or to 0.022 MRBLS if that is more. A light wallet cannot see what is waiting. After eight blocks without success it goes up
to 0.022 MRBLS, but never beyond half of what is at stake. In our reconstruction the attacker burns 2.7 MRBLS and gets
nothing, the defense costs about 0.3 (`stalling_with_old_states_costs_more_than_it_steals` in `tests/channel.rs`). The bids
are paid from coins outside the channel, each from a single one. A host should therefore keep one coin about as large as its
largest payment in flight.

The nodes do not all have the same payments waiting. Somebody could give an old state only to the host's own node, which then
refuses the host's closing because it bids less. So a node passes on the steps of its own channels even if something foreign
blocks them there (`Mempool::insist`). Other payments may create at most 100 new coins while they wait, so that each of them
fits into nearly every block and nobody can keep one waiting for long at little cost. Behind Tor the node keeps
everything of its own aside, blocked or not, and hands it to an entry node again and again (`Mempool::cover`). Only when it
comes back from the network does it count like any other payment. Until then the node answers its peers exactly like one that
never heard of it.

A host also starts early. If it knows the secret of a payment it has passed on and the payer's side stays silent, it closes
that channel while there is still time for two complete ways out, not only one (`must_close_early` in `src/channel.rs`). For
customers this means: If a payment hangs, open the app once within three days. Otherwise the host closes the channel. No money
is lost then, the balance is paid out on the chain.

Whoever publishes a state may add one coin of their own and the change, nothing more. Nodes do not relay anything bigger,
because a state with a thousand extra outputs would fit into hardly any block and still be expensive to replace. This is a
rule of the waiting area, not of the chain: A miner can still put such a payment into a block, and then it can be replaced
as usual.

A host lets at most 1,200 payments of others pass at the same time, so that it can redeem all of them on the chain if many
customers let them expire together. Most payments take less than a second, so that is no limit in everyday use.

## Hosts that lie or get blocked

- **Pretending to be another host:** not possible any more. A host's number is the fingerprint of a key from its wallet, and
  in every channel it signs the address of that channel (`src/instant/atlas.rs`). Shown anywhere else, the proof is worthless.
  Up to 0.6.2 a liar could attract payments meant for somebody else and leave them hanging for days. It could not steal them.
- **Inventing a way to another host:** every host signs a list of the hosts it has channels with. A way counts only if both
  ends name each other. Hosts pass these lists on, customers only hear the result.
- **Inventing many hosts:** anyone may run a host, and as many as they like. A stranger's channel brings at most 30 lists, one
  from a host the operator chose at most 1,000, so nobody pushes out the others.
- **Blocking the way:** a channel between two hosts holds 200 payments at a time. One customer gets at most a quarter of the free
  places. Up to 0.6.2 a single customer could block all of them. With many channels of their own somebody still can.
- **Many customers:** one core answered 2,000 connected customers in 0.17 ms per message
  (`a_host_stays_quick_with_many_customers` in `src/instant/load.rs`). With another 20,000 customers who own channels but are
  offline, a host with ten cores passed on about 1,000 payments per second
  (`one_channel_carries_many_payments`). We have not tried more than that, and never over the real internet.

## Lost device

**After 30 days of silence** (ten waiting periods) a host closes the channel by itself, alone if it has to. Everything then lies on
the chain at an address the 24 words find without anybody's help. The app says so if a host has not answered for three days.

Every host keeps an encrypted package with the outlines of all channels of a wallet, including those with other
hosts. Only the 24 words open it. The newest state then comes from the other side or a watcher. This needs at least one host that
still exists. If the only host hides the newest state, nobody notices.

## Limits in the wallet

| | |
|---|---|
| Topped up by hand | 1 to 25 MRBLS, up to 20 with one host and the rest with another. Received payments come on top. Nothing moves in unless the owner says so, or turned on automatic top-up |
| Receiving within seconds | only after topping up. Everybody else is paid on the chain |
| Without entering the password again | 1 MRBLS per payment, 5 in total |
| Waiting for a recipient whose app is closed | with a bill, up to 1 MRBLS for up to one day. Payments to an address leave from the vault instead |
| Paying an address instantly | from 0.01 MRBLS, both with the same host |
| No instant route | the same bill is paid on the chain |

## Everybody leaves at once

The chain manages about three payments per second. About 61 answers to an old state fit into one block, measured with real
signatures. With a fixed waiting period of 4,320 blocks that would be enough for roughly 280,000 channels, and whoever came
later could lose money to an old state.

Waiting periods therefore follow the *calm clock*. Every block header carries it. It ticks with every block as long as the
middle size of the last eleven blocks is below three quarters of the limit. While blocks are full, it ticks only with every
eighth. `python3 sim/rush.py` shows how many channels get out before anybody is late:

| Others fill | counting blocks | calm clock |
|---|---|---|
| nothing | 284,000 channels | 2,270,000 channels |
| a quarter of each block | 216,000 | 1,720,000 |
| half of each block | 143,000 | 1,130,000 |

A wallet has up to four channels, so this is enough for about 570,000 wallets, or half of that if others fill half of the
chain. One million channels are done after 19 days.

**The price:** when blocks are full, closing alone takes longer, up to 24 days instead of three. Somebody could cause that on
purpose. They would have to pay for full blocks the whole time, and nobody loses money through it. Closing together is not affected.

**The limit:** a miner who leaves blocks empty during such a rush makes the clock run too fast, and does not need a majority
for it. The median of eleven blocks tips again and again even with a minority. It costs the miner the fees of those blocks.

| Share of the miner | Clock runs | Three days then last | Channels out in time |
|---|---|---|---|
| none | as intended | 24 days | 2,270,000 |
| 20 % | 1.1 times as fast | 22 days | 1,700,000 |
| 30 % | 1.5 times | 16 days | 1,080,000 |
| 40 % | 2.7 times | 9 days | 490,000 |

The waiting period never becomes shorter than the promised three days of blocks. What shrinks is the room for a mass exit.

## What we tried ourselves

- `tests/covenants.rs`: attacks on the three conditions with real signatures. We switched off each of the eleven checks in
  turn, and the tests noticed every time.
- `tests/channel.rs`: cheating with every old state, lost messages, old backups, aborts in the middle of a payment.
- `tests/group.rs`, `tests/instant.rs`: groups, routing, silent hosts, cheating customers.
- `tests/instant/direct.rs`, `src/instant/sly.rs`: paying an address with crashes, old copies, repeated clicks and a host that changes
  amounts and parcels.
- `sim/layer2.py`: a model in which the attacker builds random payments from everything it knows. It leaves out fees, full
  blocks and real cryptography.
- `tools/chaos-instant.py`: one host and four customers that are killed at random while paying.

All of this comes from the same author as the code. It shows that known attacks fail, not that there are no others.

## Where a second look helps most

1. Can a loose signature be used for a different channel, network or set of outputs than intended?
2. Can a host lose money when a customer moves out, or a customer lose a place, whatever the order of blocks and aborts?
3. Are the deadlines between two hops wide enough if blocks are full and both neighbors work against us?
4. Can a watcher be made to miss an old state, for example by feeding it false ones?
5. Does a wallet ever sign before the state is safely stored?
6. Can a payment to an address arrive twice, once instantly and once from the vault?

Please report what you find as described in [SECURITY.md](SECURITY.md).
