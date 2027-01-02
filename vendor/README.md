# grammers

Lonami's Telegram library <https://codeberg.org/Lonami/grammers>, version 0.12.0, commit e6d80fc,
MIT or Apache 2.0 (`LICENSE-MIT`, `LICENSE-APACHE`). Without its examples, benchmarks, tests and
what only those need. Changed for an ARM9 phone:

- `grammers-mtsender/src/sender.rs`, `grammers-client/src/utils.rs`, `grammers-client/src/client/files.rs`:
  `AtomicI64` from `portable-atomic`, as ARMv5 has no 64-bit atomics.
- `grammers-crypto/src/lib.rs`, `grammers-crypto/src/two_factor_auth.rs`: the prime that Telegram's
  servers use is compared with the known one. Proving it prime again takes this processor more than
  45 seconds, longer than the server waits. Any other prime is still checked as before.
- `grammers-mtsender/src/sender_pool.rs`: connecting gives up after 40 seconds instead of waiting
  for the system's own limit, which is minutes.
