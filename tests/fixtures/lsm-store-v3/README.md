# A store written by the vendored engine's origin

`tests/data/lsm_store_format.rs` opens this store to prove that the on-disk
format has not changed. It was written on Linux x86-64 by a program linked to
the exact revision recorded in `src/vendor/lsm_engine/README.md`, not by this
crate. Do not regenerate it with this crate: that would prove nothing.

Two things differ from what the program left on disk. `0.jnl` is stored without
its zero padding up to 64 MiB, and the empty `lock` file is missing; the test
restores both.
