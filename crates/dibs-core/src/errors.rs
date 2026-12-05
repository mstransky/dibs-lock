//! The one list of error codes, with the hint an agent can act on.
//!
//! Engine codes come from [`ErrorCode`](crate::ErrorCode); the server adds
//! `bad_request`, `not_leader` and `unavailable`. `dibsd` copies `hint` and
//! `doc` into every error reply, the CLI prints them, and the error tables in
//! `docs/` are generated from [`ERRORS`] (a test fails if they drift).

use crate::ErrorCode;

pub struct ErrorInfo {
    pub code: &'static str,
    /// One line: what happened and what to do next.
    pub hint: &'static str,
}

/// Where each code is explained.
pub const DOC: &str = "docs/protocol.md#errors";

pub const ERRORS: &[ErrorInfo] = &[
    ErrorInfo {
        code: "invalid_window",
        hint: "window_ms must be between 1 and --max-window-ms (default 86400000); send a lease length such as 30000.",
    },
    ErrorInfo {
        code: "queue_full",
        hint: "the line for this key is at --max-queue; you got no token. Retry later or use wait:false to see the owner.",
    },
    ErrorInfo {
        code: "unknown_token",
        hint: "no live claim has this token: it expired, was released or never existed. Acquire again; your version check protects the data.",
    },
    ErrorInfo {
        code: "not_owner",
        hint: "only the current owner can do this; check status for who owns the key now.",
    },
    ErrorInfo {
        code: "not_queued",
        hint: "this token is not waiting in the line (it may already own the key), or it has no open request to decline; check status.",
    },
    ErrorInfo {
        code: "nested_delegation",
        hint: "a delegate cannot delegate again; release or wait until the key returns to the delegator.",
    },
    ErrorInfo {
        code: "limit_exceeded",
        hint: "a size, count or rate cap was hit (--max-key-bytes, --max-list-entries, --max-viewers, --max-records, --max-reason-bytes, or a second request for a turn inside --request-gap-ms); nothing was changed. Shorten the key, actor id, reason or list, wait a little, or free some keys.",
    },
    ErrorInfo {
        code: "intent_refused",
        hint: "someone ahead of you declared an intent this server will not queue behind (for example delete), so the record is about to change or vanish; nothing was queued. Reload the record and ask again later.",
    },
    ErrorInfo {
        code: "unauthorized",
        hint: "this server needs credentials: send an auth request with your token as the first request on the connection.",
    },
    ErrorInfo {
        code: "forbidden",
        hint: "your credentials do not allow this actor id, this key or this token (it was issued to another client); see the message for what they allow.",
    },
    ErrorInfo {
        code: "not_reserved",
        hint: "the key is not held as an offline reservation: reserve it first, or there is nothing to extend.",
    },
    ErrorInfo {
        code: "reserved",
        hint: "the key is held as an offline reservation, which cannot be delegated: the holder releases it, or an administrator breaks it.",
    },
    ErrorInfo {
        code: "bad_request",
        hint: "the request is malformed or the op is unknown; see the message and the op table in docs/protocol.md.",
    },
    ErrorInfo {
        code: "too_many_keys",
        hint: "status_many takes at most --max-status-keys keys per request; split the list and ask again.",
    },
    ErrorInfo {
        code: "too_many_subscriptions",
        hint: "this connection already follows --max-subscriptions keys; leave or unwatch some, or use another connection.",
    },
    ErrorInfo {
        code: "line_too_long",
        hint: "a request line was longer than --max-line-bytes; the server closed the connection. Send smaller requests.",
    },
    ErrorInfo {
        code: "too_many_connections",
        hint: "the server is at --max-connections (or --max-connections-per-ip for your address) and closed this connection; retry later with backoff, and share one connection per process.",
    },
    ErrorInfo {
        code: "rate_limited",
        hint: "this connection sent more than --max-requests-per-sec; the request was not run. Wait `retry_after_ms` and send it again.",
    },
    ErrorInfo {
        code: "not_leader",
        hint: "this node is a follower; reconnect to the address in `leader` (or try the next node) and resend.",
    },
    ErrorInfo {
        code: "unavailable",
        hint: "the cluster did not confirm the command, so it may or may not have applied; ask `outcome` with your idempotency key, and fail closed meanwhile.",
    },
];

pub fn info(code: &str) -> Option<&'static ErrorInfo> {
    ERRORS.iter().find(|e| e.code == code)
}

impl ErrorCode {
    /// Exhaustive on purpose: a new variant does not compile until it has a
    /// row in [`ERRORS`].
    pub fn info(self) -> &'static ErrorInfo {
        let code = match self {
            ErrorCode::InvalidWindow => "invalid_window",
            ErrorCode::QueueFull => "queue_full",
            ErrorCode::UnknownToken => "unknown_token",
            ErrorCode::NotOwner => "not_owner",
            ErrorCode::NotQueued => "not_queued",
            ErrorCode::NestedDelegation => "nested_delegation",
            ErrorCode::LimitExceeded => "limit_exceeded",
            ErrorCode::IntentRefused => "intent_refused",
            ErrorCode::NotReserved => "not_reserved",
            ErrorCode::Reserved => "reserved",
        };
        info(code).expect("every ErrorCode has a row in ERRORS")
    }
}

/// The Markdown table inserted between `<!-- errors:begin -->` and
/// `<!-- errors:end -->` in the docs.
pub fn table_md() -> String {
    let mut s = String::from("| Code | What to do |\n|---|---|\n");
    for e in ERRORS {
        s.push_str(&format!("| `{}` | {} |\n", e.code, e.hint));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn every_engine_code_has_a_hint_and_serde_name_matches() {
        for c in [
            ErrorCode::InvalidWindow,
            ErrorCode::QueueFull,
            ErrorCode::UnknownToken,
            ErrorCode::NotOwner,
            ErrorCode::NotQueued,
            ErrorCode::NestedDelegation,
            ErrorCode::LimitExceeded,
            ErrorCode::IntentRefused,
            ErrorCode::NotReserved,
            ErrorCode::Reserved,
        ] {
            let wire = serde_json::to_value(c).unwrap();
            assert_eq!(wire.as_str(), Some(c.info().code));
            assert!(c.info().hint.len() > 20);
        }
    }

    #[test]
    fn codes_are_unique_and_hints_are_one_line() {
        for (i, e) in ERRORS.iter().enumerate() {
            assert!(ERRORS[..i].iter().all(|o| o.code != e.code), "{}", e.code);
            assert!(
                !e.hint.contains('\n') && !e.hint.contains('|'),
                "{}",
                e.code
            );
        }
    }

    /// Every `"code":"x"` in the conformance fixtures is a known code.
    #[test]
    fn fixtures_only_use_known_codes() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../conformance");
        let mut seen = 0;
        for f in std::fs::read_dir(dir).unwrap().flatten() {
            let p = f.path();
            if p.extension().and_then(|e| e.to_str()) != Some("ndjson") {
                continue;
            }
            let text = std::fs::read_to_string(&p).unwrap();
            for part in text.split("\"code\":\"").skip(1) {
                let code = part.split('"').next().unwrap();
                seen += 1;
                assert!(
                    info(code).is_some(),
                    "{}: code {code:?} has no hint",
                    p.display()
                );
            }
        }
        assert!(seen > 5);
    }

    fn block(text: &str) -> Option<&str> {
        let a = text.find("<!-- errors:begin -->")? + "<!-- errors:begin -->".len();
        let b = text.find("<!-- errors:end -->")?;
        Some(text[a..b].trim_matches(['\r', '\n']))
    }

    /// The docs carry the generated table. Run with `DIBS_BLESS=1` to rewrite.
    #[test]
    fn docs_tables_match_the_source() {
        let want = table_md();
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs");
        for name in ["protocol.md", "integrate.md"] {
            let path = root.join(name);
            let text = std::fs::read_to_string(&path).unwrap();
            let have = block(&text)
                .unwrap_or_else(|| {
                    panic!("{name} needs <!-- errors:begin --> / <!-- errors:end -->")
                })
                .replace("\r\n", "\n");
            if have != want.trim_end() {
                if std::env::var_os("DIBS_BLESS").is_some() {
                    let a =
                        text.find("<!-- errors:begin -->").unwrap() + "<!-- errors:begin -->".len();
                    let b = text.find("<!-- errors:end -->").unwrap();
                    let nl = if text.contains("\r\n") { "\r\n" } else { "\n" };
                    let table = want.trim_end().replace('\n', nl);
                    let new = format!("{}{nl}{table}{nl}{}", &text[..a], &text[b..]);
                    std::fs::write(&path, new).unwrap();
                } else {
                    panic!("docs/{name} error table is stale: run `DIBS_BLESS=1 cargo test -p dibs-core docs_tables`");
                }
            }
        }
    }
}
