## release

| date | kind | from | to | subject of `to` | pages | changed pages | changed 1 KB chunks | bytes in place | bytes with COPY (A/B) | full s | delta s | saved s |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 22 Dec 2026 | code | 3945902 | 8b0b845 | fix(fw): store what the bus set at once | 89 | 89 | 178 | 182136 | 182136 | 3.9 | 3.9 | 0.0 |
| 25 Dec 2026 | code | 92c9580 | fbb4334 | feat(can): clock the CAN controller at 40 MHz | 100 | 100 | 200 | 204716 | 204716 | 4.4 | 4.4 | 0.0 |
| 29 Dec 2026 | code | f079698 | 15ccb56 | perf(can): use a table for the CRC of split messages | 102 | 102 | 203 | 206920 | 206920 | 4.5 | 4.5 | 0.0 |
| 21 Dec 2026 | both | 4b42251 | 1f1fac6 | feat(fw): serve the API over CAN beside USB (FW-12, API-5) | 81 | 81 | 161 | 164352 | 164352 | 3.5 | 3.5 | 0.0 |
| 22 Dec 2026 | both | 183a25b | 3945902 | feat(fw): fixed node ids, bus bit rate on trial (FW-101, API-84) | 89 | 89 | 178 | 181840 | 181840 | 3.9 | 3.9 | 0.0 |
| 25 Dec 2026 | both | 8918f60 | 92c9580 | fix(can): wait before returning from bus-off | 100 | 100 | 200 | 204660 | 204660 | 4.4 | 4.4 | 0.0 |
| 31 Dec 2026 | both | 0b958c2 | aa7af25 | perf(can): filter CAN frames by the groups of the node | 102 | 102 | 203 | 207480 | 207480 | 4.5 | 4.5 | 0.0 |
| 24 Dec 2026 | deps | ac1aeca | 1bdd93c | build!: take wire_weaver 0.20.0 and ww_stdlib 0.22.0 | 97 | 97 | 194 | 198608 | 198608 | 4.2 | 4.2 | 0.0 |
| 29 Dec 2026 | deps | 83315b1 | a04d946 | build: move to wire_weaver 0.28.0 | 101 | 101 | 201 | 205720 | 205720 | 4.4 | 4.4 | 0.0 |
| 29 Dec 2026 | deps | 15ccb56 | c1a9b5e | build: take wire_weaver 0.28.1 and canzone 0.6.8 | 102 | 102 | 203 | 207080 | 207080 | 4.5 | 4.5 | 0.0 |
| 31 Dec 2026 | deps | 15bbb02 | 53550aa | build: take wire_weaver 0.31.0 and ww_stdlib 0.34.0 | 102 | 102 | 203 | 207464 | 207464 | 4.5 | 4.5 | 0.0 |
| 31 Dec 2026 | info | d91703e | 15bbb02 | release: 0.5.7 | 102 | 2 | 2 | 4096 | 2048 | 4.5 | 0.1 | 4.4 |
| 31 Dec 2026 | info | 14d1d9e | dc23a30 | release: 0.5.8 | 102 | 2 | 2 | 4096 | 2048 | 4.5 | 0.1 | 4.4 |
| 31 Dec 2026 | info | 53550aa | 53550aa (+3600 s) | build: take wire_weaver 0.31.0 and ww_stdlib 0.34.0 | 102 | 2 | 2 | 4096 | 2048 | 4.5 | 0.1 | 4.4 |
| 22 Dec 2026 | info | 8b0b845 | 8b0b845 (+3600 s) | fix(fw): store what the bus set at once | 89 | 2 | 2 | 3960 | 1912 | 3.9 | 0.1 | 3.8 |

| median | pairs | pages | changed pages | bytes in place | full s | delta s | saved s |
| --- | --- | --- | --- | --- | --- | --- | --- |
| code | 3 | 100 | 100 | 204716 | 4.4 | 4.4 | 0.0 |
| both | 4 | 89 | 89 | 181840 | 3.9 | 3.9 | 0.0 |
| deps | 4 | 101 | 101 | 205720 | 4.4 | 4.4 | 0.0 |
| info | 4 | 102 | 2 | 4096 | 4.5 | 0.1 | 4.4 |

## debug

| date | kind | from | to | subject of `to` | pages | changed pages | changed 1 KB chunks | bytes in place | bytes with COPY (A/B) | full s | delta s | saved s |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 22 Dec 2026 | code | 3945902 | 8b0b845 | fix(fw): store what the bus set at once | 139 | 139 | 277 | 282920 | 282920 | 6.1 | 6.1 | 0.0 |
| 25 Dec 2026 | code | 92c9580 | fbb4334 | feat(can): clock the CAN controller at 40 MHz | 142 | 103 | 194 | 210816 | 198656 | 6.2 | 4.5 | 1.7 |
| 29 Dec 2026 | code | f079698 | 15ccb56 | perf(can): use a table for the CRC of split messages | 142 | 142 | 283 | 289688 | 289688 | 6.2 | 6.2 | 0.0 |
| 21 Dec 2026 | both | 4b42251 | 1f1fac6 | feat(fw): serve the API over CAN beside USB (FW-12, API-5) | 126 | 126 | 251 | 256560 | 256560 | 5.5 | 5.5 | 0.0 |
| 22 Dec 2026 | both | 183a25b | 3945902 | feat(fw): fixed node ids, bus bit rate on trial (FW-101, API-84) | 139 | 139 | 277 | 282712 | 282712 | 6.1 | 6.1 | 0.0 |
| 25 Dec 2026 | both | 8918f60 | 92c9580 | fix(can): wait before returning from bus-off | 142 | 142 | 284 | 290688 | 290688 | 6.2 | 6.2 | 0.0 |
| 31 Dec 2026 | both | 0b958c2 | aa7af25 | perf(can): filter CAN frames by the groups of the node | 143 | 143 | 285 | 291816 | 291816 | 6.3 | 6.3 | 0.0 |
| 24 Dec 2026 | deps | ac1aeca | 1bdd93c | build!: take wire_weaver 0.20.0 and ww_stdlib 0.22.0 | 138 | 138 | 276 | 282288 | 282288 | 6.0 | 6.0 | 0.0 |
| 29 Dec 2026 | deps | 83315b1 | a04d946 | build: move to wire_weaver 0.28.0 | 142 | 142 | 283 | 288912 | 288912 | 6.2 | 6.2 | 0.0 |
| 29 Dec 2026 | deps | 15ccb56 | c1a9b5e | build: take wire_weaver 0.28.1 and canzone 0.6.8 | 143 | 143 | 285 | 291080 | 291080 | 6.3 | 6.3 | 0.0 |
| 31 Dec 2026 | deps | 15bbb02 | 53550aa | build: take wire_weaver 0.31.0 and ww_stdlib 0.34.0 | 143 | 143 | 285 | 291816 | 291816 | 6.3 | 6.3 | 0.0 |
| 31 Dec 2026 | info | d91703e | 15bbb02 | release: 0.5.7 | 143 | 2 | 2 | 4096 | 2048 | 6.3 | 0.1 | 6.2 |
| 31 Dec 2026 | info | 14d1d9e | dc23a30 | release: 0.5.8 | 143 | 2 | 2 | 4096 | 2048 | 6.3 | 0.1 | 6.2 |
| 31 Dec 2026 | info | 53550aa | 53550aa (+3600 s) | build: take wire_weaver 0.31.0 and ww_stdlib 0.34.0 | 143 | 2 | 2 | 4096 | 2048 | 6.3 | 0.1 | 6.2 |
| 22 Dec 2026 | info | 8b0b845 | 8b0b845 (+3600 s) | fix(fw): store what the bus set at once | 139 | 2 | 2 | 4096 | 2048 | 6.1 | 0.1 | 6.0 |

| median | pairs | pages | changed pages | bytes in place | full s | delta s | saved s |
| --- | --- | --- | --- | --- | --- | --- | --- |
| code | 3 | 142 | 139 | 282920 | 6.2 | 6.1 | 0.0 |
| both | 4 | 139 | 139 | 282712 | 6.1 | 6.1 | 0.0 |
| deps | 4 | 142 | 142 | 288912 | 6.2 | 6.2 | 0.0 |
| info | 4 | 143 | 2 | 4096 | 6.3 | 0.1 | 6.2 |

