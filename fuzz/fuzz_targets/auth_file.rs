//! The `--auth-file` parser takes any text: it may refuse it, never panic, and what it accepts must check out.
#![no_main]

use libfuzzer_sys::fuzz_target;

#[path = "../../crates/dibsd/src/auth.rs"]
#[allow(dead_code)]
mod auth;

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    let Ok(auth) = auth::Auth::parse(text) else {
        return;
    };
    for line in text.lines() {
        if let Some(secret) = line.split_whitespace().next() {
            if let Some(id) = auth.check(secret) {
                assert!(id.may_act_as(&id.name), "an identity may act as itself");
                let _ = id.may_use_key("k");
            }
        }
    }
    let _ = auth.check("");
});
