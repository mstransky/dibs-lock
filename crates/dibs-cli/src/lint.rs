//! `dibs lint`: `dibs scan` as a check. It reads the same write routes and says, one line each in the
//! `file:line: warning: message` shape every editor and CI log can show, which ones are not safe yet:
//! a route with no hold, or a route with a hold but no version check. Jobs and bare saves are left to
//! `dibs scan`, which proposes keys for them, because a guess there is too often wrong to fail a build on.
//!
//! Like the other checks (the Roslyn analyzer, the ESLint plugin) it is a heuristic over text, and a route
//! that really changes no governed record is exempted with `dibs-lint-ignore: why` on its line or the one above.

use crate::scan::{Hit, State, IGNORE};

#[derive(Debug, PartialEq, Eq)]
pub struct Finding {
    pub file: String,
    pub line: usize,
    /// `no-hold` or `version-check`.
    pub rule: &'static str,
    pub message: String,
}

pub fn lint(hits: &[Hit]) -> Vec<Finding> {
    let mut out = Vec::new();
    for h in hits.iter().filter(|h| h.kind == "http" && !h.ignored) {
        if h.manages && h.state != State::Governed {
            continue;
        }
        let (rule, message) = match (h.state, h.versioned) {
            (State::Governed, true) => continue,
            (State::Governed, false) => (
                "version-check",
                format!(
                    "`{}` takes a Dibs hold but no version check was found: read If-Match / an ETag / a row version \
                     (or compare the lease token with a stored last token) and fail the stale write with 409 or 412. \
                     Dibs orders writers; it does not make a write correct",
                    h.what
                ),
            ),
            (_, true) => (
                "no-hold",
                format!(
                    "`{}` is a write route with no Dibs hold: wrap it in one (key `{}` if that is the record the version check protects)",
                    h.what, h.key
                ),
            ),
            (_, false) => (
                "no-hold",
                format!(
                    "`{}` is a write route with no Dibs hold and no version check: add the version check first, \
                     then wrap it in a hold (key `{}` if that is the record it protects)",
                    h.what, h.key
                ),
            ),
        };
        out.push(Finding {
            file: h.file.clone(),
            line: h.line,
            rule,
            message: format!("{message}. If it changes no governed record, write `{IGNORE}: why` on that line or the one above"),
        });
    }
    out
}

pub fn render_text(findings: &[Finding]) -> String {
    findings
        .iter()
        .map(|f| {
            format!(
                "{}:{}: warning: {} [dibs-lint/{}]\n",
                f.file, f.line, f.message, f.rule
            )
        })
        .collect()
}

pub fn render_json(findings: &[Finding]) -> String {
    let rows: Vec<_> = findings
        .iter()
        .map(|f| serde_json::json!({ "file": f.file, "line": f.line, "rule": f.rule, "message": f.message }))
        .collect();
    serde_json::to_string(&rows).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(kind: &'static str, state: State, versioned: bool, ignored: bool) -> Hit {
        Hit {
            file: "a.cs".into(),
            line: 3,
            kind,
            what: "PUT /orders/{id}".into(),
            key: "order/{id}".into(),
            state,
            versioned,
            manages: false,
            ignored,
        }
    }

    #[test]
    fn says_what_is_missing() {
        let f = lint(&[
            hit("http", State::NoVersionCheck, false, false),
            hit("http", State::VersionChecked, true, false),
            hit("http", State::Governed, false, false),
        ]);
        let rules: Vec<_> = f.iter().map(|f| f.rule).collect();
        assert_eq!(rules, ["no-hold", "no-hold", "version-check"]);
        assert!(f[0].message.contains("add the version check first"));
        assert!(f[1].message.contains("`order/{id}`"));
    }

    #[test]
    fn leaves_alone_what_is_safe_ignored_or_not_a_route() {
        assert!(lint(&[
            hit("http", State::Governed, true, false),
            hit("http", State::NoVersionCheck, false, true),
            hit("job", State::NoVersionCheck, false, false),
            hit("save", State::NoVersionCheck, false, false),
        ])
        .is_empty());
    }

    #[test]
    fn a_route_that_only_releases_or_reorders_is_not_a_write() {
        let mut h = hit("http", State::NoVersionCheck, false, false);
        h.manages = true;
        assert!(lint(&[h]).is_empty());
    }

    #[test]
    fn text_is_one_line_per_finding() {
        let t = render_text(&lint(&[hit("http", State::NoVersionCheck, false, false)]));
        assert!(t.starts_with("a.cs:3: warning: "), "{t}");
        assert!(t.trim_end().ends_with("[dibs-lint/no-hold]"), "{t}");
        assert_eq!(t.lines().count(), 1);
    }
}
