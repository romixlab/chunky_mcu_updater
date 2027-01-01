# Security design

What chunky trusts, who may write which part of the flash, and what each attacker can and cannot do. Code that
moves one of these lines changes this file in the same commit.

Status: designed and built on Opus (11 Oct 2026). The pass on the top model is still owed (SEC-7).

## What is protected

1. **The device runs only released firmware**, across resets, for the product it is.
2. **No rollback** to a release older than the newest security fix the device has confirmed.
3. **An update never bricks the device**: power loss at any moment, a bad image, a hostile or broken server
   and a torn flash word all end in a device that boots a verified release.
4. **The release key** signs images and nothing else, and never sits on a device, the planner or a build PC.

Not protected: confidentiality of the firmware (images and plans are plaintext), and availability against
someone who can already talk to the device (they can always refuse to send an update).

## Who is trusted with what

| Party | Trusted for | Not trusted for |
|---|---|---|
| Release signer (holds the Ed25519 private key) | What is firmware for a product, its version and security counter | — |
| Bootloader (write-protected flash, holds the public key) | Every boot decision; the only writer of ACTIVE and FLOOR | Talking to anyone: it has no transport (in place it is the updater and has one, see "One slot, in place") |
| Application (the running, verified image) | Receiving a plan, writing DFU, asking for a swap, confirming itself | Deciding what is bootable: the bootloader checks again |
| Server / planner | Nothing. It holds no key | Plans, manifests it relays, blobs |
| Transport (WireWeaver over RTT, USB, radio, a modem) | Nothing | Everything it carries |
| Device manifest | Nothing. It is a hint for the planner | A wrong manifest only wastes a transfer |

The one trust anchor is the public key in the bootloader. Everything between the signer and the bootloader may
be hostile: the worst it achieves is wear and a refused update.

## The image and its descriptor

An image fills the whole ACTIVE partition: payload, `0xFF` padding, and a 128-byte descriptor at the end
(format 2, `chunky_format` has the layout): a 64-byte body and a 64-byte seal. The body carries the scheme, the
product id, the version, the security counter, the image length, the geometry id and the SHA-256 of every byte
before the descriptor; its reserved bytes are zero and sealed too. The seal is an Ed25519 signature (strict
verification) over the domain string `chunky image descriptor v2` followed by exactly the body's 64 bytes.
Nothing in ACTIVE is unsealed, padding included.

**Verify, then decode.** The seal is checked over the body's bytes as they lie in flash or in the plan header,
before a single field of the body is read (`SignedDescriptor::open`, `chunky::descriptor::open_descriptor`); the
fields are then decoded from those same bytes, not from a copy. On a device there is no other way to get the
fields of a descriptor. So a seal is never checked over one set of bytes while the decision is made on
another, and no field of an unverified body is trusted or used. Then: product, geometry, floor.

**Cheap refusals come first.** So that junk never costs a signature verification, the device first refuses
what needs no key: the plan's magic and format, its header bounds (geometry id, step count and body length
against the geometry), and on the raw bytes of the descriptor body magic, format, scheme, reserved bytes and
image length. These checks can only refuse; nothing passes them that is not then sealed, and the sealed decode
checks the same fields again. A descriptor that passes them costs one verification, and to pass them it has to
be a well-formed descriptor of this device's scheme and image length. Host tools read descriptors without a key
(`chunky_server::image::read_descriptor_unverified`) only to show and plan, never to trust.

- **Product id** stops a validly signed image for another board from being installed.
- **Geometry id** stops an image built for another flash layout.
- **Version** is informational: the server compares it, the device reports it.
- **Security counter** is the anti-rollback number. It is raised only by a release that must not be rolled back
  past, so ordinary downgrades between releases with the same counter stay possible.

Per-chunk hashes are SHA-256 truncated to 8 bytes (MAN-2). They decide what to transfer and nothing else; whether
the result is the release is decided by the full SHA-256 under the seal, at the end of the plan, before a swap
and on every boot. 64 bits are short against someone who controls the contents of both images: a collision
takes about 2^32 hash evaluations, and with one the planner may skip or COPY a chunk that is not the target's.
That fails the update every time (liveness), never integrity; SRV-5 makes the planner fall back to plain WRITEs
after such a failure.

## Where an image is checked

| When | By | What | A failure means |
|---|---|---|---|
| A plan begins | application | header bounds and the descriptor's framing, scheme and length (no key needed), then the seal, then product, geometry, floor | the plan is refused before any flash is touched |
| A plan ends | application | the whole staged image against that descriptor | no swap is requested |
| Before a swap starts | bootloader | the whole staged image again, floor included | the swap is cancelled, ACTIVE untouched |
| Every boot | bootloader | the whole of ACTIVE, floor included | a trial image is reverted on the spot; otherwise recovery, no jump |

The application's checks save wear and airtime. Only the bootloader's checks are security: it does not believe
the application.

## Bank swap

On dual-bank parts (`chunky_bank`) nothing is swapped page by page: the SWAP_BANK option bit says which bank is
mapped first, and that bank is ACTIVE. The table above holds with "before a swap starts" read as "before the
bit is programmed". What is particular to it:

- **Every switch is checked, back as well as forward.** Before the bit is programmed the bootloader verifies
  the other bank's image in full, floor included. That covers the revert: a trial that fails goes back only to
  an image that passes the same checks. If nothing verified is there to go back to, the verified image on trial
  keeps running as a trial, and the floor stays.
- **The bootloader is in both banks.** The bit moves the whole bank, its first sector included, so after a
  switch the other bank's copy of the bootloader runs. Both copies are provisioned and write-protected (SEC-6).
  The bootloader does not program the bit unless the other bank's copy is byte for byte itself: an update can
  not switch into a bank that would not boot.
- **The old release stays in the other bank**, whole and validly signed, after every update. Nothing boots it
  unchecked: once the floor is past it, a request to switch to it is refused, and if the bit is flipped behind
  the bootloader's back the device ends in recovery instead of running it.
- **State is a log of write-once flags** in STATE (`chunky_bank/src/log.rs`). The application sets "staged" and
  "confirmed", the bootloader everything else, and only the bootloader erases. Flags the bootloader would never
  write (a compromised application can write any) close the request; they do not start a switch. A log that
  is lost means "nothing in flight": the device boots what it runs.
- **What the simulator assumes**: a power cut during option byte programming leaves the old or the new bit,
  nothing else. On the H7 that is to be confirmed on hardware (HW-2). **On the STM32G0 it is wrong**: after a power
  loss or a reset in the option byte change the chip loads mismatch values, which "force a secure configuration that
  might permanently lock the device" (RM0444 Rev 6, 3.4.2): RDP level 1 and PCROP over all of the memory. On silicon
  revision A also BOOT_LOCK is set and debug access is lost (ES0548 Rev 4, 2.2.9). No bootloader can repair that. Use
  the bank backend on a G0B1 only where the supply and the reset line cannot fail during an update, and the swap
  backend, which writes no option byte, everywhere else.

## One slot, in place

With one slot (`chunky::in_place`, BOOT-6) the updater writes over the image it replaces. Some lines above move:

- **Point 3 of "What is protected" is weaker.** There is no trial boot and no revert. After a cut or a bad plan the
  device runs a verified release or waits in the updater for the next plan; it never jumps to a slot that does not
  verify. A release that verifies and does not work stays until the next update, so the updater must be reachable
  without the application.
- **The bootloader has a transport**, when it is the updater itself: code that parses input from outside then runs
  with the bootloader's rights. The plan rules and the WireWeaver input path hold there unchanged. With a golden image
  as the updater the bootloader stays free of it. The updater never erases its own pages and never writes option bytes;
  its handles end where the slot and STATE end.
- **Two rules are stricter.** A COPY is refused (`CopyInPlace`), and a chunk is programmed only in a block that this
  plan erased (`NotErased`), so every block can be done again from its ERASE.
- **The progress record** in STATE only says where to go on. It is not trusted: a flag counts when its check over
  header, block and counts holds and the counts fit the header, and whatever it says, the whole image is verified at
  the end and on every boot. The check is a hash without a key, so it stops torn and rotten flash, not somebody who can
  write STATE; the worst they reach is an update that fails once and starts over.
- **The plan kept on the host** (`chunky_ww_host::PlanStore`, the user's cache directory) is not trusted either. It is
  read up to the longest plan of the layout, its descriptor must be the image's, and every WRITE must hold the image's
  bytes. It holds firmware content, as the image file does, and no key. Whoever can change it can only make an update
  slower: the device verifies the whole image.
- **The floor.** A layout with a FLOOR partition keeps the rules below, and a verified image raises the floor at the
  next boot, because valid is confirmed. A layout without one (`Profile::InPlace`, the STM32G0B1CE preset) has no
  stored floor: once the first ERASE ran and the device reset, any image that the seal accepts is installed, an older
  signed release too. Until that reset the node still holds plans to the counter of the image that was there. Such
  a layout does not protect against rollback.

## The version floor

A partition of its own (FLOOR) holds a unary counter: the floor is the number of write units at its start that
have been written to zero (`chunky/src/floor.rs`). It only goes up, one write unit per step, never erased.

- The **bootloader is the only writer**. It raises the floor to the security counter of the image in ACTIVE
  when that image is confirmed, never while it is on trial, so a trial that fails can still revert.
- **A staged image never meets a floor that is behind.** Before the bootloader checks a staged image it verifies
  ACTIVE and raises the floor to it, also when no boot has seen ACTIVE confirmed yet. An older release staged right
  after a confirm is refused at the next reset.
- Every check in the table above refuses an image whose counter is below the floor, on every path that picks an
  image: plan, swap, boot, revert. There is no path that boots "the other image" unchecked.
- One flipped bit in an erased unit cannot raise the floor (a unit counts when more than half its bits are
  zero), so bit rot cannot lock a device out of its own firmware.
- The partition holds `size / write unit` steps (256 on F103 and G0 presets). A counter beyond that is not
  recorded; the signing tool must refuse to issue one (SEC-3).

## Who may write which region

| Region | Bootloader | Application | A plan |
|---|---|---|---|
| Bootloader and public key | never (write-protected at provisioning) | never | never |
| STATE | swap progress, revert | "staged", "confirmed" (on the trial image only) and "withdrawn" (a staged image before the switch starts), through `SwapUpdater` or `BankUpdater` | never |
| FLOOR | raise | read | never |
| ACTIVE | swap and revert | read; it is handed over as `ReadOnly`, a type without a write | read (COPY sources) |
| ACTIVE and STATE in place | the updater: the apply engine and the progress record | not used by chunky; protect them from the application where the part can | ERASE, WRITE on ACTIVE; never STATE |
| DFU, image part | swap and revert | the apply engine | ERASE, COPY, WRITE |
| DFU, spare page (swap backend) | swap | never (the handle is cut short) | never |
| SWAP_BANK option bit (bank backend) | switch and revert | never | never |

In our code these lines are types: a piece of code can only write what it was handed. On the chip they are only
as strong as the chip's protection (next section).

## The plan is untrusted input

`chunky_format` (the types), `chunky/src/plan.rs` and `apply.rs`. A plan can come from anyone, so:

- One encoding per plan: steps have no reserved bytes and no optional fields, an unknown op is an error, and a
  step is handed to the engine as exactly its bytes (`Step::view` checks the lengths; a trailing byte or two
  steps in one are refused).
- A WRITE carries exactly one chunk. A receiver of a stream frames a step from its head
  (`Applier::step_len`), which refuses any other count before the data needs a buffer.
- The header's own fields are outside the seal: geometry id, step count and body length can only make the plan
  refused. The step count and the body length are bounded by the geometry at the start (every block erased,
  every chunk written), and the steps must add up to exactly both at the end.
- Nothing is written before the target's descriptor verifies, and the image staged at the end must have exactly
  the descriptor body the plan announced.
- Steps come in ascending order, an erase before the programs of its block. So each block is erased at most
  once and each chunk programmed at most once per plan, the step count is bounded by the geometry, and a COPY
  whose source was already overwritten cannot be expressed (sources are in ACTIVE, which no step writes).
- Indices are checked against the geometry; the DFU handle ends where the image ends.
- A chunk is programmed only if it reads blank, so a plan cannot make the device program a write unit twice
  (which on ECC flash would plant a faulting word).
- COPY sources and WRITE data must have the hash the step names; the chunk is read back.
- A plan made for another geometry is refused by id (`GEOMETRY_MISMATCH`) on both sides.

What a hostile plan can still do: make the device erase and rewrite DFU (wear, airtime, time) and then fail.
SEC-5 bounds that with a retry budget.

## The WireWeaver input path

`chunky_ww` serves `ww_dfu` (`UpdateNode`, `BootControl`, `Inventory`, `Stage`, `StageBulk`) on the engine above. Every call
comes from a host that may be broken or hostile, over a link that loses requests and replies. What it adds to
the plan rules, and what it does not change:

- **The same engine, the same rules.** The header goes to `Applier::begin` byte for byte. The steps arrive as
  typed calls and reach the engine as `StepOp`s (`Applier::apply_at`), which count against the header's step
  count and body length exactly as their encoded bytes would; ranges, order, blank-only programming, hashes and
  the read-back are the engine's, not the carrier's.
- **Pieces.** A WRITE comes in pieces of at most `max_piece` bytes into one chunk buffer. A piece is bounded
  before it is copied (length against `max_piece`, offset and length against the chunk, `dst` against the
  geometry), must continue exactly where the chunk stands, and must name the same `dst` and hash as the pieces
  before it. Nothing is written until the chunk is complete, its hash checked by the engine.
- **The bulk stream.** `StageBulk` delivers the body as segments of bytes; `chunky::StepStream` frames them into
  encoded steps for `Applier::step`, the reader of an encoded plan. It buffers one step at most (13 + a chunk) and
  refuses a step from its head, before a byte of its data is buffered: an unknown op, a WRITE whose count is not
  one chunk, a step when none is left, a step longer than what is left of the header's body length. A segment is
  bounded before it is used: longer than `max_piece` or past `total_len` (the header's body length, checked at
  `begin_bulk`) fails the session; at any offset but the one the node is at it is a gap and touches nothing. A
  failed session is over: nothing more is accepted until a new `begin`, and `finish` answers the failure. Staging
  is `finish`, the same check of the whole image as for steps. The `event` stream carries progress only, bounded
  to `EVENTS_MAX` queued events. On the host, `plan_ack` and `resume_byte` only say where to send from: a
  node that lies about them costs the host resends, bounded by `max_lost`, and never changes what is sent. A device
  that answers after a lost link is asked for its chunk hashes before the host takes an image for staged or running.
- **Resends.** A call for a step already run is answered `Ok` only when it is one of the last `RESEND_WINDOW`
  steps, it is exactly that step (op, chunks, hash) and, for a program, the chunk in DFU still has that hash; a
  resent piece only when its bytes are the ones in the chunk (or in DFU). No resend makes a flash operation.
  Anything else under an old index is `StepMismatch`, a later index `OutOfOrder` with the step expected.
- **Sessions.** One at a time, in RAM. The same header byte for byte resumes it; any other header while it is
  open is `Busy`. A reset ends it, and the flash stays the only progress record. In place the progress record brings it
  back at an ERASE.
- **The floor.** `begin` checks the image against `max(floor, counter of the running image)` once the running
  image is confirmed, so a host cannot use the time between a confirm and the next reset, when the bootloader
  has not yet raised the floor, to stage an older release through this node. The bootloader closes the same window
  for an application that stages behind the node's back ("The version floor").
- **Boot state.** `confirm` writes only on the trial image; `revert` on the trial image only refuses later
  confirms (the next reset reverts), on a staged one it withdraws it before the switch starts.
- **Garbage.** Hostile call sequences, bulk calls among them, and hostile bulk streams (truncated, oversized,
  changed, a second plan behind the body, segments out of order), with power cut anywhere in them, are fuzzed
  (`chunky_sim/tests/fuzz.rs`, `ww_calls_from_a_hostile_host`, `bulk_streams_from_a_hostile_host`): nothing panics, nothing outside DFU's image part
  changes except STATE by a finish or a withdrawal, and an honest update settles afterwards.

What a hostile host can still do here: what a hostile plan can (erase and rewrite DFU, then fail), withdraw a
staged update (`revert`), keep the trial image from being confirmed over the link (the application's own
self-test confirms it anyway), and read the manifest. `BootControl::reboot` is the firmware's, outside this crate.

## What each attacker can do

**Someone on the network or the transport, or a hostile server.** Cannot install anything unsigned, cannot roll
back below the floor, cannot install another product's firmware. Can withhold updates, replay a real release
(refused if below the floor, harmless if not), and burn flash cycles with plans that fail (SEC-5).

**Bad luck: power loss, a flaky link, bit rot, a broken image.** The simulator cuts power at every flash
operation of a whole update on every family model and checks that the device then boots a verified release
(`chunky_sim/tests/sweep.rs`); in place that it does or waits in the updater, and that the next plan completes
(`chunky_sim/tests/in_place.rs`). A release that does not confirm is reverted after one trial boot. ACTIVE that
stops verifying after it was confirmed ends in recovery (no jump), not in a boot loop; falling back to the
previous image is BOOT-4.

**Code execution in the application** (a bug in the firmware, exploited). This is where the families differ:

| Family | What it can do | What it cannot do |
|---|---|---|
| **F103** | Everything, in the end. There is no RDP level 2: the application can rewrite the option bytes, lift the write protection and replace the bootloader. Signed boot on F103 protects against the network and bad luck only | — |
| **G0** | Erase or scribble ACTIVE, DFU, STATE and FLOOR: a denial of service that ends in recovery; erase FLOOR and bring back an older signed release | With RDP level 2 (option bytes frozen) and the bootloader write-protected: run anything unsigned after a reset, change the key |
| **H7** | As G0; and program SWAP_BANK, which boots the other bank's release if it verifies at or above the floor and ends in recovery if not | As G0, with RDP level 2 and secure user memory |
| **RP2350** | Scribble the other partition | Boot anything unsigned or rolled back: the boot ROM checks signatures and the OTP rollback version (BOOT-3) |

So on parts without isolation the floor holds against the network, not against code execution in the
application; and unsigned code never survives a reset wherever the bootloader itself is protected. SEC-6 sets and
checks that protection per family.

**Physical access with a debug probe.** Out of scope until SEC-6: an unprotected chip is simply reflashed.

## Building without signatures

Small-flash builds can leave the verifier out. It is a build option with a name, never a default:

- `chunky` and `chunky_swap` have features `ed25519` and `unsigned`. Neither chosen is a compile error; both on
  a firmware target is a compile error.
- An unsigned image carries the same descriptor with scheme 2 and, in place of the signature, the SHA-256 of
  the domain string and the body, then 32 zero bytes. Image SHA-256, product, geometry and the version floor
  are checked exactly as before.
- The scheme is inside the sealed body. A body naming another scheme is refused (`WrongScheme`) by the cheap
  check before any seal is checked, and again after the seal from the sealed decode; a body that lies about its
  scheme fails its seal. A signed device cannot be talked down to
  unsigned, and an unsigned build has no way to accept "signed" images it cannot check.
- The device says so in its manifest header; the planner returns `Warning::UnsignedDevice` for every such
  device and refuses to plan a release sealed the other way.

**What unsigned means, plainly: it protects against bad luck and broken transfers, not against anyone who can
talk to the device.** Whoever reaches the update channel can install any firmware that has the right product id
and a counter at or above the floor. Use it only where that channel is physically yours.

Flash saved by leaving the verifier out, per family: to be measured (SEC-8).

The preset `stm32g0b1ce` is for unsigned images only: its bootloader region is 16 KB, and a swap bootloader without the
verifier takes 13 KB of them. A device that is to check signatures later starts with `stm32g0b1re` (24 KB), because a
change of the layout moves every partition and needs a debug probe.

## Keys

- One Ed25519 release key per product line. The private half stays on a hardware key with an offline paper
  backup; signing is a separate step from building and planning (SEC-3). Until then the prototype signs with a
  key file the CLI creates with mode 600, and never prints it.
- Tests derive throwaway keys from fixed seeds. They are in no way secret and must never be provisioned; SEC-3
  adds a build-time marker so they cannot verify on a release build.
- Rotation (two key slots in the bootloader, a signed revocation counter) is SEC-3. Today a lost key means a
  wired reflash of every device.
- Devices have no identity key yet. Whether the planner needs an authenticated manifest at all is SEC-4: every
  COPY and WRITE is verified on the device, so a forged manifest only wastes a transfer.

## Findings so far

- **embassy-boot erases its state page while the page still says "swap".** If that erase is cut by power loss
  so that the magic survives and the progress words do not, the next boot runs swap steps again over partitions
  that are already swapped, and both images are lost. Found by the G0 sweep. `chunky_swap::Guarded` writes zeros
  over the magic before every state erase, so a torn erase reads as "boot". Reproduced stand-alone on stock
  embassy-boot 0.7.0 and git master (BOOT-5, `embassy_torn/REPORT.md`): about a quarter of all word-granular tears
  of the state erase end with a mixed ACTIVE, on the revert path and on `mark_booted` alike. Worth reporting
  upstream.
- **embassy-boot writes its "progress invalid" word a second time on some paths.** Confirmed in the BOOT-5
  model: a cut after the invalidating write and before the erase lands makes the next boot's revert write it again
  (`prepare_boot` does not check first; `set_magic` does). Zeros over zeros are
  harmless; on H7 zeros over a torn word may leave it faulting. All state reads go through `Masked`, so it reads
  as zero either way. To be confirmed on hardware (ECC-2).
- **A confirm outside the trial rewrote STATE.** `SwapUpdater::confirm` called embassy-boot's `mark_booted` in
  every state: on a confirmed image it erased and rewrote STATE for nothing (wear, and a cut there tears it), on a
  staged one it silently withdrew the update. Found by the `ww_dfu` fuzzing (a host may call confirm any time).
  It now writes only on the trial image.
- **A cut while a staged image is withdrawn can report "reverted".** embassy-boot writes its "progress
  invalid" word before "boot"; cut there, the bootloader takes it for a swap begun and runs a revert of one that
  never moved a page. ACTIVE stays the old release and verifies (swept on both backends, every cut); only the
  report says "reverted" where "confirmed" was meant.
- **A reverted update can read as "confirmed" rather than "reverted"** when power is lost at the very end of
  the revert. The image and the floor are right; only the report is lost. The application compares the running
  version with the one it staged (SEC-5).
