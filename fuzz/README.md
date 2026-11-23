# Fuzz targets

| Target | What it feeds | What must hold |
|---|---|---|
| `commands` | lines of JSON decoded as `Command`, applied with a forward-only clock (bit 0 of the first byte starts it near `u64::MAX`) | no panic; the saved snapshot loads and saves back byte for byte |
| `snapshot` | a snapshot file | if it parses, ticking at any time and reading every key does not panic |
| `auth_file` | the text of an `--auth-file` | no panic; an accepted secret gives an identity that may act as its own name |

They need a nightly toolchain and Linux (the sanitizer runtime does not start on every Windows setup):

```sh
cargo install cargo-fuzz --locked
cd fuzz
cargo +nightly fuzz run commands -- -max_total_time=60
```

`corpus/` holds a few seeds. A crash is written to `artifacts/<target>/`; replay it with
`cargo +nightly fuzz run <target> artifacts/<target>/crash-...`, add a test for it in `dibs-core/src/tests.rs`
(or `dibsd`), then fix it. CI runs each target for `FUZZ_SECONDS` (300) on the schedule.
