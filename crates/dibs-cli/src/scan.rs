//! `dibs scan`: a heuristic, dependency-free read of a repo's write paths.
//!
//! It proposes a key map; it never decides anything. Every row is a guess an
//! agent (or a person) must check, which the output says.

use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    /// A Dibs hold is already around it.
    Governed,
    /// A version check was found, no hold yet.
    VersionChecked,
    /// Neither: add a version check first.
    NoVersionCheck,
}

#[derive(Clone, Debug)]
pub struct Hit {
    pub file: String,
    pub line: usize,
    pub kind: &'static str,
    pub what: String,
    pub key: String,
    pub state: State,
    /// Evidence of a version check on the endpoint or its entity, whether or not a hold is there.
    pub versioned: bool,
    /// Releases, reprioritizes or delegates a hold rather than writing a record.
    pub manages: bool,
    /// `dibs-lint-ignore` on this line or the one above.
    pub ignored: bool,
}

const SKIP_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    "bin",
    "obj",
    "dist",
    "build",
    "venv",
    ".venv",
    "__pycache__",
    "test",
    "tests",
    "__tests__",
    "migrations",
];
const EXTS: &[&str] = &["cs", "java", "kt", "ts", "js", "py", "go"];
const WINDOW: usize = 40;
/// Written in a comment on a write path's line, or the line above, to exempt it from `dibs lint`.
pub const IGNORE: &str = "dibs-lint-ignore";

const GOVERNED: &[&str] = &[
    "withdibs(",
    "holdasync",
    "dibs.hold",
    "dibs.guard(",
    "dibsclient",
    "@dibs",
];
/// A route that gives a hold back or reorders the line manages a lock; it does not write a governed record.
const MANAGES: &[&str] = &[
    ".release(",
    "releaseasync(",
    "reprioritize(",
    "reprioritizeasync(",
    ".delegate(",
    "delegateasync(",
];
/// Evidence on the endpoint itself.
const CHECK: &[&str] = &[
    "if-match",
    "ifmatch",
    "etag",
    "row_version",
    "rowversion",
    "expectedversion",
    "expected_version",
    "optimisticlock",
];
/// Evidence on the entity, so it covers the whole file.
const CHECK_FILE: &[&str] = &[
    "[timestamp]",
    "concurrencycheck",
    "@version",
    "isrowversion",
];

fn files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let p = e.path();
        let name = e.file_name().to_string_lossy().to_string();
        if p.is_dir() {
            if !SKIP_DIRS.contains(&name.as_str()) && !name.ends_with("Tests") {
                files(&p, out);
            }
        } else if p
            .extension()
            .and_then(|x| x.to_str())
            .is_some_and(|x| EXTS.contains(&x))
            && !name.ends_with(".d.ts")
        {
            out.push(p);
        }
    }
}

fn http_verb(line: &str) -> Option<&'static str> {
    const ATTR: [(&str, &str); 12] = [
        (".MapPut(", "PUT"),
        (".MapPost(", "POST"),
        (".MapPatch(", "PATCH"),
        (".MapDelete(", "DELETE"),
        ("[HttpPut", "PUT"),
        ("[HttpPost", "POST"),
        ("[HttpPatch", "PATCH"),
        ("[HttpDelete", "DELETE"),
        ("@PutMapping", "PUT"),
        ("@PostMapping", "POST"),
        ("@PatchMapping", "PATCH"),
        ("@DeleteMapping", "DELETE"),
    ];
    for (pat, verb) in ATTR {
        if line.contains(pat) {
            return Some(verb);
        }
    }
    let t = line.trim_start();
    for (m, verb) in [
        ("put", "PUT"),
        ("post", "POST"),
        ("patch", "PATCH"),
        ("delete", "DELETE"),
    ] {
        // express-style `app.put("/x", ...)` and python `@router.post("/x")`
        let prefixed = ["app", "router", "server", "api", "r"]
            .iter()
            .any(|p| t.starts_with(&format!("{p}.{m}(")) || t.starts_with(&format!("@{p}.{m}(")));
        if prefixed {
            return Some(verb);
        }
    }
    None
}

fn persist_kind(line: &str) -> bool {
    let l = line.to_lowercase();
    l.contains("savechanges")
        || l.contains(".save(")
        || l.contains(".saveall(")
        || l.contains("session.commit()")
        || l.contains(".updateone(")
        || l.contains("findoneandupdate(")
        || (l.contains("update ") && l.contains(" set "))
}

fn job_kind(line: &str) -> bool {
    line.contains(": BackgroundService")
        || line.contains("IHostedService")
        || line.contains("@Scheduled")
        || line.contains("RecurringJob")
        || line.contains("cron.schedule(")
        || line.contains("@shared_task")
}

fn first_literal(line: &str) -> Option<String> {
    let (i, q) = line.char_indices().find(|(_, c)| *c == '"' || *c == '\'')?;
    let rest = &line[i + 1..];
    let end = rest.find(q)?;
    Some(rest[..end].to_string())
}

fn singular(s: &str) -> String {
    if let Some(stem) = s.strip_suffix("ies") {
        format!("{stem}y")
    } else if s.ends_with("ss") || !s.ends_with('s') {
        s.to_string()
    } else {
        s[..s.len() - 1].to_string()
    }
}

fn is_param(seg: &str) -> bool {
    (seg.starts_with('{') && seg.ends_with('}'))
        || seg.starts_with(':')
        || (seg.starts_with('<') && seg.ends_with('>'))
}

/// `/api/notes/{id}/append` becomes `note/{id}`; no route or no parameter
/// becomes `?/{id}`, which the reader must fill in.
fn key_from_route(route: Option<&str>) -> String {
    let Some(route) = route else {
        return "?/{id}".into();
    };
    let segs: Vec<&str> = route.split('/').filter(|s| !s.is_empty()).collect();
    for (i, s) in segs.iter().enumerate() {
        if is_param(s) && i > 0 {
            let param = s.trim_matches(|c| "{}:<>".contains(c));
            return format!("{}/{{{}}}", singular(segs[i - 1]), param);
        }
    }
    "?/{id}".into()
}

fn lower_contains(lines: &[String], pats: &[&str]) -> bool {
    lines.iter().any(|l| {
        let l = l.to_lowercase();
        pats.iter().any(|p| l.contains(p))
    })
}

fn versioned(window: &[String], file_text_lc: &str) -> bool {
    lower_contains(window, CHECK) || CHECK_FILE.iter().any(|p| file_text_lc.contains(p))
}

fn state_for(window: &[String], file_text_lc: &str) -> State {
    if lower_contains(window, GOVERNED) {
        State::Governed
    } else if versioned(window, file_text_lc) {
        State::VersionChecked
    } else {
        State::NoVersionCheck
    }
}

pub fn scan(root: &Path) -> Vec<Hit> {
    let mut paths = Vec::new();
    files(root, &mut paths);
    let mut hits = Vec::new();
    for p in paths {
        let Ok(text) = fs::read_to_string(&p) else {
            continue;
        };
        let lines: Vec<String> = text.lines().map(str::to_owned).collect();
        let text_lc = text.to_lowercase();
        let rel = p
            .strip_prefix(root)
            .unwrap_or(&p)
            .to_string_lossy()
            .replace('\\', "/");
        // Entry points first (HTTP and jobs), so that a save inside one is
        // part of it rather than a second row.
        let entries: Vec<(usize, &'static str, String)> = lines
            .iter()
            .enumerate()
            .filter_map(|(i, l)| {
                if let Some(v) = http_verb(l) {
                    let route = first_literal(l).unwrap_or_default();
                    Some((i, "http", format!("{v} {route}")))
                } else if job_kind(l) {
                    Some((i, "job", l.trim().to_string()))
                } else {
                    None
                }
            })
            .collect();
        let mut covered = vec![false; lines.len()];
        for (n, (i, kind, what)) in entries.iter().enumerate() {
            let next = entries.get(n + 1).map_or(lines.len(), |e| e.0);
            let end = (*i + WINDOW).min(next).min(lines.len());
            // Attributes sit above the method: look a few lines back as well.
            let all = lines[i.saturating_sub(3)..end].to_vec();
            covered[*i..end].iter_mut().for_each(|c| *c = true);
            let route = first_literal(&lines[*i]).filter(|r| r.starts_with('/'));
            hits.push(Hit {
                file: rel.clone(),
                line: i + 1,
                kind,
                what: what.trim().to_string(),
                key: if *kind == "http" {
                    key_from_route(route.as_deref())
                } else {
                    "(many or none)".into()
                },
                state: state_for(&all, &text_lc),
                versioned: versioned(&all, &text_lc),
                manages: lower_contains(&all, MANAGES),
                ignored: lines[i.saturating_sub(1)..=*i]
                    .iter()
                    .any(|l| l.contains(IGNORE)),
            });
        }
        for (i, l) in lines.iter().enumerate() {
            if !covered[i] && persist_kind(l) {
                hits.push(Hit {
                    file: rel.clone(),
                    line: i + 1,
                    kind: "save",
                    what: l.trim().to_string(),
                    key: "?/{id}".into(),
                    state: state_for(&[], &text_lc),
                    versioned: versioned(&[], &text_lc),
                    manages: false,
                    ignored: lines[i.saturating_sub(1)..=i]
                        .iter()
                        .any(|l| l.contains(IGNORE)),
                });
            }
        }
    }
    hits.sort_by(|a, b| (&a.file, a.line).cmp(&(&b.file, b.line)));
    hits
}

fn next_step(s: State) -> &'static str {
    match s {
        State::Governed => "already has a hold",
        State::VersionChecked => "add a hold",
        State::NoVersionCheck => "no version check found: add one first, then a hold",
    }
}

fn cell(s: &str) -> String {
    s.replace('|', "\\|").replace('`', "'")
}

pub fn render_md(hits: &[Hit]) -> String {
    let mut o = String::from(
        "# Dibs key map (proposed by `dibs scan`)\n\n\
         Heuristic, so every row is a guess: check each against the code, fix the key,\n\
         and delete rows that are not governed records. The key is the aggregate\n\
         root the write's version check protects, as `type/id`.\n\n",
    );
    if hits.is_empty() {
        o.push_str(
            "No write paths found. Nothing to do, or the code is in a language `dibs scan` \
             does not read (cs, java, kt, ts, js, py, go).\n",
        );
        return o;
    }
    o.push_str("| Where | Kind | Write path | Proposed key | Next step |\n|---|---|---|---|---|\n");
    for h in hits {
        o.push_str(&format!(
            "| `{}:{}` | {} | `{}` | `{}` | {} |\n",
            h.file,
            h.line,
            h.kind,
            cell(&h.what),
            h.key,
            next_step(h.state)
        ));
    }
    let count = |s| hits.iter().filter(|h| h.state == s).count();
    o.push_str(&format!(
        "\n{} write path(s): {} with a hold, {} to wrap, {} with no version check.\n\
         Rows of kind `job` and `save` may touch many records: hold per record, or use\n\
         `dibs status-many` and skip held keys.\n",
        hits.len(),
        count(State::Governed),
        count(State::VersionChecked),
        count(State::NoVersionCheck)
    ));
    o
}

pub fn render_json(hits: &[Hit]) -> String {
    let rows: Vec<serde_json::Value> = hits
        .iter()
        .map(|h| {
            let state = match h.state {
                State::Governed => "governed",
                State::VersionChecked => "version_checked",
                State::NoVersionCheck => "no_version_check",
            };
            serde_json::json!({
                "file": h.file, "line": h.line, "kind": h.kind, "path": h.what,
                "key": h.key, "state": state,
            })
        })
        .collect();
    serde_json::to_string(&rows).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_from_routes() {
        assert_eq!(key_from_route(Some("/notes/{id}")), "note/{id}");
        assert_eq!(
            key_from_route(Some("/api/v1/orders/:orderId/lines")),
            "order/{orderId}"
        );
        assert_eq!(key_from_route(Some("/categories/<cid>")), "category/{cid}");
        assert_eq!(key_from_route(Some("/status")), "?/{id}");
        assert_eq!(key_from_route(None), "?/{id}");
    }

    #[test]
    fn literals() {
        assert_eq!(
            first_literal(r#"app.MapPut("/x/{id}", h)"#).as_deref(),
            Some("/x/{id}")
        );
        assert_eq!(first_literal("no quotes"), None);
    }
}
