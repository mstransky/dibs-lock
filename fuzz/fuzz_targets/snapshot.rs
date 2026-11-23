//! A snapshot file that parses must be safe to run on: whatever it holds, ticking and a few commands may not panic.
#![no_main]

use dibs_core::{Command, Engine};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(mut engine) = serde_json::from_slice::<Engine>(data) else {
        return;
    };
    engine.skip_tokens(1_000_000);
    for now in [0, 1_000, u64::MAX / 2, u64::MAX] {
        let _ = engine.apply(Command::Tick, now);
    }
    let keys: Vec<String> = engine.records().map(|(k, _)| k.clone()).collect();
    for k in &keys {
        let _ = engine.status(k);
        let _ = engine.queue_view(k, 1_000);
        let _ = engine.changes_since(k, 0);
    }
    let _ = serde_json::to_vec(&engine).expect("serialize");
});
