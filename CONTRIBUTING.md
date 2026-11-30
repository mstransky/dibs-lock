# Contributing

Thanks for looking. Dibs is small on purpose: speed and footprint are the product, so a change has to earn its place.

## Before you start
- Read `README.md`, `docs/design.md` (rules 1-11) and `docs/decisions/`. A change that goes against a rule or a decision
  needs a new decision record first (see `docs/decisions/`), not just a patch.
- Open an issue for anything bigger than a bug fix, so we can agree on the shape before you write it.

## The checks every change passes
- Rust: `cargo fmt`, `cargo clippy --all-targets` with no warnings, and `cargo test`.
- A change to `crates/dibs-core` needs a test in `src/tests.rs` (the core has no I/O, no clock and no async: ADR 0001).
- A change to `dibs-core` or the request path in `dibsd` also needs `dibs-bench` before and after, compared with
  `docs/performance.md`. A drop of more than 20% in ops/s or p50 needs a fix or a written reason.
- A protocol change updates `docs/protocol.md` in the same change.
- SDK changes run that SDK's tests against a real `dibsd` (`docs/testing.md`). A doc snippet that is marked
  `<!-- docs:NAME -->` must match its tested twin: `python scripts/check-snippets.py`.
- A new dependency needs a reason in the commit (`cargo tree` size and release binary size).

## Two rules that do not bend
- Dibs never makes a write correct. The caller's version check stays mandatory (ADR 0003).
- Time comes from the leader and never goes backwards (ADR 0002).

## Good first issues

Issues labelled `good first issue` are small and self-contained: a snippet for an SDK, a docs page, an example
service. Say in the issue that you are taking it, and ask there if anything is unclear.

## Licence
By sending a change you agree that it is licensed under Apache-2.0, the same as the project (see `LICENSE`).

## Conduct
Be kind and be specific. See `CODE_OF_CONDUCT.md`; reports go to stransky.michal@gmail.com.
