//! `dibs scan` and `dibs init` on small throwaway repos.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const DIBS: &str = env!("CARGO_BIN_EXE_dibs");

fn repo(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("dibs-kit-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

fn put(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, text).unwrap();
}

fn run(dir: &Path, args: &[&str]) -> (i32, String) {
    let o = Command::new(DIBS).args(args).arg(dir).output().unwrap();
    (
        o.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&o.stdout).into_owned(),
    )
}

const UNSAFE: &str = r#"
app.MapPut("/orders/{id}", (string id, Order o, Db db) =>
{
    db.Orders.Update(o);
    db.SaveChanges();
    return Results.Ok();
});
"#;

const CHECKED: &str = r#"
app.MapPut("/notes/{id}", (string id, HttpContext http) =>
{
    var sent = http.Request.Headers.IfMatch.ToString();
    if (sent != have) return Results.Conflict();
    return Results.Ok();
});
app.MapDelete("/notes/{id}", (string id) => Results.Ok()).WithDibs("note/{id}");
"#;

#[test]
fn scan_marks_missing_version_check_and_proposes_keys() {
    let d = repo("scan");
    put(&d, "src/Orders.cs", UNSAFE);
    put(&d, "src/Notes.cs", CHECKED);
    put(&d, "tests/Skipped.cs", UNSAFE);
    put(&d, "node_modules/x/index.js", "app.put('/a/:id', h)");
    let (code, out) = run(&d, &["scan"]);
    assert_eq!(code, 0);
    assert!(
        out.contains("`PUT /orders/{id}` | `order/{id}` | no version check found"),
        "{out}"
    );
    assert!(
        out.contains("`PUT /notes/{id}` | `note/{id}` | add a hold"),
        "{out}"
    );
    assert!(
        out.contains("`DELETE /notes/{id}` | `note/{id}` | already has a hold"),
        "{out}"
    );
    assert!(
        !out.contains("Skipped.cs") && !out.contains("node_modules"),
        "{out}"
    );
    // the save inside the handler belongs to the handler, not a second row
    assert_eq!(out.matches("src/Orders.cs").count(), 1, "{out}");
}

#[test]
fn scan_json_and_out_file() {
    let d = repo("json");
    put(&d, "a.ts", "router.post('/carts/:cartId/items', h);");
    let o = Command::new(DIBS)
        .args(["--json", "scan"])
        .arg(&d)
        .output()
        .unwrap();
    let rows: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(rows[0]["key"], "cart/{cartId}");
    assert_eq!(rows[0]["state"], "no_version_check");

    let file = d.join("dibs-keys.md");
    let st = Command::new(DIBS)
        .args(["scan", "--out"])
        .arg(&file)
        .arg(&d)
        .status()
        .unwrap();
    assert!(st.success());
    assert!(fs::read_to_string(file).unwrap().contains("cart/{cartId}"));
}

#[test]
fn init_is_idempotent_and_keeps_existing_text() {
    let d = repo("init");
    put(&d, "CLAUDE.md", "# Mine\n\nKeep this.\n");
    let (code, out) = run(&d, &["init"]);
    assert_eq!(code, 0, "{out}");
    assert!(
        out.contains("created AGENTS.md") && out.contains("updated CLAUDE.md"),
        "{out}"
    );
    let claude = fs::read_to_string(d.join("CLAUDE.md")).unwrap();
    assert!(claude.starts_with("# Mine") && claude.contains("Keep this."));
    assert!(claude.contains("Never remove or weaken a version check"));
    let skill = fs::read_to_string(d.join(".claude/skills/dibs-integrate/SKILL.md")).unwrap();
    assert!(
        skill.starts_with("---\nname: dibs-integrate")
            || skill.starts_with("---\r\nname: dibs-integrate")
    );

    let (_, again) = run(&d, &["init"]);
    assert!(
        again.contains("unchanged AGENTS.md") && again.contains("unchanged CLAUDE.md"),
        "{again}"
    );
    assert_eq!(claude, fs::read_to_string(d.join("CLAUDE.md")).unwrap());
}

#[test]
fn scan_rejects_a_missing_directory() {
    let o = Command::new(DIBS)
        .args(["scan", "no-such-dir-xyz"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(2));
}

const SAFE: &str = r#"
app.MapPut("/notes/{id}", (string id, HttpContext http) =>
{
    var sent = http.Request.Headers.IfMatch.ToString();
    if (sent != have) return Results.Conflict();
    return Results.Ok();
}).WithDibs("note/{id}");
"#;

#[test]
fn lint_fails_on_a_route_without_a_hold_and_names_the_fix() {
    let d = repo("lint-bad");
    put(&d, "src/Orders.cs", UNSAFE);
    put(&d, "src/Notes.cs", CHECKED);
    let (code, out) = run(&d, &["lint"]);
    assert_eq!(code, 1, "{out}");
    assert!(
        out.contains("src/Orders.cs:2: warning: `PUT /orders/{id}` is a write route with no Dibs hold and no version check"),
        "{out}"
    );
    assert!(out.contains("[dibs-lint/no-hold]"), "{out}");
    // the checked route still has no hold
    assert!(
        out.contains(
            "src/Notes.cs:2: warning: `PUT /notes/{id}` is a write route with no Dibs hold:"
        ),
        "{out}"
    );
    // the DELETE has a hold but no version check of its own
    assert!(
        out.contains("`DELETE /notes/{id}` takes a Dibs hold but no version check"),
        "{out}"
    );
}

#[test]
fn lint_passes_when_every_route_has_a_hold_and_a_version_check() {
    let d = repo("lint-good");
    put(&d, "src/Notes.cs", SAFE);
    put(
        &d,
        "src/Jobs.cs",
        "public class Sweep : BackgroundService { }\n",
    );
    let (code, out) = run(&d, &["lint"]);
    assert_eq!(
        (code, out.as_str()),
        (0, ""),
        "jobs are for `dibs scan`, not a failure"
    );
}

#[test]
fn lint_flags_a_hold_without_a_version_check() {
    let d = repo("lint-hold");
    put(
        &d,
        "src/A.cs",
        "app.MapPut(\"/a/{id}\", (string id) => Results.Ok()).WithDibs(\"a/{id}\");\n",
    );
    let (code, out) = run(&d, &["lint"]);
    assert_eq!(code, 1, "{out}");
    assert!(
        out.contains("takes a Dibs hold but no version check was found")
            && out.contains("[dibs-lint/version-check]"),
        "{out}"
    );
}

#[test]
fn lint_ignore_comment_exempts_a_route_and_warn_only_does_not_fail() {
    let d = repo("lint-ignore");
    // the comment must be on the route's line or the one above it
    let text = "// dibs-lint-ignore: appends to a log, no governed record\napp.MapPost(\"/log/{id}\", () => Results.Ok());\n";
    put(&d, "src/Orders.cs", text);
    let (code, out) = run(&d, &["lint"]);
    assert_eq!((code, out.as_str()), (0, ""));

    let d = repo("lint-warn");
    put(&d, "src/Orders.cs", UNSAFE);
    let (code, out) = run(&d, &["lint", "--warn-only"]);
    assert_eq!(code, 0);
    assert!(out.contains("[dibs-lint/no-hold]"), "{out}");
}

#[test]
fn lint_json_has_file_line_rule_and_message() {
    let d = repo("lint-json");
    put(&d, "src/Orders.cs", UNSAFE);
    let o = Command::new(DIBS)
        .args(["--json", "lint"])
        .arg(&d)
        .output()
        .unwrap();
    let rows: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(rows[0]["file"], "src/Orders.cs");
    assert_eq!(rows[0]["line"], 2);
    assert_eq!(rows[0]["rule"], "no-hold");
    assert!(rows[0]["message"].as_str().unwrap().contains("order/{id}"));
}

#[test]
fn the_shipped_examples_lint_clean() {
    // every exemption in examples/ says why; a new unguarded route there fails this test
    let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples");
    let (code, out) = run(&examples, &["lint"]);
    assert_eq!((code, out.as_str()), (0, ""), "{out}");
}

#[test]
fn lint_agrees_with_the_agent_eval_apps() {
    // The eval gives an agent an app with a lost-update bug. Lint must flag the routes it is asked to fix, and
    // stay quiet about routes the reference solution already guards.
    let eval = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../eval/agent-adoption");
    let (code, out) = run(&eval.join("app"), &["lint"]);
    assert_eq!(code, 1, "{out}");
    assert!(
        out.contains("`PATCH /tickets/{id}` is a write route with no Dibs hold"),
        "{out}"
    );
    assert!(
        out.contains("`POST /tickets/{id}/append` is a write route with no Dibs hold"),
        "{out}"
    );

    // the reference solution holds both: only the append is left, which takes a hold and needs no version check
    let (_, out) = run(&eval.join("reference/dibs"), &["lint"]);
    assert!(!out.contains("PATCH /tickets/{id}"), "{out}");
    assert!(
        out.contains("`POST /tickets/{id}/append` takes a Dibs hold but no version check"),
        "{out}"
    );
}
