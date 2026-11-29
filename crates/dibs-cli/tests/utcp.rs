//! `utcp/dibs-manual.json` played the way a UTCP `cli` client would: expand
//! each tool's command, run it against a real `dibsd --dev`. See ADR 0007.
//! This is not a UTCP client, so the substitution rules are our reading of the
//! spec (`UTCP_ARG_<name>_UTCP_END`, whitespace-split command).

use serde_json::{json, Value};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

const DIBS: &str = env!("CARGO_BIN_EXE_dibs");

fn dibsd() -> PathBuf {
    if let Some(p) = std::env::var_os("DIBSD_BIN") {
        return p.into();
    }
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let st = Command::new(cargo)
        .args(["build", "-p", "dibsd", "--features", "fault-injection"])
        .status()
        .expect("run cargo build -p dibsd");
    assert!(st.success(), "cargo build -p dibsd failed");
    // Next to the binary cargo built for this test crate. (The test executable itself can be under `build/`
    // in a newer cargo, so its parent directories say nothing.)
    let profile_dir = Path::new(DIBS).parent().expect("profile dir");
    profile_dir.join(format!("dibsd{}", std::env::consts::EXE_SUFFIX))
}

struct Server {
    child: Child,
    addr: String,
    _out: BufReader<std::process::ChildStdout>,
}

impl Server {
    fn start() -> Server {
        let mut child = Command::new(dibsd())
            .arg("--dev")
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("start dibsd");
        let mut out = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        out.read_line(&mut line).unwrap();
        let addr = line
            .trim()
            .strip_prefix("dibsd: listening on ")
            .expect("listening line")
            .to_owned();
        Server {
            child,
            addr,
            _out: out,
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn manual() -> Value {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../utcp/dibs-manual.json");
    serde_json::from_slice(&std::fs::read(p).expect("read manual")).expect("manual is JSON")
}

fn tool(m: &Value, name: &str) -> Value {
    m["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == name)
        .unwrap_or_else(|| panic!("no tool {name}"))
        .clone()
}

/// Expand placeholders from `args`, run the command, return (exit code, stdout).
fn call(srv: &Server, m: &Value, name: &str, args: Value) -> (i32, String) {
    let t = tool(m, name);
    let tpl = &t["tool_call_template"];
    assert_eq!(tpl["call_template_type"], "cli");
    let mut cmd = tpl["commands"][0]["command"].as_str().unwrap().to_owned();
    for (k, v) in args.as_object().unwrap() {
        let v = v.as_str().map_or_else(|| v.to_string(), str::to_owned);
        cmd = cmd.replace(&format!("UTCP_ARG_{k}_UTCP_END"), &v);
    }
    assert!(!cmd.contains("UTCP_ARG_"), "unfilled placeholder: {cmd}");
    let mut parts = cmd.split_whitespace();
    assert_eq!(parts.next(), Some("dibs"));
    let o = Command::new(DIBS)
        .args(parts)
        .env("DIBS_ADDR", &srv.addr)
        .output()
        .unwrap();
    (
        o.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&o.stdout).into_owned(),
    )
}

fn first_json(out: &str) -> Value {
    serde_json::from_str(out.lines().next().expect("output")).expect("json")
}

#[test]
fn manual_is_well_formed() {
    let m = manual();
    assert_eq!(m["utcp_version"], "1.0.1");
    assert_eq!(m["manual_version"], env!("CARGO_PKG_VERSION"));
    for t in m["tools"].as_array().unwrap() {
        let name = t["name"].as_str().unwrap();
        let cmd = t["tool_call_template"]["commands"][0]["command"]
            .as_str()
            .unwrap();
        let props = t["inputs"]["properties"].as_object().unwrap();
        let required: Vec<&str> = t["inputs"]["required"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert_eq!(required.len(), props.len(), "{name}: only required inputs");
        for (k, p) in props {
            assert!(
                cmd.contains(&format!("UTCP_ARG_{k}_UTCP_END")),
                "{name}: input {k} unused"
            );
            if p["type"] == "string" && p.get("enum").is_none() {
                assert!(p["pattern"].is_string(), "{name}.{k} needs a pattern");
            }
        }
        // Every placeholder in the command has an input.
        for piece in cmd.split("UTCP_ARG_").skip(1) {
            let arg = piece.split("_UTCP_END").next().unwrap();
            assert!(props.contains_key(arg), "{name}: no input for {arg}");
        }
    }
}

#[test]
fn an_agent_can_acquire_edit_and_release_using_only_the_manual() {
    let srv = Server::start();
    let m = manual();

    let (code, out) = call(
        &srv,
        &m,
        "dibs_acquire",
        json!({"key": "order/42", "actor": "agent-a", "kind": "autonomous",
               "window_ms": 60000, "wait_timeout_ms": 500}),
    );
    assert_eq!(code, 0, "{out}");
    let owner = first_json(&out);
    assert_eq!(owner["result"], "owner");
    let token = owner["token"].as_u64().unwrap();

    // A second agent queues, times out, and leaves no hidden waiter.
    let (code, _) = call(
        &srv,
        &m,
        "dibs_acquire",
        json!({"key": "order/42", "actor": "agent-b", "kind": "assisted",
               "window_ms": 60000, "wait_timeout_ms": 300}),
    );
    assert_eq!(code, 75);

    let (_, out) = call(&srv, &m, "dibs_status", json!({"key": "order/42"}));
    let st = first_json(&out);
    assert_eq!(st["record"]["owner"]["actor"]["id"], "agent-a");
    assert!(st["queue"].as_array().unwrap().is_empty());

    let (_, out) = call(
        &srv,
        &m,
        "dibs_status_many",
        json!({"keys": "order/42 order/43"}),
    );
    let many = first_json(&out);
    assert!(many["records"]["order/42"].is_object());
    assert!(many["records"].get("order/43").is_none());

    let (code, _) = call(
        &srv,
        &m,
        "dibs_renew",
        json!({"key": "order/42", "token": token}),
    );
    assert_eq!(code, 0);

    let (code, _) = call(
        &srv,
        &m,
        "dibs_release_with_change",
        json!({"key": "order/42", "token": token, "version": "v7",
               "fields": "total,status", "idempotency_key": "w-1"}),
    );
    assert_eq!(code, 0);

    let (_, out) = call(&srv, &m, "dibs_outcome", json!({"idempotency_key": "w-1"}));
    assert_eq!(first_json(&out)["outcome"]["version"], "v7");

    // Plain release and leave work and an unknown token is a server error.
    let (_, out) = call(
        &srv,
        &m,
        "dibs_acquire",
        json!({"key": "k2", "actor": "agent-a", "kind": "code",
               "window_ms": 60000, "wait_timeout_ms": 500}),
    );
    let t2 = first_json(&out)["token"].as_u64().unwrap();
    assert_eq!(
        call(&srv, &m, "dibs_release", json!({"key": "k2", "token": t2})).0,
        0
    );
    assert_eq!(
        call(&srv, &m, "dibs_leave", json!({"key": "k2", "token": 999})).0,
        1
    );
}
