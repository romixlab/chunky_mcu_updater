# delta-count

Builds pairs of commits of a firmware and counts the 2 KB flash pages and 1 KB chunks an update has to write. The pairs
file has one `kind from to` line per pair; `commit+seconds` builds the same commit with a later build time.

```sh
git -C ../cannify_micro_template worktree add --detach /path/to/tree
cargo run -p bench_delta_count -- bench/results/delta-2026-12-31/pairs.txt /path/to/tree /path/to/work \
    bench/results/delta-2026-12-31/table.md
```
