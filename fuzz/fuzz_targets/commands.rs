//! Lines of JSON decoded as `Command`s and applied in order with a clock that only moves forward.
//! Nothing may panic, and the state must survive a snapshot round trip unchanged (as saved). The first byte picks the clock's
//! start: bit 0 puts it next to `u64::MAX`, where `now + window_ms` used to overflow.
#![no_main]

use dibs_core::{Command, Engine};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Some((&mode, rest)) = data.split_first() else {
        return;
    };
    let mut now: u64 = if mode & 1 == 1 { u64::MAX - 1_000_000 } else { 0 };
    let step = 1 + u64::from(mode >> 1);
    let mut engine = Engine::default();
    for line in rest.split(|&b| b == b'\n') {
        let Ok(cmd) = serde_json::from_slice::<Command>(line) else {
            continue;
        };
        now = now.saturating_add(step * line.len() as u64);
        let _ = engine.apply(cmd, now);
        let _ = engine.apply(Command::Tick, now);
    }
    let bytes = serde_json::to_vec(&engine).expect("serialize");
    let again: Engine = serde_json::from_slice(&bytes).expect("a snapshot we wrote must load");
    // Compared as JSON: derived bookkeeping such as `next_due` is not saved and is rebuilt after a load.
    assert_eq!(
        bytes,
        serde_json::to_vec(&again).expect("serialize"),
        "snapshot round trip changed the state"
    );
});
