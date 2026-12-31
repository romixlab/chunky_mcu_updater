# Delta size between builds of cannify_micro, 31 Dec 2026

Is a delta over the ST ROM bootloader (erase and write only changed 2 KB pages) worth building? **No.**

- Every change of sources or dependencies rewrites every page of the release build: 11 of 11 pairs, 0 s saved.
- A debug build saves nothing either, except one pair with 103 of 142 pages (1.7 s of 6.2 s).
- No 1 KB chunk of the old image can be copied in those release builds, so an A/B update sends the whole image too.
- Only a build of the same sources (release commit, rebuild later) gives a small delta: 2 pages, 4.4 s of 4.5 s saved.
- A full rewrite takes 4.4 s release and 6.2 s debug (medians of the code pairs), without the link.

## Method

- Firmware `cannify_micro_template` for the STM32G0B1CE, each commit built with its own `Cargo.lock`, Rust 1.100.0.
- The image is what a probe programs: the loadable ELF segments in flash, gaps `0xFF`. Old bytes past the new end stay.
- Times are 22 ms erase and 21.8 ms programming per page (DS13560, typical). USB transfer is not included.
- `SOURCE_DATE_EPOCH` is the commit time, plus an hour for the second build of the same commit.
- Checked on three pairs with `llvm-objcopy` and `cmp`: 89, 103 and 2 pages, as in the table.
- Only 3 pairs change sources alone: many such commits do not build with their own lock (see `pairs.txt`).

The pairs are in [pairs.txt](pairs.txt), the numbers in [table.md](table.md), the program in
[delta_count](../../delta_count/README.md).
