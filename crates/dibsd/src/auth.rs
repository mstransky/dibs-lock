//! Who may talk to dibsd, and about which keys.
//!
//! `--auth-file` lists one credential per line: `SECRET NAME [PREFIX ...]`. A connection must send
//! `{"op":"auth","token":SECRET}` first; until then every op except `ping` is refused. The name is bound to the
//! connection: an `actor.id` in a request must be the name or start with `NAME/`, so one client cannot act as another.
//! With prefixes, every key the client names must start with one of them.

use std::collections::HashSet;
use std::sync::Arc;

/// A secret shorter than this is refused at startup.
pub const MIN_SECRET_LEN: usize = 16;

#[derive(Debug)]
pub struct Identity {
    pub name: String,
    pub prefixes: Vec<String>,
}

#[derive(Debug, Default)]
pub struct Auth {
    entries: Vec<(String, Arc<Identity>)>,
}

/// Equality that does not stop at the first differing byte.
fn ct_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let mut diff = (a.len() ^ b.len()) as u8;
    for i in 0..a.len().max(b.len()) {
        diff |= a.get(i).copied().unwrap_or(0) ^ b.get(i).copied().unwrap_or(0);
    }
    diff == 0
}

impl Auth {
    pub fn parse(text: &str) -> Result<Auth, String> {
        let mut entries = Vec::new();
        let mut secrets = HashSet::new();
        for (n, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let mut parts = line.split_whitespace();
            let (Some(secret), Some(name)) = (parts.next(), parts.next()) else {
                return Err(format!(
                    "line {}: expected `SECRET NAME [PREFIX ...]`",
                    n + 1
                ));
            };
            if secret.len() < MIN_SECRET_LEN {
                return Err(format!(
                    "line {}: the secret for `{name}` is shorter than {MIN_SECRET_LEN} characters",
                    n + 1
                ));
            }
            if name.contains('/') {
                return Err(format!("line {}: a name cannot contain `/`", n + 1));
            }
            if !secrets.insert(secret.to_owned()) {
                return Err(format!("line {}: this secret is already used", n + 1));
            }
            let identity = Identity {
                name: name.to_owned(),
                prefixes: parts.map(str::to_owned).collect(),
            };
            entries.push((secret.to_owned(), Arc::new(identity)));
        }
        if entries.is_empty() {
            return Err("no credentials in the file".into());
        }
        Ok(Auth { entries })
    }

    /// The identity this secret belongs to. Every entry is compared, so timing does not tell which one matched.
    pub fn check(&self, secret: &str) -> Option<Arc<Identity>> {
        let mut found = None;
        for (s, id) in &self.entries {
            if ct_eq(s, secret) {
                found = Some(id.clone());
            }
        }
        found
    }
}

impl Identity {
    pub fn may_act_as(&self, actor_id: &str) -> bool {
        actor_id == self.name
            || actor_id
                .strip_prefix(self.name.as_str())
                .is_some_and(|rest| rest.starts_with('/'))
    }

    pub fn may_use_key(&self, key: &str) -> bool {
        self.prefixes.is_empty() || self.prefixes.iter().any(|p| key.starts_with(p.as_str()))
    }

    /// A policy prefix selects every key that starts with it, so it is allowed only when all of those keys are
    /// ones this identity may use: the prefix must start with one of the identity's own prefixes. `d` and the
    /// empty prefix reach beyond `doc/`, so they are refused.
    pub fn may_set_policy(&self, prefix: &str) -> bool {
        self.prefixes.is_empty() || self.prefixes.iter().any(|p| prefix.starts_with(p.as_str()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str =
        "# comment\nsecret-for-alice-0001 alice doc/ form/\nsecret-for-bot-00000002 bot\n";

    #[test]
    fn parses_names_and_prefixes() {
        let a = Auth::parse(FILE).unwrap();
        let alice = a.check("secret-for-alice-0001").unwrap();
        assert_eq!(alice.name, "alice");
        assert!(alice.may_use_key("doc/1") && !alice.may_use_key("other/1"));
        assert!(a
            .check("secret-for-bot-00000002")
            .unwrap()
            .may_use_key("anything"));
        assert!(a.check("secret-for-alice-0002").is_none());
        assert!(a.check("").is_none());
    }

    #[test]
    fn an_actor_id_is_the_name_or_below_it() {
        let a = Auth::parse(FILE).unwrap();
        let alice = a.check("secret-for-alice-0001").unwrap();
        assert!(alice.may_act_as("alice") && alice.may_act_as("alice/agent-3"));
        assert!(!alice.may_act_as("alice2") && !alice.may_act_as("bot") && !alice.may_act_as(""));
    }

    #[test]
    fn bad_files_are_refused() {
        assert!(Auth::parse("short alice").is_err());
        assert!(Auth::parse("secret-for-alice-0001").is_err());
        assert!(Auth::parse("secret-for-alice-0001 a/b").is_err());
        assert!(Auth::parse("secret-for-alice-0001 a\nsecret-for-alice-0001 b").is_err());
        assert!(Auth::parse("# nothing\n").is_err());
    }
}
