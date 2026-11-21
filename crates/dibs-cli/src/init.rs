//! `dibs init`: leave the rules where every later agent session will read them.

use std::fs;
use std::io;
use std::path::Path;

const SNIPPET: &str = include_str!("../assets/agents-snippet.md");
const SKILL: &str = include_str!("../assets/skill.md");
const BEGIN: &str = "<!-- dibs:begin -->";
const END: &str = "<!-- dibs:end -->";

/// Insert or replace the managed block, leaving the rest of `text` alone.
pub fn with_block(text: &str) -> String {
    let block = format!("{BEGIN}\n{}{END}\n", SNIPPET);
    if let (Some(a), Some(b)) = (text.find(BEGIN), text.find(END)) {
        if a < b {
            let after = text[b + END.len()..].trim_start_matches(['\r', '\n']);
            return format!("{}{block}{after}", &text[..a]);
        }
    }
    if text.trim().is_empty() {
        block
    } else {
        format!("{}\n\n{block}", text.trim_end())
    }
}

fn write_if_changed(path: &Path, new: &str) -> io::Result<&'static str> {
    let old = fs::read_to_string(path).ok();
    if old.as_deref() == Some(new) {
        return Ok("unchanged");
    }
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    fs::write(path, new)?;
    Ok(if old.is_some() { "updated" } else { "created" })
}

/// Returns one line per file touched. Safe to run again.
pub fn init(dir: &Path) -> io::Result<Vec<String>> {
    let mut report = Vec::new();
    // AGENTS.md always; CLAUDE.md only if the repo already has one.
    for name in ["AGENTS.md", "CLAUDE.md"] {
        let p = dir.join(name);
        if name == "CLAUDE.md" && !p.exists() {
            continue;
        }
        let old = fs::read_to_string(&p).unwrap_or_default();
        let how = write_if_changed(&p, &with_block(&old))?;
        report.push(format!("{how} {name}"));
    }
    let skill = dir.join(".claude/skills/dibs-integrate/SKILL.md");
    let how = write_if_changed(&skill, SKILL)?;
    report.push(format!("{how} .claude/skills/dibs-integrate/SKILL.md"));
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn block_is_added_once_and_replaced_in_place() {
        let first = with_block("# Project\n\nNotes.\n");
        assert!(first.starts_with("# Project"));
        assert_eq!(first.matches(BEGIN).count(), 1);
        let twice = with_block(&first);
        assert_eq!(first, twice);
        let edited = first.replace("Never remove", "STALE");
        assert!(with_block(&edited).contains("Never remove"));
        assert!(!with_block(&edited).contains("STALE"));
    }

    #[test]
    fn text_after_the_block_survives() {
        let t = format!("{BEGIN}\nold\n{END}\n## After\n");
        let out = with_block(&t);
        assert!(out.ends_with("## After\n"));
        assert!(!out.contains("\nold\n"));
    }
}
