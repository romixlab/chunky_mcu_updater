# Features

The only status tracker of this repository. Status: ✅ done · 🚧 partial · 📋 planned · 💡 idea · 🐛 bug.
IDs are stable: never renumbered, never reused. New ids come from `tpm work claim AREA`.

## GEO — flash geometry

- ✅ **GEO-1 flash-geometry-asserts** — `FlashGeometry` (chunk, erase, write, STATE/FLOOR/ACTIVE/DFU) checked in a
  `const`: sizes divide each other, a chunk holds the descriptor, the write unit fits the family, partitions are
  aligned and disjoint, DFU and STATE are big enough for the backend, erase size is uniform across each partition
  (`checked_on` with the chip's erase runs). The geometry id travels in manifest, plan and descriptor
  (`GEOMETRY_MISMATCH`). Where the numbers come from is GEO-2; `chip-custom` is the way in for a hand-made one. Bank layouts: ACTIVE and DFU are the same span of two banks, no partition crosses a
  bank, STATE holds the log; written with the swap bit clear, `swapped()` gives the addresses with it set. The
  H743ZI preset is final (BOOT-2); the RP2354 preset gets its final layout with BOOT-3.
- ✅ **GEO-2 flash-series-layout** — `chunky::series`: a `series-*` feature (stm32f1, g0, g4, l4, h7, rp235x)
  picks the series of a firmware build; a build without one (or `chip-custom`) is a compile error. Per line
  (sub-family) the crate knows the write unit and rule, the ECC fault, how a bank is picked, and the erase size
  by density and bank mode (F1 1 KB up to 128 KB and 2 KB above, connectivity line 2 KB; G47x 2 KB dual and
  4 KB single; L4+ 4 KB dual and 8 KB single; H74x/H75x 128 KB, H7A3/H7B3/H7B0 8 KB with 128-bit words; banks
  1 MB apart on H7 and 256 KB apart on G47x). The application gives the `Chip` (line, flash size, bank mode) and
  its `Board` (profile, bootloader and config size, chunk, image size `Max` or `Exact`, factory slot);
  `Layout::checked` computes the partition table in a `const` and every inconsistency is a build error with its
  reason (bank swap on a single-bank part or a line without it, a part that does not exist in that size or
  bank mode, erase size mismatch, uneven sectors, an image or factory slot that does not fit, sizes off the
  erase unit, the RP boot ROM off RP, a swap across two banks that are apart). Profiles: embassy-boot swap, bank
  swap, RP boot ROM, in place with the updater in the bootloader or in a golden image (BOOT-6), and as a layout
  slot a factory slot (BOOT-7). On a G0B1 code must end at the bank border (ES0548 2.2.10): `Layout::code_end`, a
  build error when ACTIVE of two slots crosses it, and `payload_from_elf` refuses code behind it in place.
  `embassy_stm32_chip!` reads flash size, erase size, write size and bank layout from embassy-stm32's
  `FLASH_REGIONS`, without a dependency on the HAL. The old presets are worked examples computed this way
  (F103CB, F103CB with golden, G071RB, G0B1RE one bank / bank swap / with factory, G0B1CE swap / in place, H743ZI, H7A3ZI,
  RP2354).
  Tests: the layout matrix (every line, sizes, bank modes, profiles, factory, config), 40 real parts against
  embassy-stm32's metadata, compile-fail cases with their messages (`chunky/tests/build_errors`), an update and
  a revert of the worked examples on the simulator. Open: `chunky layout` in the CLI for parts that are not a
  preset; the macro is checked by hand against embassy-stm32 0.6.0 (nine chips), a firmware crate in the
  repository will hold it (HW-1); the factory, golden and config regions are not in the geometry id.

## MAN — device manifest

- ✅ **MAN-1 chunk-manifest** — per chunk of ACTIVE and DFU: truncated SHA-256, blank, or unreadable (ECC). Computed
  fresh every session; it is the only progress record, there is no journal. Now in format 2 (MAN-2).
- ✅ **MAN-2 manifest-v2** — aligned with upstream PR #1: implicit chunk order (no index) and 8-byte hashes,
  SHA-256/64 instead of MD5/64 (the device already has SHA-256). `chunky_format::ManifestHeader` (13 bytes: `CKM2`,
  format 2, backend, scheme, geometry id, chunks) and a `ChunkEntry` per chunk, ACTIVE then DFU: `0` + 8-byte
  hash, `1` blank, `2` unreadable, so a blank with a hash cannot be written. The server's parser takes exactly
  `2 * chunks` entries and nothing after them; what it accepts encodes back to the same bytes (property test).

## PLAN — plan format

- ✅ **PLAN-1 plan-wire-format** — header with the target's descriptor, then ERASE / COPY / WRITE steps; strict
  parser, one encoding per plan. Format 1 had 24-byte steps; since PROTO-3 it is format 2 (`chunky_format`):
  145-byte header with step count and body length, ERASE 3, COPY 13, WRITE 13 + one chunk.
- 💡 **PLAN-2 pull-mode** — the release ships a signed target manifest, the device diffs locally (no_std planner and a
  hash -> chunk lookup) and fetches chunks by hash from a dumb content-addressed store (HTTP, CDN, MQTT); no device
  signing key needed for planning.
- 💡 **PLAN-3 broadcast-update** — one plan to a whole fleet in one transmission: nodes on the same version get the
  same plan (bulk delivery), each checks every step and asks only for what it missed; optional parity fragments
  (idea from LoRaWAN FUOTA TS004, our own format). CAN fits best (one broadcast id, per-node acks staggered by node
  id); also radio multicast and UDP multicast. Node group selector: product, geometry, version, manifest digest.

## APPLY — apply engine

- ✅ **APPLY-1 apply-engine** — runs an untrusted plan against DFU over `embedded_storage`: descriptor first,
  ascending steps, blank-only programming, hash checks on COPY sources and WRITE data, read-back, full image
  verification, then "staged". One chunk of RAM. On format 2 the steps are read with `Step::view` (a WRITE's data
  a slice of the step, no copy), each `step` call takes exactly one encoded step, a WRITE exactly one chunk, the
  header's step count and body length are bounded by the geometry and must be met exactly; `step_len` frames a
  step from its head for a receiver of a stream and refuses a WRITE count that is not one chunk before the data.
- ✅ **APPLY-2 apply-resume** — what ww_dfu (STD-12) promises, without a journal: `Applier::apply` takes a step as
  a typed `StepOp` (a carrier with one message per step) under the rules and the body accounting of the encoded
  form; `Applier::apply_at` takes its index, refuses one ahead (`Ahead { expected }`), and answers a resend of one
  of the last `RESEND_WINDOW` (8) steps that is the same step (op, chunks, hash) and whose chunk still reads back
  with its hash with `Applied::Repeat`, no flash operation; anything else under an old index is `NotSameStep`.
  `Applier::is_plan` tells the same session by its 145 header bytes (SPEC §9.2); the session lives in RAM, and
  after a reset the device hashes again and the planner sends what is left (§9.1). Tested through `chunky_ww`
  (`chunky_sim/tests/ww.rs`). In place the session survives a reset in the progress record (BOOT-6).

## ECC — torn words on ECC flash

- ✅ **ECC-1 try-read-masked** — `EccError` on the flash error, `try_read`, and `Masked` (faulting units read as
  zero) for everything that reads flash a power cut may have torn.
- 🚧 **ECC-2 ecc-fault-handlers** — the real thing on hardware: G0 NMI and H7 BusFault handlers behind
  `EccError`, and a power-cut test on a Nucleo. G0 half written for the power-cut bench (HW-3, B129A):
  `bench_fw_common::ecc` (the NMI checks and clears FLASH_ECCR/ECCR2.ECCD, counts the fault and its address in the
  report; a read that ran into it returns an error with `is_ecc`). Run on hardware (HW-4, `reset-3-guarded`): it
  caught up to 49 double errors in one boot and the bootloader carried on. The reader as a library crate a real
  bootloader can use, G0 and H7: WireWeaver's `ww_ecc_flash` in strict mode (`EccSafeFlash::new_strict`, H7
  bus error ignored under FAULTMASK + BFHFNMIGN, then `DBECCERR`; G0 through its NMI hook) fails a read of a torn
  word with `Error::Ecc`, and chunky's feature `ww-ecc-flash` implements `EccError` for it (tested through
  `try_read` and `Masked`, `chunky/tests/ww_ecc_flash.rs`). For the B135 (H72x) bootloader and app. Open: the H7
  path on a board (wire_weaver `examples_mcu/ecc_flash_h7`, a scratch word programmed twice), then a power-cut
  test on a Nucleo.

## SEC — security

Design: [SECURITY.md](SECURITY.md).

- ✅ **SEC-1 signed-descriptor** — 128-byte descriptor at the end of ACTIVE (product, version, security counter,
  geometry, SHA-256), Ed25519 with a domain string, strict verification. Format 2 (PROTO-3): a 64-byte body and a
  64-byte seal over `chunky image descriptor v2` and exactly the body's bytes; `Trust` is the `SealCheck`, and
  the seal is checked before the body is decoded and used (`open_descriptor`), then product, geometry, floor.
  Before the seal, refusals that need no key on the raw bytes (magic, format, scheme, reserved, image length),
  so junk never costs a signature verification (a counting `SealCheck` test).
- ✅ **SEC-2 version-floor** — unary write-once counter in its own partition, raised only by the bootloader when an
  image is confirmed, enforced on every path that picks an image; robust against a single flipped bit. Raised before
  a staged image is checked, so an older release staged right after a confirm is refused too.
- 📋 **SEC-3 release-key-handling** — private key on a hardware key, signing apart from building; two key slots
  and a revocation counter; test keys cannot verify on a release build; the signer refuses counters the floor
  cannot hold.
- 📋 **SEC-4 device-manifest-auth** — device identity and session freshness, if the planner needs them at all.
- 📋 **SEC-5 retry-budget-last-result** — per-version retry budget and backoff, last-result reporting, a cap on
  erases per day against a hostile or broken server.
- 📋 **SEC-6 provisioning-protection** — WRP/RDP and friends per family, set and checked; F103 has no RDP2.
- 📋 **SEC-7 security-pass** — the pass on the top model over everything above. The prototype was built on Opus.
- 🚧 **SEC-8 unsigned-build-option** — `ed25519` / `unsigned` features without a default, scheme inside the sealed
  descriptor, signed devices refuse unsigned images, manifest carries the scheme, planner warns and refuses a
  mismatch; on `ww_dfu` the node says its scheme in `NodeInfo::seal` (NET-1). Open: flash saved per family
  (measure), the CLI warning (CLI-1), whether CRC32 instead of the image SHA-256 saves anything.

## SIM — simulator

- ✅ **SIM-1 family-flash-sim** — NOR flash with the write rules of F1 (half-word once or zero), G0 (64 bit once,
  ECC), H7 (256 bit once, ECC) and RP2350 (bits to zero); torn writes and erases; ECC faults; a power cut at any
  write or erase; a rule broken by our code panics. Two banks with a SWAP_BANK option bit: addresses are as the
  CPU sees them, the bit takes effect at reset, programming it is an operation a power cut can hit.
- ✅ **SIM-2 power-cut-sweeps** — a cut at every flash operation of a whole update (stage, swap, trial, confirm or
  revert), several ways of tearing each, per family, with chunk equal to and smaller than the erase unit; property
  test with up to four cuts per update. One update loop for every backend (`Device<M, B>`, `tests/common`): the
  swap and the bank backend run through the same checks. In place has a loop of its own (`tests/in_place.rs`), where
  a device may also wait in the updater, with and without damage to the progress record.
- ✅ **SIM-3 parser-fuzz-proptests** — `chunky_sim/tests/fuzz.rs`, proptest, `just fuzz [CASES]` (20000 per property;
  `CHUNKY_FUZZ_CASES`, a small default in `just test`). Garbage and mutated real input into `open_descriptor` (both
  `Trust` kinds; a mutated sealed descriptor is never accepted), the plan header (fixed and ShrinkWrap readers
  agree), `Step::view` and the stream framing, the server's manifest parser (what parses encodes back to the same
  bytes). The apply engine gets 1 to 4 rounds of hostile plans (steps dropped, duplicated, swapped, retargeted, WRITEs
  of junk with their right hash, wrong sizes, byte edits, junk bodies, header edits, counts fixed up or not), each
  round with a power cut, on every family and both backends, signed and unsigned. Checked after each round:
  nothing outside DFU's image area and the state region changed, staged only when DFU holds the release, and an
  honest update then settles. Programming a non-blank unit panics in the simulator.

## SRV — server

- ✅ **SRV-1 planner** — per erase block: skip, program the blank chunks, or erase and program; COPY from anywhere
  in the running image, else WRITE. Refuses geometry and scheme mismatches. Stats per plan. In place (SPEC §8.4): no
  COPY, every block it programs is erased first, the descriptor last.
- ✅ **SRV-2 blob-store** — content-addressed by chunk hash, in memory and in a directory (checked on read).
- 📋 **SRV-3 rollout-control** — device table, targets per group, known-bad marks, automatic stop of a rollout.
- 💡 **SRV-4 delta-shrinkers** — linker order (stable code first) and compressed WRITE chunks, measured first.
- 📋 **SRV-5 collision-fallback** — 8-byte chunk hashes (MAN-2) collide for someone who controls the contents of
  both images (about 2^32 work): the planner may skip or COPY a wrong chunk, and the update fails at the end
  every time (liveness only; the full SHA-256 under the seal holds). After a failed apply (`WrongImage`,
  `HashMismatch`) for a release, plan the next one for that device without COPY and without skipping. The blob
  store is keyed by the same 8 bytes: key it by the full SHA-256 so two colliding chunks cannot replace each
  other (P2625#15oct-0923d).
- ✅ **SRV-28 elf-payload** — `payload_from_elf`: the `PT_LOAD` segments of an ELF at their load addresses in
  ACTIVE (`flash_base` per family), gaps `0xFF`; refused when a segment lies outside the image area, the image
  does not start at ACTIVE, or code lies behind the preset's `code_end` (GEO-2).

## BOOT — boot backends

- ✅ **BOOT-1 swap-backend** — embassy-boot, unmodified: staged image verified before the swap, ACTIVE verified on
  every boot, one trial boot, revert, floor raised at confirm; ECC faults masked; state erases guarded. Driven end
  to end in the simulator. `confirm` writes only on the trial image (it used to rewrite STATE in any state, and
  withdraw a staged image: found by the ww_dfu fuzzing, NET-1); `unstage` withdraws a staged image before the
  swap starts (both backends; a cut in it on the swap backend can report "reverted", SECURITY.md findings).
- ✅ **BOOT-5 embassy-torn-erase-repro** — stand-alone reproduction of the embassy-boot torn state-erase bug
  (`embassy_torn/`, report in `embassy_torn/REPORT.md`): stock 0.7.0 and git master both lose the images, the
  zero-the-magic-first guard survives every tear. Upstream: issue embassy-rs/embassy#7235 accepted 21 Oct 2026,
  the fix PR 7329 checked here with 0 bad (`REPORT.md` "Upstream fix, checked").
- 🚧 **BOOT-8 embassy-boot-fuzz** — a power-fail fuzz test for embassy-boot, to offer upstream: flash models of
  every family embassy-boot-stm32/-nrf/-rp runs on (write unit, sectors, erase value, overwrite rules, ECC, torn
  programs and erases, from the reference manuals), the model, layout and scenario all chosen by the input, real
  `BootLoader` and firmware updater, invariants checked after every cut; `cargo test` without a fuzzer plus a
  cargo-fuzz target. Lives in embassy's tree (`embassy-boot/tests/`), not here; P2625 release
  `embassy-boot-fuzz`. On embassy branch `upstream/boot-fuzz` (d17a8de9a, e483ee283): 19 models from the
  reference manuals. It reproduces #7235 with the fix reverted, and finds the L0 brick and L1 silent non-update
  (erase value 0x00), a U5/WBA/L5/U3 brick after one cut (the revert tail writes zeros over zeros, refused), nRF
  writes per word beyond n_WRITE after two cuts, an H7 fault after PR 7329's magic overwrite, a cut inside
  `mark_booted` reading as Revert, and on byte-wide flash a torn magic reading as SWAP.
- ✅ **BOOT-2 bank-swap-backend** — `chunky_bank`: hardware bank swap behind `BankSwitch` (the SWAP_BANK option
  bit). The other bank is verified (image, floor, and that it holds this bootloader) before the bit is programmed,
  ACTIVE on every boot, one trial boot, revert by flipping the bit back after verifying what it goes back to;
  nothing is copied and the old release stays in place. State is a log of write-once flags (one write unit each),
  erased only when used up, header zeroed first. Sweeps green on H7 rules with 2 KB chunks in big sectors, from
  either bank, with a used-up log, on G4-like flash, and on the real STM32H743ZI preset. Simulator only: the
  hardware side is HW-2.
- 📋 **BOOT-3 rp-bootrom-backend** — RP2350/RP2354 boot ROM A/B with try-before-you-buy.
- 🚧 **BOOT-6 in-place-golden** — one image slot, updated in place (DESIGN §18, SPEC §8.3) by the bootloader
  (`Profile::InPlace`, no FLOOR) or by a small golden image at its own address, so that the bootloader stays
  transport-free (`Profile::InPlaceGolden`, 90 KB for the application on an F103CB against 52 KB with A/B).
  `chunky::in_place`: the slot is valid or not, no trial, no revert. `chunky::progress`: the record of SPEC §9.3, the
  plan header and one write-once flag per finished block, one erase per plan; after a cut `begin` answers the ERASE to
  go on from, and without a readable record the host reads the manifest again. COPY and a WRITE into a block that the
  plan did not erase are refused. Preset STM32G0B1CE (64 KB bootloader, 438 KB slot). `chunky_ww` starts without a
  valid image. The feature `in-place-only` leaves the code for two slots out of such a bootloader. Its sweeps
  (`chunky_sim/tests/in_place.rs`) pass with 500 seeds. Host side: `chunky_ww_host::flash_in_place` (NET-2). Open: a
  firmware, a plan stored on the device (SPEC §8.2), COPY from later blocks.
- 💡 **BOOT-7 factory-restore** — a signed image linked for ACTIVE in a slot of its own, copied in by the
  bootloader as the last resort, and a COPY source for deltas. The layout slot exists (GEO-2, `Board::factory`,
  with every profile; per bank with bank swap) and fails the build where it does not fit; nothing reads or
  protects it yet.
- 💡 **BOOT-4 rot-fallback** — ACTIVE that rots after it was confirmed falls back to the previous image instead of
  recovery. Cheapest on the bank backend, where the previous image is one bit away.
- 🚧 **BOOT-8 embassy-boot-fuzz** — the embassy-boot power-fail test (`embassy-boot/tests/power_fail*` on the fork's
  `upstream/boot-fuzz`) driven by a coverage-guided fuzzer: `embassy-boot/fuzz/` (own `[workspace]`, never built by
  embassy CI, libFuzzer through cargo-fuzz), the same byte string as `POWER_FAIL_REPLAY` (byte 0 picks one of the 19
  flash models), seeds made from the sweep scenarios, a dictionary of the step bytes, known classes counted not
  crashes (`POWER_FAIL_KNOWN_CRASH` makes them crashes). On the branch `upstream/boot-fuzz-afl` in `~/git/embassy`;
  a 5 min run on main finds only known classes (it found a simulator bug with more than 62 downloads, fixed in scenario.rs with a regression test), with 153d2e802 (#7235 fix) reverted it finds #7235. Not done: the
  AFL++ target (cargo-afl 0.18.2 does not build here, AFL++ 4.40c refuses LLVM 23), pushing to the fork (the
  person's go), the upstream PR.

## CLI — command line

- ✅ **CLI-1 chunky-cli** — `chunky` (crate `chunky_cli`): keygen (seed file mode 600, refused when readable by
  others), pubkey, image build/info, manifest, plan (`--from` image or `--manifest`, skip/copy/write stats,
  `-o` plan file), store add/ls, chips, completions (bash, zsh, fish; chip names with help). `--version` has
  the git SHA and build time, colour off without a TTY or with `NO_COLOR`. Key files, `Manifest::of_running_image`
  and `DirStore::list` are in `chunky_server`. Open: the Python wrapper (PY), no progress bar (nothing here takes
  seconds), completion of store ids is not live.
- 💡 **CLI-2 pypi-wheels** — the Rust tooling (chunky CLI, later the WireWeaver C generator) as binary wheels on
  PyPI, so C users run it with `uvx` and need no Rust toolchain. Publishing needs the user's OK.

## NET — transport

- 🚧 **NET-1 wire-weaver-transport** — the update API over WireWeaver, no COM ports: WireWeaver `ww_dfu` (STD-12)
  on the chunky core. Device side done for scenario `2C-APP-STEP`: `chunky_ww` (no_std, no embassy, no board)
  serves UpdateNode, BootControl (all but `reboot`, the firmware's), Inventory and Stage on `Applier` and any
  `BootBackend`; the firmware's handlers forward. WRITE pieces put together into one chunk, resends within
  `in_flight` (up to `RESEND_WINDOW`) answered and skipped (APPLY-2), a finish answered again, resume by header,
  `Busy` for another plan; `ApplyError` mapped onto `ww_dfu::Error` (`Custom(1)` = `CUSTOM_NOT_BLANK`, the host
  plans again); in place `Role::Bootloader`, `Profile::InPlace` and no `app` while the slot is not valid (BOOT-6);
  `NodeInfo` with product id and seal from the running image (verified at start) and the floor as
  `max(floor, running counter)` once confirmed; slot manifest digest = `chunky::manifest::slot_digest`, the same
  as `Release::manifest_digest` on the server. Tested on the STM32H725IG layout (`chips::STM32H725IG`, B135):
  whole updates with lost requests and replies at `in_flight` 1 to 8, a power cut at every flash operation, the
  error paths one by one, hostile call sequences (`fuzz.rs`), the bank backend. StageBulk and the `event`
  stream are NET-3. Open: on hardware with B135 (vb135 BOOT-2).
- 🚧 **NET-2 ww-dfu-host** — `chunky_ww_host`, the host side of `chunky_ww`: `Node::open` (NodeInfo, layout from
  the chip presets by geometry id), `Node::stage` (manifest over `Inventory::chunks`, plan, steps with up to
  `StageLimits::in_flight` in flight, lost replies resumed from `Stage::progress`, `OutOfOrder` followed,
  `HashMismatch` resent, `CUSTOM_NOT_BLANK`/`SourceMismatch`/`Ecc` planned again after an abort, `finish`),
  `reboot_into_trial` (a `Reconnect` finds the device again), `wait_confirmed` (Confirmed or Reverted),
  `flash` for all of it, `seal_for_node` (product and seal scheme from NodeInfo). Timeouts from the layout:
  an ERASE step covers the slowest erase of one block (`max_erase_time`: STM32H7 4 s per 128 KB sector,
  DS13313), the boot state calls a confirm's STATE erase (B135 confirms on the first request after the reboot),
  the reboot the swap. End-to-end tests over `in_process` USB HS on the simulated B135
  (`tests/e2e.rs`). The CLI is `chunky_ww_cli`, registered as `ww chunky` and run by `ww dfu flash`, and the
  `ww-chunky` binary over it; wire_weaver's `ww dfu status/confirm/revert` (CLT-33). Open: the version
  from the ELF (ww_firmware_info's summary is not in the ELF as data), the known-ACTIVE digest shortcut
  unused by `stage`, measuring on the B135 (erase stall, swap time).
  Two slots: a reset or a lost link during the download does not end `flash`. `stage_two_slots` finds the device again
  (`BootTarget::App`), offers the same plan header, and plans again when the device lost the session with its RAM; such
  a plan does not count against `max_replans`. Before that it looks at what the device runs: the new image staged, on
  trial, confirmed or reverted (lost after `finish`) ends the download, a foreign image is `OtherImage`. Limits:
  `max_lost` lost links in a row that left no less to send, `Timeouts::reboot` per search, `max_offline` (10 minutes)
  for all searches. Then `StillOld` names the cause and says that the old image runs, or `MayBeStaged` after `finish`.
  The loop is `transfer.rs`, shared with one slot. Tests: `tests/resets`. On an STM32G0B1 with two slots, resets 1.5, 4
  and 7 s into a CAN download and 4 s into a USB one all went on by themselves (29 to 44 s in all).
  One slot (BOOT-6): `flash` turns to `flash_in_place`. It reboots the application into its updater, finds the device
  again, sends the plan, and waits for the application with the new version. After a lost link or a power cut it goes
  on with the plan at hand, from the ERASE that `begin` answers. `PlanStore` keeps the plan on disk under the hash of
  the image, for a new host process; the manifest is read again only when the plan or the device's record is missing.
  On a CAN bus (`--can BUS:NODE`) the CLI follows the device by its unique id (`can_reconnect.rs`). Tests with paused
  time on the simulated B129A (`tests/one_slot`). Open: a test of `can_reconnect.rs` on a
  simulated bus, a run on hardware.
- ✅ **NET-3 ww-dfu-bulk** — the plan in one stream, for links where a round trip costs seconds (LoRa, LTE-M,
  CAN): `ww_dfu`'s `StageBulk` (scenario `2C-APP-BULK`) and the `Stage::event` stream. Device: `ChunkyNode`
  serves `begin_bulk` and the `plan` segments on the same session as `Stage`; `chunky::StepStream` frames the
  body into steps for the engine (one step buffered, `buf_len` = a chunk of scratch + 13 + a chunk), refused
  from its head when it breaks the plan. Acknowledged at the end, on a gap (once) and every `ack_every` bytes;
  a failure ends the session and is answered by every later segment and by `finish`; the same header resumes at
  the step in flight (`resume_byte`); `begin` and `begin_bulk` take a session over from each other at a step
  boundary. `next_event` gives up to `EVENTS_MAX` (4) events: Hashing, Applying, Verifying (progress of a kind
  replaces the last), Finished, Failed. Tested on the STM32H725IG layout: odd segment sizes, resume mid-WRITE,
  each refusal, a lying body length, a lossy link with swapped segments and drops, a power cut at every flash
  operation, hostile streams and bulk calls (`fuzz.rs`). Host: `Node::stage` sends by `Delivery` (`Auto`: bulk
  when the node offers it and `limits` took `BULK_RTT`, 20 ms, or more; CLI `--send`); `chunky_ww_host::bulk`
  streams segments of `max_piece` on the `plan` credit sink (it resends what the link lost), reads `plan_ack`
  (Gap: `begin_bulk` again, resuming at `resume_byte`; a session lost with a reset: NET-2 plans again; NotBlank,
  SourceMismatch, Ecc: plan again); reads (node, manifest, limits, boot state) are retried on a lost reply. e2e on the simulated B135
  (`chunky_ww_host/tests/e2e.rs`): bulk over USB, a replan, a slow UDP link losing and swapping datagrams, a link
  cut for a second, a power cut at every flash operation of the apply, resets in the download
  (`tests/resets`). The ww_stdlib transcripts are the spec: `chunky_follows_the_2c_app_bulk_transcript` runs `2C-APP-BULK`'s call sequence (a
  host restart mid-stream, the sink's session continued, `plan_ack` Complete, events) on chunky's node. Open:
  on hardware with B135 (vb135 BOOT-2), a link with a seconds-long round trip.

## PROTO — shared protocol spec

- 🚧 **PROTO-1 protocol-spec** — SPEC.md drafted for upstream (rmskkn/chunky_mcu_updater, agreed with Roman Skakun
  on PR #1, 13 Oct 2026): layer 0 (manifest, plan, steps, state machine) in octets with explicit byte order,
  versioned, generic over erase unit, write unit and chunk size; integrity, signing, A/B and in-place profiles and
  transport framing as layers on top; three delivery modes (A/B live, in place from a stored plan, in place live),
  per-step and bulk delivery, stored form = wire form, resume rules, the in-place planner rule; vectors/ folder with
  firmware pairs; open points: hash length, Ed25519, release-time signing, version floor and seq. The WireWeaver
  carrier is `ww_dfu` (WireWeaver STD-12). Segmentation is the transport's: CAN and Modbus do not aggregate.
  Drafted for format 2 ([SPEC.md](SPEC.md), local only, nothing posted upstream): descriptor 64 + 64, plan
  header 145, ERASE 3 / COPY 13 / WRITE 13 + one chunk, manifest v2, little-endian; the receiver's checks in the
  landed order (refusals that need no key on the header and the raw descriptor bytes, then the seal over the
  exact body bytes, then decode and product, geometry, floor); stream framing with the WRITE count bound, the
  position order, three delivery modes with the in-place planner rules (no COPY from a block at or before the
  destination's, every programmed block erased), resume (re-plan from the manifest; session resume by the header
  bytes, APPLY-2; in place restart at the ERASE of the block in flight), segmentation left to the carrier (CAN
  8 B, Modbus 253 B, `ww_dfu` pieces), the planner-made vectors annotated. The record of a live updater in place is
  in §9.3. Next: Roman reviews; the journal format of a stored plan (BOOT-6).

- 🧪 **PROTO-3 typed-plan-format** — spike: plan header, signed descriptor and steps as ShrinkWrap types with a
  fixed little-endian layout (`chunky_format`, format 2): one schema, read by the ShrinkWrap path (app, full
  bootloader with WireWeaver), by the fixed-layout fast path `#[derive_shrink_wrap]` generates for such types
  (WireWeaver SW-44: offset consts, `from_fixed`, no `BufReader`) for a minimal bootloader, and by the C reader
  generated from the same derive (`chunky_format/c/chunky_format.h`). `signed!` stamps a `Signed<T>` envelope:
  the body's encoded bytes and a seal over the domain and those bytes, reachable only through `open` (verify, then
  decode). Golden vectors (`chunky_format/vectors`, `c/golden.h`; made by `chunky_server::vectors`, see below) checked by all three readers (`just test-c`),
  the layout pinned by offset tests, 20 000 garbage inputs read alike by both Rust readers without a panic.
  Format 2: descriptor 64-byte body + 64-byte seal (the reserved bytes are signed too); header 145 bytes (adds the
  body length); steps sized per op, ERASE 3 bytes, COPY 13, WRITE 13 + data with an explicit `data_len`; 8-byte
  chunk hashes (MAN-2). Measured (`cargo run -p chunky_server --example plan_size`, `just size-bench`):
  on the bench pairs (app A → B and bootloader stock → guarded, every chunk changes, no COPY) the plan's overhead
  beyond the data drops from 480 to 257 bytes with 1 KB chunks (336 → 209 with 2 KB, 288 → 193 with 4 KB): 3 % of
  a 7.6 KB plan; per step ERASE 24 → 3, COPY and WRITE 24 → 13 bytes (8 of the 11 from the shorter hash). Code to
  read a plan (header, every step and its data) beyond an empty image, Cortex-M0 / RV32IMC, `opt-level = "z"`:
  format 1 hand-written 840 / 1252 bytes, format 2 fast path 892 / 1086 (880 / 1074 before SW-45 made the generated
  code general), format 2 through `BufReader` 1854 / 2130. Bit fields (SW-45) were checked for the steps: packing the
  op into 2 bits next to a 14-bit chunk index saves one byte per step, 0.1 % of the bench plans, and gives up the
  typed `Step` enum; not done.
  Steps are a `head_tail` enum (SW-46, SW-52): op byte, then the variant's head, a WRITE's data a typed
  `List<'i, u8>` whose `u16` count sits where `data_len` was, the bytes as the tail. The encoded bytes are
  identical to the earlier fixed-layout steps (the hand-made vectors were unchanged, checked by the Rust
  value and view readers and the C reader). Read with `Step::view(buf)` (`read_step`, `data()` a slice into
  the plan, no copy), no hand glue. Plan reader code beyond an empty image, Cortex-M0 / RV32IMC: with the view
  734 / 912 bytes (header fast path), 1486 / 1764 with the header through `BufReader`; the hand glue it replaces
  was 892 / 1086 and 1854 / 2130, format 1 hand-written 840 / 1252. So the view is smaller than the fast path
  and kept; on M0 it also beats format 1's hand reader. The C reader walks steps with the generated
  checked views (shrink_wrap SW-79): `chunky_step_view(at, end - at, &s)`, `chunky_step_as_write(&s, &w)`, every
  reader takes a view; `c/test.c` also refuses every shorter prefix of each plan, step and manifest, in buffers of
  exactly that length under AddressSanitizer and UBSan (`just test-c`).
  Wired in (P2625#15oct-0919): `chunky` reads format 2 only, through `chunky_format` (descriptor, plan, manifest;
  format 1 is gone), and `chunky_server` writes it; 8-byte `ChunkHash` (MAN-2); the plan's numbers
  `cargo run -p chunky_server --example plan_size`. ww_dfu needs nothing (it carries the header's octets,
  145 < `MAX_HEADER_LEN`).
  Golden vectors end to end (P2625#15oct-0923b): one generator, `chunky_server::vectors`, builds a fixed firmware
  pair (STM32G0, 256-byte chunks, key seed `[7; 32]`, and the unsigned opt-out) and writes per kind `old`, `new`,
  `dfu_before`, `manifest`, `plan` (ERASE, COPY and WRITE) and `descriptor` to `chunky_format/vectors/{signed,
  unsigned}/` plus `c/golden.h` (the plans, manifests and the expected step and entry tables taken from the planner,
  not from the bytes). `just vectors` rewrites them; `chunky_server/tests/vectors.rs` fails when they differ or a
  file is stale. `chunky_sim/tests/vectors.rs` applies the checked-in plans to a simulated device (its manifest
  equals the vector, DFU ends as the target, boot, confirm, floor); `chunky_format/tests/golden.rs` reads them with
  both Rust readers; `c/test.c` walks every step and manifest entry. Not covered: an Unreadable manifest entry (the
  C reader reads the tag, the Rust parser has its own test). SPEC.md (PROTO-1) is drafted.
  Open: `chunky_format` depends on wire_weaver by path (../wire_weaver), until shrink_wrap 0.2 with SW-44 is
  published.

## CFG — configuration

- 💡 **CFG-1 config-out-of-the-way** — a config slot in the layout (GEO), never in image hashes, manifests or plans
  (planner and apply refuse steps touching it), untouched by swap, revert and factory restore; bank-physical
  addressing under bank swap. The store and its format: P2626 flash-config.

## PORT — other languages

- 💡 **PORT-1 c-device-core** — hand-written freestanding C99 device side (manifest, plan parser, apply, descriptor
  check, SHA-256) for targets without Rust (TMS320 C28x first), CHAR_BIT=16-safe, same wire format, checked
  against the Rust core with shared vectors and the simulator's power-cut sweeps. Only when a C28x board is real.

## HW — hardware

- 📋 **HW-1 g0-nucleo-bringup** — bootloader binary and example app on a Nucleo G0B1RE; sizes and timings.
- 📋 **HW-2 h7-nucleo-bank-bringup** — `BankSwitch` over the H7 option bytes, the bootloader in both banks, an
  example app on a Nucleo H743ZI. To confirm there: option byte programming cut by power loss leaves the old or
  the new SWAP_BANK value and nothing else; zeros over a used flash word; timings. Then the parts that pick the
  bank another way (G4 and L4: BFB2 and the system bootloader).
- ✅ **HW-3 power-cut-bench-fw** — B129A (STM32G0B1CE) test firmware in `bench/fw`: bootloader `stock`
  (embassy-boot 0.7.0 as it comes) and `guarded` (`chunky_swap::Guarded`, G0 ECC NMI reader), application images
  A and B (filler so every page differs), PA6 high right before each STATE erase after `pre_trigger_us`, modes run
  / measure / provision from a config record in flash, a report record in RAM. Layout and records:
  `bench/bench_layout`; wiring, run order and the measurement procedure: `bench/README.md`. P2625#11oct-1213.
  Built (`just bench-fw`: four images and ELFs in `bench/fw/out`, sizes in `bench/README.md`) and run on the
  bench; status LED on PB14.
- ✅ **HW-4 power-cut-bench-harness** — `chunky-bench` in `bench/host` (own workspace; library `chunky_bench`,
  thin CLI): the glitcher (`glitch` git dep, push-pull power cut on Portwright Q101) and probe-rs (Portwright CMSIS-DAP
  v2, no hidapi), restores S0 page-wise, cuts after a swept delay from the PA6 trigger, reads back
  ACTIVE/DFU/STATE, report, IPSR, ECCR and SR, classifies old/new/mixed/lost/brick with `embassy_torn::classify`;
  `snapshot`, `measure`, `run`, resumable `sweep` (coarse, then fine around outcome changes) into a CSV with raw
  dumps. Tested end to end on a simulated bench (real embassy-boot 0.7.0 on a G0 flash model, timed ECC tears).
  `--cut reset`: the cut as an NRST pulse (open-drain) instead; `--raw-state`: STATE as the cut left it.
  Results (B129A, `bench/results`, notes in `bench/results/measure-2026-10-12/NOTES.md`): power cuts, stock, 294
  runs, none bad (the edge is < 100 us wide and drifts; never sampled inside). NRST, stock, 408 runs: 4 bricks,
  all 62 us into the erase (4 of 8 runs there). NRST, guarded, 272 runs over the same window: none bad.

## PY — Python

- 📋 **PY-1 python-wrapper** — `chunky_py` over the server and the simulator.

## DEV — repository

- ✅ **DEV-1 repo-dev-rules** — AGENTS.md, CLAUDE.md, FEATURES.md, CHANGELOG.md, SECURITY.md, justfile with
  default, test, lint, install, deploy.
- 💡 **DEV-2 delta-flash-dev-loop** — the in-place delta path as a faster reflash than probe-rs during development
  (only changed sectors written). Measured 31 Dec 2026 (`bench/results/delta-2026-12-31`): a source or dependency
  change rewrites every 2 KB page of the B129A release build, so a page delta saves nothing and a delta over the ST
  ROM bootloader is not worth building. Depends on SRV-4 stable-code-first layout.

## Known gaps and findings

- On hardware (HW-4, STM32G0B1, 13 Oct 2026): a reset 60-64 us into embassy-boot's STATE page erase leaves the
  whole page partly erased with uncorrectable ECC errors; stock embassy-boot 0.7.0 then hangs in the NMI handler
  on every boot (4 of 8 runs in that window; images intact, nothing boots). `Guarded` with the ECC NMI reader
  booted a whole image in 272 of 272 runs over the same window. The mixed-image case of the model was not seen:
  on this flash the page goes from intact to erased within a few us, all words together.
- embassy-boot's state-page erase can leave "swap" standing after a power cut (found by the G0 sweep, guarded in
  `chunky_swap::Guarded`); reproduced on stock 0.7.0 and master with a minimal model, report ready (BOOT-5).
  Both `prepare_boot`'s revert and `set_magic` (mark_booted) erase that way. See SECURITY.md "Findings so far".
- After a confirmed update DFU holds the old image shifted by one page, so the next update erases and rewrites
  every DFU block even when little changed: no airtime (COPY), but one erase cycle per block per update, on top of
  the swap's two. Inherent to the swap backend; the bank and boot ROM backends do not have it.
- The bank backend rests on one thing the simulator assumes and does not prove: a power cut during option byte
  programming leaves the old or the new SWAP_BANK value (HW-2). Every other cut is swept. On the STM32G0 the
  assumption is wrong: such a cut can lock the chip for good (SECURITY.md "Bank swap").
- SWAP_BANK moves the whole bank, the bootloader's sector too: the bootloader must be in both banks, the same
  bytes, both write-protected (SEC-6). `chunky_bank` refuses to switch when the copies differ.
- Bank backend: a power cut during the trial boot spends the trial (as on the swap backend); the server offers
  the release again, and it is still in the other bank, so that costs no transfer. When the log is started over
  right after a revert (once in 511 updates on H743ZI), that revert reads as "confirmed".
- The series rules (GEO-2) come from the reference manuals and from embassy-stm32's chip metadata, not from
  hardware. Not in that metadata, so from the manuals alone: the 128-bit flash word of H7A3/H7B3/H7B0 (the HAL
  writes 32 bytes there, and so does the layout by default), the ECC fault per series (NMI on G0/G4/L4, bus fault
  on H7), BFB2 as the way G4 and L4 pick a bank, and dual-bank mode on a 512 KB G0B1 being a choice (embassy
  lists it as dual only). HW-1 and HW-2 confirm them.
- A planner that trusts blank chunks (the default where a chunk is smaller than an erase unit) programs into
  flash whose erase may have been cut short. The image hash catches wrong data at once, not marginal cells later.
