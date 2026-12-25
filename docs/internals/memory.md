# Memory footprint notes

Measured on NixOS, tuigram 1.9.0, a real TDLib session (~100 MB database).
Workload: opening a chat from the list, scrolling its history (`k`), then
five more chats the same way. RSS read from `/proc/<pid>/status`.

| Configuration                                | Steady-state RSS | Peak  |
|----------------------------------------------|------------------|-------|
| 1.9.0, glibc malloc defaults                 | 149 MB           | 149 MB|
| glibc + `MALLOC_ARENA_MAX=2` + `MALLOC_TRIM_THRESHOLD_=65536` | **106 MB** | **117 MB** |
| `mimalloc` global allocator (a separate branch, 18a4a2c) | 126 MB | 176 MB |
| mimalloc + the same glibc env (no-op for it) | 127 MB           | 182 MB |

A long-running instance (6 h, real use) sat at 172–232 MB with a flat
plateau — caches fill with content, then stop growing; no leak signal.

## Conclusions

- Most of the RSS is TDLib's in-memory caches (message database, chats,
  files). That memory *is* the convenience: instant history, search and
  notifications. There is no big win that doesn't trade it away
  (`use_message_database=false` would cut RSS hard, but scrolling back
  would hit the network every time).
- tuigram's own caches are already bounded: `MAX_AVATARS` chat photos,
  `MAX_READY` images, `MAX_LARGE` window-sized ones (`src/images.rs`;
  300, 200 and 4 when measured).
- The cheap win is glibc arena/trim tuning: tokio + TDLib run ~19
  threads, glibc spawns up to 8×CPU malloc arenas, each hoarding freed
  memory. `MALLOC_ARENA_MAX=2` + a low trim threshold measured **−43 MB
  (−29 %)**, with zero behavior change. Applied in our deployment's
  systemd user service (`Environment=`), not in the code — it's a
  deployment detail, not something upstream should hardcode.
- `mimalloc` as the Rust global allocator (tried on a separate branch) was
  measured *worse*: it trims hard after idle
  (176 → 126 MB) but peaks higher and settles ~20 MB above tuned glibc.
  It only replaces the Rust-side allocator; TDLib's C++ side still uses
  the system one, which is where the bulk lives. Not merged, not PR'd.

## How to reproduce

Only the user runs this, never an agent: it opens chats in the real session, which sends read receipts to real people.

Run tuigram in tmux (`-x 220 -y 50`), drive it with `send-keys`:
`Enter` (open top chat), 40× `k`, `h`, `j`, `Enter`, 40× `k`, `h`,
then 5 × (`j`, `Enter`, 20× `k`, `h`). Read `VmRSS`/`VmHWM` from
`/proc/<pid>/status` during and ~45 s after.
