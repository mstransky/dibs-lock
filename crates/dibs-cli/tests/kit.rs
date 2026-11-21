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
