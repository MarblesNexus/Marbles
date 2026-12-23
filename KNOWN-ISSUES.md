# Known issues and limits

What Marbles cannot do, or not yet. A flaw that could be used against somebody is fixed first and described
afterwards in [AENDERUNGEN.md](AENDERUNGEN.md) (German), so it is not listed here. Please
[report](SECURITY.md) anything worse than what stands here.

## Security

- **No independent review.** Nobody outside has reviewed the rules, the code or the second layer. The code and its
  tests were largely written by the same AI model, so a shared misconception can go unnoticed. Where the history or the
  change log mentions an "external review" (version 0.5.2), that was another AI model, not a person. We know of no independent review of
  the packages `fips204` and `fips205` either.
- **Little computing power.** RandomX runs on any processor, also on rented ones. While the network is small, a
  majority is cheap. The brake on rewriting more than 10 blocks gives time and a warning. It does not stop
  somebody who stays stronger.
- **A minority can prolong a split.** The same brake has a price. Once the network has split into two halves of about the same
  strength, an attacker who always mines on the half that is behind can keep them apart. In our simulation 10% of the
  computing power was enough in 22 of 30 runs over four days, with halves of 60 to 40 even 20% managed it only in 9 of 30.
  Without an attacker the split ends after about two hours. Causing it takes a rare lead, with 20% about every twelve days.
  Coins cannot be created that way, but payments on one side can be lost. Whoever accepts large amounts should wait when the
  node reports a rewrite or a waiting chain.
- **One entry node, one host.** Both run on the same server so far. If it is down, newcomers have to name a node
  themselves with `--peer`, and instant payments take the normal way.
- **Isolated nodes.** Somebody who controls all connections of a node can withhold blocks from it. One honest
  node among them is enough to notice.
- **Visitors through Tor look alike.** At most half of the places of a node go to them. Somebody who keeps all of those busy
  with connections of their own locks out new visitors on the onion address. The ordinary address keeps working, also
  through Tor.
- **Young cryptography.** ML-DSA rests on lattices, which have been studied for a shorter time than the
  signatures of Bitcoin. If it falls, the hidden backup key still protects coins on addresses that have never
  paid. The plan for that day is in [EMERGENCY.md](EMERGENCY.md). The version that switches ML-DSA off is not built yet.
- **Updates have one signature.** Whoever has both the signing key and the website could hand out a false
  program through the update button. That has to become several people before launch.
- **The first installation trusts the website.** The install scripts load the program and its checksum from the same
  place and check no signature. Whoever takes over the website could give new users a false program without having the
  signing key. Servers that use `node.sh` to update run it as root. A signature that can also be checked elsewhere is planned.
- **Programs without a certificate.** Windows and macOS warn when you open them. Checksums are on the website.

## Marble Run, the second layer

How it works is in [MARBLE-RUN.md](MARBLE-RUN.md).

- The newest and least tested part. A wallet therefore takes at most 25 MRBLS in, and only
  when its owner tops it up. Received payments come on top.
- **Everybody leaves at once:** about 61 channels fit into a block, so a mass exit takes days. The waiting period stretches
  while blocks are full, which is enough for about 2.3 million channels, or 570,000 wallets with four each. Beyond that it is not.
  A miner who leaves blocks empty meanwhile makes the clock run faster, without a majority: with 30% of the computing power it
  is enough for 1.1 million channels, with 40% for half a million.
- **Closing alone can take longer:** whoever pays for full blocks all the time can stretch the waiting period from three days
  to as many as 24. No money is lost through that.
- **Attempts to cheat only cost fees.** The other side has three days to notice. The two hosts of a wallet
  watch each other, but they must not belong to the same operator.
- **A flooded channel address slows a light wallet down.** The other side of a channel can send it thousands of tiny amounts, for
  about 0.1 MRBLS. Nodes can then no longer prove what lies there, so the light wallet reads the blocks itself, from the last one it
  knew about. It still notices an outdated state, but after a long break that takes a while. If the address was flooded before the
  wallet ever saw the deposit, for example after moving to a new device, it can only tell that a channel is being closed, not
  that it is open.
- **Never restore a channel file from a backup.** If the other side hides the latest state, an old one can cost
  you the difference.
- **Lost device:** the 24 words bring channels back only while one of the hosts still exists. A host pays out by itself after
  30 days of silence, from then on the words alone are enough. If every host disappears earlier, the amount in Marble Run is
  lost. A fallback after one year is planned before more than 25 MRBLS are allowed.
- **Long absence:** if you stay away longer than the waiting period, only a second host run by somebody else protects you
  from an outdated state.
- **If ML-DSA falls:** channels opened with 0.7.1 or later can be closed with backup keys, but only by both sides together.
  Channels from earlier versions cannot. See [EMERGENCY.md](EMERGENCY.md).
- **Blocked payments:** somebody can leave payments hanging on purpose and tie up money along the way. One customer can no
  longer block the way between two hosts alone, but many channels together can. Lightning has no complete answer to that either.
- **A real host can still hold up payments.** Numbers and ways are proven since `testnet3`, but whoever really has a channel with
  another host can leave payments hanging. Hosts the operator chose come first.
- **Tor does not make a host anonymous for certain.** A customer always knows which channel is theirs and can watch how the network
  reacts to it. Hosts should not rely on nobody finding their internet address.
- **Receiving:** the app has to be open once within a day.
- Hosts have to put in coins of their own, which favors large ones.

## Privacy

- Amounts are public. Paying from several addresses at once shows that they belong together.
- Mining rewards all go to the same address.
- The light wallet shows the nodes it asks which addresses belong together.
- Connections between nodes are not encrypted.

## Wallets and nodes

- The light wallet trusts miners to include only valid payments, and needs one honest node among those that answer. If only a
  single node confirms your balance, that node can show coins that never existed, for the price of one mined block. The wallet
  says so. Do not hand over goods then. A node that stays silent does not count. With an honest answer the wallet notices and
  names the liar.
- For the same price a node can hide your coins from the light wallet, or show coins you already spent as unspent, until the
  honest chain is ahead again, usually one block later. Nothing is lost, and the coins come back on their own.
- A payment can be invented by whoever mined the block it is in and every block after it. That works for as many blocks as
  somebody can get ahead of everybody else alone, and costs as much as rewriting that many blocks. Nodes do not fall for it, the
  light wallet can. It calls a payment safe only after the usual number of blocks. For large amounts wait longer.
- Anybody can send so many tiny amounts to one address that no node can show it in full. The light wallet then relies on what it
  remembers and reads those payments up in their blocks. If nobody hands out the blocks, it says so.
- A node that has been taken over cannot redirect what you send, but it could show you a receiving address of its own. The
  wallet does not check that yet. It matters if you run the node on another computer than the one you trust.
- After restoring a light wallet, coins you spent earlier are missing from its history.
- Change from a payment can be spent again after the next block.
- The node runs apart from the wallet but as the same user. That does not help against malware on your computer.
- All block headers are kept in memory.
- No apps for Intel Macs, ARM Linux or Android yet. Work on the iPhone app is paused. It has only run in the simulator.
- No mining pools. Small miners find a block rarely once the network grows.
