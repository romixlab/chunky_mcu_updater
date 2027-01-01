# Changelog

All notable changes to this project are recorded here. The format follows [Keep a Changelog](https://keepachangelog.com/),
and the project uses [Semantic Versioning](https://semver.org/).

## [Unreleased]

## [0.14.1] - 2027-01-01

### Fixed

- Update in place: a power cut before the bootloader runs no longer ends the update, the host asks again (BOOT-6).

## [0.14.0] - 2027-01-01

### Added

- `chunky_ww_host::stage_two_slots`: `Node::stage` that connects again after a reset or a lost link (NET-2).
- `Options::max_offline` limits the time without the device in one update; two slots: 10 minutes by default (NET-2).
- **Breaking:** `UpdateError::StillOld`, `MayBeStaged` and `OtherImage` say what a device with two slots runs after a failure (NET-2).

### Changed

- After a lost link `ww chunky flash` prints one `resume` line when the update goes on (NET-2).
- `UpdateError::Reconnect` reads "connecting again: .." instead of "after the reboot: .." (NET-2).

### Fixed

- `ww chunky flash` goes on by itself when a device with two slots resets during the download (NET-2, NET-3).

## [0.13.1] - 2027-01-01

### Added

- Preset `stm32g0b1ce`: two slots of 234 KB behind a 16 KB bootloader that checks no signature (GEO-2).

### Fixed

- `ChunkyNode` no longer links number formatting into the firmware: 33 KB less flash on a Cortex-M0+ (NET-3).
- The bootloader refuses an older release staged right after a confirm, before any reset raised the floor (SEC-2).
- SECURITY.md: a power cut in option byte programming can lock an STM32G0; the bank backend assumed otherwise (BOOT-2).

## [0.13.0] - 2027-01-01

### Added

- The feature `in-place-only` leaves two-slot layouts out of a bootloader with one slot, for less flash (BOOT-6).

### Changed

- `ww-chunky flash` over CAN waits for the application to start before it connects (BOOT-6).
- **Breaking:** `chunky_ww_host::Reconnect::reconnect` is told what the device was asked to run (NET-2).
- **Breaking:** `ChunkyNode::new` refuses a slot too short for its descriptor with `ConfigError::Slot` (NET-3).
- The SHA-256 of `chunky` is linked once, for less flash in a bootloader (BOOT-6).

## [0.12.0] - 2027-01-01

### Added

- One image slot updated in place: `chunky::in_place` boots a verified slot or stays in the updater (BOOT-6).
- `chunky::progress` keeps the plan's progress in flash, so an update in place resumes after a power cut (BOOT-6).
- Layout profile `InPlace`, and presets `stm32g0b1ce-in-place` and `stm32f103cb-golden` (GEO-2).
- Backend number 4, one slot in place, in the manifest header and the geometry id (GEO-1).
- The planner plans in place without COPY and erases every block it programs (SRV-1).
- `payload_from_elf` refuses code behind the flash bank border on in-place STM32G0B1 presets (SRV-28).
- `flash` updates a device with one slot through its bootloader, resuming after a lost link or power cut (NET-2, BOOT-6).
- `PlanStore` keeps the plan of an update in place, so a new host process goes on without the manifest (NET-2).
- `ww chunky flash --can BUS:NODE` finds the device again by its unique id after a reset (NET-2).
- `Plan::decode` reads an encoded plan back and checks it (SRV-1).
- `delta-count` measures changed flash pages between firmware builds; results in `bench/results` (DEV-2).

### Changed

- Built on wire_weaver 0.33.0 and ww_stdlib 0.36.0 (`ww_dfu` 0.3).
- `UpdateError::Waiting` says that the device waits in its bootloader and that the same command goes on (NET-2).
- `ww chunky flash` asks for `--product` when the device has no valid firmware (NET-2).
- `ChunkyNode` starts without a valid image in place, and `running()` returns an `Option` (NET-1).
- `Applier::keep_progress` is called before and after each step in place (BOOT-6).

### Fixed

- `stm32g0b1re` no longer crosses the bank border (ES0548 2.2.10): ACTIVE is 226 KB, its geometry id changes (GEO-2).

## [0.11.13] - 2026-12-15

### Changed

- wire_weaver 0.9.1 (01cea17), ww_base 1878b84 and ww_dfu 0.2 of ww_stdlib 0.9.
- wire_weaver 8b68a56 and ww_base d9ba1fe: a common error is a `CommonReply` (its typed detail printed by its doc line) in `Stopped`, `UpdateError` and `ww chunky` messages (STD-138, CLT-93).

### Fixed

- `chunky_ww` and `chunky_ww_host` take ww_dfu 0.2's limits, now `Bytes<u16>`, with `.get()`.

### Added

- `chunky_ww` serves `StageBulk`: the plan body as one stream, acknowledged at the end, on a gap or periodically (NET-3).
- `chunky_ww` queues `Stage::event` progress and outcome events for the firmware to send (`next_event`, NET-3).
- `chunky::StepStream` frames a plan body that arrives in pieces into steps for the engine (NET-3).
- `Node::stage` streams the plan over `StageBulk` on slow links, resuming after a lost link (`Delivery`, NET-3).
- `ww chunky flash --send auto|steps|bulk` chooses how the plan travels (NET-3).

### Changed

- `ChunkyNode::new` takes `chunky_ww::buf_len` bytes: a chunk of scratch and the longest step (NET-3).
- `chunky_ww_host` retries reads whose reply the link lost: node, manifest, limits, boot state (NET-3).

- Docs name the Portwright repo `portwright` (was `typec_dongle`, renamed).

## [0.11.12] - 2026-11-17

### Changed

- `ww chunky` drops the tap flags wire_weaver's `ww_tap` removal took with it (`--monitor`, `--capture`): device selection only (NET-2).

## [0.11.11] - 2026-11-17

### Added

- `chunky_ww_cli`: the update commands as a library, registered as `ww chunky` in a `ww` that links it (NET-2).

### Changed

- Builds on wire_weaver's layers branch and `ww_dfu` w2.0 typed numbers: steps, chunks, offsets as `Index`/`Count` (NET-1, NET-2).
- `shrink_wrap`, `ww_si` and `ww_dfu` come from their own repositories: shrink_wrap, ww_base, ww_stdlib (NET-1).
- `NodeInfo` reports the running image as product, version and security counter; the floor is `security_floor` (NET-1).
- `chunky --version` and `ww-chunky --version` show the commit time instead of the build time.
- `ww-chunky status` shows the running image's security counter next to its version (NET-2).
- `chunky_ww_host` reports a common error (`InUse`, `Busy`) of the device or a hub as `UpdateError::Common` (NET-2).

## [0.11.10] - 2026-11-12

### Changed

- The wire_weaver git pin moves to deda93f9c, its main with SW-79's checked C views. The end-to-end tests follow two API changes there: the simulated device's API crate declares its wire version (`[package.metadata.wire_weaver] wire = "w1.0"`, EVO-31), and `LinkConfig::new` takes the wire version and the image facts.
- The generated C reader `chunky_format/c/chunky_format.h` uses shrink_wrap's checked C views (wire_weaver SW-79, PROTO-3): `chunky_<type>_view(buf, len, &v)` checks the whole value before any field can be read, steps and manifest entries are walked with `chunky_step_view` / `chunky_chunk_entry_view` and `v.len`, variants are reached with `chunky_step_as_<op>` and `chunky_chunk_entry_as_hash`; `chunky_step_tail`, `chunky_step_tail_t` and the pointer-taking readers are gone. Wire format unchanged (format 2, the golden vectors are byte for byte the same). `c/test.c` now also refuses every shorter prefix of the golden plans, their steps and manifests, and `just test-c` runs under AddressSanitizer and UBSan.

## [0.11.9] - 2026-11-03

### Changed

- `just deps-pull` moved the wire_weaver git pin to its current main (P2404#2nov-1936), which fixed
  `chunky_ww_host`'s `update.rs` building against the SRV-51/52 dispatcher rework: the `ww_dfu::Stage` /
  `ww_dfu::Inventory` trait methods it calls (`limits`, `begin`, `finish`, `abort`, `chunks`) need the pin moved,
  not a code change. One clippy fix along the way: `ww_chunky/src/commands.rs`'s `reboot` no longer needs `mut dfu`.

## [0.11.8] - 2026-10-25

### Added

- `ww-chunky` (crate `ww_chunky`): the chunky updates of wire_weaver's `ww dfu flash` as a plugin of `ww` (`ww NAME` runs `ww-NAME` from PATH): `flash`, `status`, `confirm`, `revert`, `reboot`, the code that was in `wire_weaver_cli/src/cmd/dfu.rs`, with `ww`'s connection options (serial, label, product, vid:pid, USB path, timeouts, `WW_*` variables, `ww.toml`) through `wire_weaver_cli::plugin`, colour and progress bar as before, shell completion with live values (`ww dfu flash --<TAB>` asks it), `--version` with SHA and build time. `just install` puts it on PATH next to `chunky`. wire_weaver no longer depends on this repository, which cut the cycle between the two.

### Changed

- wire_weaver is a git dependency (`https://github.com/vhrdtech/wire_weaver`, pinned by Cargo.lock) in every crate instead of a path into a sibling checkout, so a fresh clone builds and wire_weaver's `cargo install --git ... wire_weaver_cli` can take `chunky_ww_host` from here. For work on both repos at once use an uncommitted `.cargo/config.toml` `[patch]` (AGENTS.md "wire_weaver dependency"). `just deps-pull` now moves the lock pin (`cargo update -p wire_weaver`); `just deploy` no longer pulls a sibling.

## [0.11.7] - 2026-10-23

### Added

- Fuzzing of the embassy-boot power-fail test (BOOT-8): `embassy-boot/fuzz/` on the `upstream/boot-fuzz-afl` branch of the embassy clone (libFuzzer, seeds from the sweep scenarios, known classes counted); nothing in this repository changes.

## [0.11.6] - 2026-10-22

### Added

- `just test --changed` runs only the workspace crates changed against main and their dependents (`tpm test changed`, nextest's `rdeps()`); plain `just test` runs everything, as `just test-all` does (tpm ops#22oct-2049).

## [0.11.5] - 2026-10-22

### Changed

- `chunky_ww_host`'s `NoStage` error message names `ww dfu stm32 flash` / `ww dfu rp flash` (wire_weaver renamed `ww stm32dfu` / `ww bootsel` under `ww dfu`; the old names still run as hidden aliases for now).

## [0.11.4] - 2026-10-22

### Changed

- `just install` builds `chunky_cli` with a `deploy` profile (release plus incremental) and puts `chunky` on PATH once through `tpm install` when tpm is there (else `cargo install --locked`) instead of `cargo install`; `just deploy` refuses on local changes, pulls, pulls the sibling wire_weaver (`just deps-pull`), installs and checks `chunky --version` against main's commit.

## [0.11.3] - 2026-10-21

### Added

- embassy_torn: embassy-boot PR 7329 (lulf's fix for #7235, the magic zeroed before the STATE erase) runs as a third
  version under the same sweeps; `suite!` takes a flag for versions that carry the fix, which flips the "stock
  corrupts" assertions. Result: 0 mixed, 0 lost over 16384 word tears and 3000 bit tears on both paths;
  `REPORT.md` "Upstream fix, checked". (BOOT-5)

## [0.11.2] - 2026-10-21

### Added

- `chips::STM32H725IG`: the STM32H72x 1 MB embassy-boot swap layout (128 KB bootloader, a sector each for STATE
  and FLOOR, 256 KB ACTIVE, 384 KB DFU, 2 KB chunks), the layout of the B135 board, as preset `stm32h725ig`. (GEO-2)
- `chunky` feature `ww-ecc-flash`: `EccError` for `ww_ecc_flash::Error` (WireWeaver's ECC-aware STM32 flash
  driver), so a bootloader or app on an `EccStrictFlash` (G0, H7) sees a torn word as `ReadFault::Ecc` in
  `try_read` and as zeros through `Masked`. The firmware enables `ww_ecc_flash`'s family feature. (ECC-2)
- `Applier::apply` and `apply_at`: steps as typed `StepOp`s (a carrier with one message per step) under the rules of
  the encoded form; `apply_at` takes the step's index, refuses one ahead (`Ahead`), and answers a resend of one of
  the last `RESEND_WINDOW` steps that is the same step and whose chunk still has its hash with `Applied::Repeat`,
  without a flash operation. `Applier::is_plan` tells the same session by its header bytes. (APPLY-2)
- `manifest::slot_digest` / `read_slot_digest`: SHA-256/64 over the manifest header and one slot's entries, and
  `Manifest::active_digest`, `dfu_digest`, `Release::manifest_digest` on the server, the same value. (NET-1)
- `BootBackend::unstage`: withdraw a staged image before the switch starts (swap: "boot" over "swap"; bank: the
  application closes the open record while no target is set). (NET-1)
- `chunky_ww`: the device side of `ww_dfu` (UpdateNode, BootControl, Inventory, Stage) on the apply engine and a
  boot backend, no_std: WRITE pieces put together into one chunk, resends within `in_flight` answered and skipped,
  a finish answered again, resume by header, `Error::Custom(CUSTOM_NOT_BLANK)` for a destination that is not
  blank, `NodeInfo` from the running image verified at start (product id, seal, version, the floor as
  `max(floor, running counter)` once confirmed). (NET-1)
- `chunky_sim`: `Device::node` (the application's `ww_dfu` node on the simulated flash), `run_update_by` with a
  `Client` (the stream apply, or `chunky_ww` over a link that loses requests and replies), `tests/ww.rs` on the
  STM32H725IG layout (lost replies at `in_flight` 1 to 8, a cut at every flash operation, every error path, the
  bank backend, cuts in a withdrawal) and hostile `ww_dfu` call sequences in `fuzz.rs`. (NET-1, SIM-3)
- `just check-fw` builds `chunky_ww` for Cortex-M7 (unsigned, H7) and Cortex-M0+ (signed, G0). (NET-1)
- `chunky_ww_host`: updates a `chunky_ww` device over WireWeaver: node, manifest, plan, pipelined steps with
  timeouts from the layout (an STM32H7 sector erase up to 4 s), re-planning when the node finds DFU changed
  (`CUSTOM_NOT_BLANK`), reboot into the trial, the device's confirm or revert; progress events. `ww dfu flash`
  in wire_weaver is built on it. (NET-2)
- `payload_from_elf`: the ACTIVE payload of an ELF by load address. (SRV-28)

### Fixed

- `SwapUpdater::confirm` writes only on the trial image: on a confirmed image it erased and rewrote STATE, on a
  staged one it withdrew the update. (BOOT-1)

## [0.11.1] - 2026-10-16

### Added

- SPEC.md: a draft of the format 2 protocol in octets (descriptor, plan, steps, manifest), the receiver's checks
  in order, stream framing, delivery modes, resume and segmentation, with the vectors annotated. (PROTO-1)

### Changed

- Docs: product names written WireWeaver and ShrinkWrap in prose

## [0.11.0] - 2026-10-15

### Added

- `just fuzz`: proptest fuzzing of every format 2 parser (descriptor with both trusts, plan header, steps and
  their framing, the server's manifest) and of the apply engine on mutated real plans with power cuts inside them,
  on every flash family and both backends (`chunky_sim/tests/fuzz.rs`, `CHUNKY_FUZZ_CASES`). (SIM-3)

## [0.10.0] - 2026-10-15

### Added

- `chunky_format`: `ManifestHeader`, `ChunkEntry`, `step_len_from_head`, `WRITE_COUNT_OFFSET`; the C header has
  the manifest readers. (MAN-2, PROTO-3)
- `chunky_sim`: `Device::apply_steps` (one message per step); security cases for a lying body length, a step that
  is not exactly one step, a WRITE count beyond a chunk, a key-signed body naming another scheme, a signed image
  on an unsigned device. (SIM-2)

### Changed

- Wire format 2 everywhere: `chunky` reads and `chunky_server` writes the descriptor, plan and manifest of
  `chunky_format` (descriptor `CKY2`, plan `CKP2`, manifest `CKM2`); format 1 is gone, and images built before
  are not read any more. `chunky` now depends on wire_weaver checked out next to this repository. (PROTO-3)
- Descriptor format 2: a 64-byte body and a 64-byte seal over `chunky image descriptor v2` and exactly the body's
  bytes. `Trust` implements `chunky_format::SealCheck`; `open_descriptor` first refuses on the raw bytes what needs
  no key (magic, format, scheme, reserved, image length: junk never costs a signature verification), then checks
  the seal, then decodes the body and checks product, geometry, floor.
  `ImageDescriptor` is `chunky_format::DescriptorBody`; `ImageDescriptor::parse` is gone (hosts:
  `chunky_server::image::read_descriptor_unverified`). (SEC-1, PROTO-3)
- Chunk hashes are SHA-256 truncated to 8 bytes (`ChunkHash`, the manifest, COPY and WRITE, the blob store's
  names). (MAN-2)
- Manifest format 2: a 13-byte header and one entry per chunk, `0` + hash, `1` blank, `2` unreadable.
  `chunky_server::Manifest::encode` writes it. (MAN-2)
- The apply engine reads format 2 steps with `Step::view`: `Applier::step` takes exactly one encoded step (a
  WRITE with its chunk, no separate data argument), `Applier::step_len` frames a step from its head and refuses a
  WRITE that is not one chunk before its data. New `ApplyError::BodyLength`: a header body length beyond the
  geometry, or steps that do not add up to it. (APPLY-1)
- The planner's steps are `chunky_server::planner::PlanStep` (a WRITE owns its chunk); the header carries the body
  length. (SRV-1)
- `plan_size` is an example of `chunky_server` and prints format 2 only; `just size-bench` drops format 1.
  (PROTO-3)

## [0.9.0] - 2026-10-15

### Changed

- `chunky_format`: `Step` is a `head_tail` enum with a typed `List<u8>` for a WRITE's data, read with `Step::view`
  (`read_step`, `step_len`) instead of `StepRead` and the `read_step_fixed` / `read_step_sw` glue. Wire bytes of
  format 2 are identical (`vectors/` and `c/golden.h` unchanged); the C reader is regenerated (step accessors take
  the variant head, `chunky_step_tail` walks the data). Plan reader on Cortex-M0 / RV32IMC: 734 / 912 bytes, was
  892 / 1086 (format 1 hand-written: 840 / 1252). (PROTO-3)

## [0.8.0] - 2026-10-14

### Added

- `chunky_format`: the plan format as shrink_wrap types with a fixed little-endian layout, format 2 (descriptor
  `CKY2`, plan `CKP2`, steps sized per op, 8-byte chunk hashes, an explicit WRITE data length), the `signed!`
  envelope (verify, then decode), golden vectors in `chunky_format/vectors`, and the C reader generated from the
  types (`chunky_format/c`, checked by `just test-c`, part of `just test`). Not yet read by `chunky`, which stays on
  format 1. Needs wire_weaver checked out next to this repository. (PROTO-3)
- `just size-bench`: code size of the plan readers on Cortex-M0 and RV32IMC; `chunky_format`'s `plan_size` example:
  a plan's size in format 1 and 2 for every preset geometry. (PROTO-3)

## [0.7.0] - 2026-10-13

### Added

- Bench results on a B129A (`bench/results`): a reset 62 us into the STATE erase bricks stock embassy-boot
  0.7.0 (ECC double error, 4 of 8 runs); `chunky_swap::Guarded` with the G0 ECC NMI reader survives 272 of 272
  runs across that window. `chunky-bench --raw-state`; outcome `brick:stuck`. (HW-4, ECC-2, BOOT-5)
- `chunky-bench --cut reset --width W`: the cut as an NRST pulse (glitcher output open-drain on PF2-NRST)
  instead of a power cut; every restart of a run is then a reset pulse. CSV columns `cut` and `width_us`. A
  delay below the glitcher's minimum (3 clock cycles) is raised to it instead of failing. (HW-4)
- Bench firmware: status LED on PB14, solid on whenever the board has power; `bench/README.md` wiring for the glitcher pins H6/H8/G8 and the M2K channels. (HW-3)
- `bench/`: the hardware power-cut bench for embassy-boot's STATE erase on a B129A (STM32G0B1CE): wiring, run
  order and measurement procedure in `bench/README.md`; `bench_layout`, the flash and RAM layout and the config
  and report records the test firmware and the harness share. (HW-3, HW-4)
- `bench/fw`: the B129A bench firmware, its own thumbv6m workspace: bootloaders `stock` and `guarded` (embassy-boot
  0.7.0, STATE plain or behind `chunky_swap::Guarded`), application images A and B (run, measure, provision), the
  PA6 trigger on the raw erase. `just bench-fw` writes `boot-stock`, `boot-guarded`, `app-a`, `app-b` (`.bin`,
  apps padded to 32 KB, and `.elf`) to `bench/fw/out`; `just lint` builds and lints it. (HW-3)
- The G0 ECC NMI reader for the bench: the NMI handler clears FLASH_ECCR.ECCD and counts the fault, the flash read
  that hit it returns an `EccError`. (ECC-2)
- `chunky-bench` (`bench/host`, own workspace): the power-cut bench harness. Library `chunky_bench` with the
  glitcher as power switch and probe-rs as SWD access behind traits, page-wise restore of snapshot S0, read-back
  of report, IPSR, FLASH_ECCR/SR and STATE/ACTIVE/DFU, classification, resumable sweeps (coarse grid, then a fine
  one around outcome changes) into a CSV with raw dumps, and a simulated bench for tests and `--dry-run`.
  Commands `status`, `cycle`, `snapshot`, `measure`, `run`, `sweep`; recipes `bench-test`, `bench-lint` (part of
  `lint`), `bench-measure`, `bench-sweep`. (HW-4)
- `embassy_torn::classify`: the old/new/mixed/lost classification as pure functions on pages, shared by the
  model's tests and the bench. (HW-4)

## [0.6.0] - 2026-10-11

### Added

- `chunky::series`: flash layouts per MCU series. A `series-*` feature (`series-stm32f1`, `-stm32g0`,
  `-stm32g4`, `-stm32l4`, `-stm32h7`, `series-rp235x`) carries the rules of the series; the application gives
  its `Chip` (line, flash size, bank mode) and `Board` (profile, bootloader, config, chunk, image size, factory
  slot), and `Layout::checked` computes the partition table in a `const`. Every inconsistency is a build error
  with its reason: bank swap on a single-bank part, a part that does not exist in that size or bank mode, erase
  size mismatch, uneven sectors, an image or factory slot that does not fit. (GEO-2)
- Layout slots for the profiles to come: in place with a golden image (`Profile::InPlaceGolden`, BOOT-6) and a
  factory restore slot (`Board::factory`, BOOT-7). Their backends do not exist yet. (GEO-2)
- `embassy_stm32_chip!`: the part from embassy-stm32's generated flash metadata (flash size, erase size, write
  size, bank layout), without `chunky` depending on the HAL. (GEO-2)
- Worked examples in `chunky::chips`: STM32G071RB, STM32G0B1RE with bank swap and with a factory slot,
  STM32F103CB with a golden image, STM32H7A3ZI; `chips::LAYOUTS` lists them with every region. `chunky chips`
  and `--chip` know `stm32g071rb`, `stm32g0b1re-bank` and `stm32h7a3zi`. (GEO-2)

### Changed

- The `chip-stm32f103cb`, `chip-stm32g0b1re`, `chip-stm32h743zi` and `chip-rp2350` features are replaced by the
  `series-*` features, and `chips::SELECTED` by the application's own `Layout`. `chip-custom` stays. (GEO-2)
- The presets are computed from the series rules. STM32F103CB and STM32H743ZI keep their numbers and geometry
  ids. STM32G0B1RE (ACTIVE 240 KB at 30 KB instead of 238 KB at 32 KB) and the RP preset (two slots of 988 KB,
  now named `rp2354`, before `rp2350-2mb`) get new numbers and with them new geometry ids. No wire format
  changed. (GEO-2)
- `Family::Stm32H7` accepts a write unit of 16 bytes (the 128-bit flash word of H7A3/H7B3/H7B0) next to 32.
  (GEO-1)

### Removed

- `chips::*_FLASH` erase runs: `Layout::runs` gives them. (GEO-2)

## [0.5.0] - 2026-10-11

### Added

- `chunky` command line (crate `chunky_cli`): `keygen`, `pubkey`, `image build|info`, `manifest`, `plan`,
  `store add|ls`, `chips`, `completions`; `--version` shows git SHA and build time. (CLI-1)
- `chunky_server::keys` (release key file, mode 600, refused when others can read it),
  `Manifest::of_running_image`, `DirStore::list`. No wire format changed. (CLI-1)

## [0.4.0] - 2026-10-11

### Added

- `chunky_bank`: boot backend on hardware bank swap (dual-bank STM32 with a SWAP_BANK option bit). The other
  bank's image, its version floor and its bootloader copy are verified before the bit is programmed, ACTIVE on
  every boot; one trial boot; revert by flipping the bit back. Its state is a log of write-once flags that is
  erased only when used up. `BankSwitch` is the option bit, `BankMap` the addresses for the current mapping.
  (BOOT-2)
- Simulator: two banks with a SWAP_BANK option bit (`SimFlash::with_banks`, `program_swap`, `reset`), and the
  simulated device on either backend (`Device<M, Bank>`, `bank_layout`). (SIM-1)
- Power-cut sweeps for the bank backend: H7 rules with 2 KB chunks in big sectors, from either bank, with a
  used-up state log, G4-like flash, and the real STM32H743ZI layout; security cases for forged state, rollback
  through the other bank and a missing bootloader copy. (SIM-2, BOOT-2)

### Changed

- Bank geometries are checked for what bank swap needs: ACTIVE and DFU the same span of two banks, no partition
  across both, STATE big enough for the log (`GeometryError::BankLayout`). The STM32H743ZI preset keeps its
  numbers and its geometry id; they are now final. No wire format changed. (GEO-1)
- `chunky_sim::Device` is generic over the boot backend (`Device<M, B = Swap>`), and the update loop of the
  tests runs any backend. `Device<M>` is the swap device as before. (SIM-2)

## [0.3.0] - 2026-10-11

### Added

- `embassy_torn`: minimal NOR flash model with torn erases (word, bit and ECC tears) and a test suite that runs
  stock embassy-boot 0.7.0 and git master through update, swap, trial boot, revert and confirm with power cut
  during every state erase; shows the lost-images bug and that zeroing the magic first fixes it. (BOOT-5)

## [0.2.0] - 2026-10-11

### Added

- Cargo workspace with the first prototype, host-first: `chunky` (no_std core), `chunky_swap` (embassy-boot
  backend), `chunky_server` (image builder, blob store, planner), `chunky_sim` (flash simulator and a simulated
  device). (DEV-1)
- `FlashGeometry` with separate chunk, erase and write sizes, checked in a `const`: a layout that cannot work
  stops the build with the reason. Presets for STM32F103CB, STM32G0B1RE, STM32H743ZI and RP2350; a firmware
  build without a chip feature is a compile error. (GEO-1)
- Device manifest of per-chunk truncated SHA-256 with blank and unreadable chunks, wire format 1. (MAN-1)
- Plan wire format 1 (ERASE, COPY from the running image, WRITE) with a strict parser. (PLAN-1)
- Apply engine over `embedded_storage`: ordered steps, programs only blank chunks, checks every COPY source and
  WRITE against its hash, reads back, verifies the whole image before switching. (APPLY-1)
- `EccError`, `try_read` and `Masked`: reads that survive ECC faults from torn writes. (ECC-1)
- Signed image descriptor (Ed25519, product, version, security counter, geometry, SHA-256), format 1. (SEC-1)
- Version floor: a unary write-once counter raised by the bootloader when an image is confirmed. (SEC-2)
- `ed25519` / `unsigned` build option: signing can be left out on small flash by name, never by default; a
  device that trusts a key refuses unsigned images; the planner warns about unsigned devices. (SEC-8)
- embassy-boot swap backend: staged image verified before the swap, ACTIVE verified on every boot, one trial
  boot, revert; state-page erases guarded against power cuts. (BOOT-1)
- Flash simulator with F1, G0, H7 and RP2350 write rules, torn writes and erases, ECC faults, and a power cut
  at any operation. (SIM-1)
- Power-cut sweeps: a cut at every flash operation of a whole update (stage, swap, trial, confirm or revert) per
  family, plus property tests with several cuts. (SIM-2)
- Planner with skip / COPY / WRITE rules per erase block, memory and directory blob stores. (SRV-1, SRV-2)
- Repo dev rules: AGENTS.md, CLAUDE.md, FEATURES.md, SECURITY.md, justfile. (DEV-1)
