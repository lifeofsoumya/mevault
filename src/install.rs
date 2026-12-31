//! Register mevault with local agents. Every config file is backed up first,
//! only mevault's own entries are touched, and a file that cannot be parsed is
//! left alone.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{json, Map, Value};

use crate::db::{private_dir, Vault};
use crate::{s, R};

pub const AGENTS: &[&str] = &[
    "claude-code",
    "claude-desktop",
    "codex",
    "muse",
    "opencode",
    "cursor",
];

pub const HOOK_AGENTS: &[&str] = &["claude-code", "codex"];

fn home() -> R<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or("HOME is not set".into())
}

/// Copy this binary somewhere stable, so `cargo clean` cannot break the agents.
pub fn place_binary(v: &Vault) -> R<PathBuf> {
    let me = std::env::current_exe()
        .and_then(|p| p.canonicalize())
        .map_err(s)?;
    let dir = v.home.join("bin");
    private_dir(&v.home)?;
    private_dir(&dir)?;
    let target = dir.join("mevault");
    if target.canonicalize().ok().as_ref() != Some(&me) {
        let tmp = dir.join("mevault.new");
        fs::copy(&me, &tmp).map_err(s)?;
        fs::rename(&tmp, &target).map_err(s)?;
    }
    Ok(target)
}

/// Put `mevault` on the PATH as a link in ~/.local/bin. Anything there that is
/// not our own link is left alone.
pub fn link_binary(target: &Path) -> R<PathBuf> {
    let dir = home()?.join(".local/bin");
    let link = dir.join("mevault");
    match fs::symlink_metadata(&link) {
        Ok(_) if fs::read_link(&link).ok().as_deref() == Some(target) => return Ok(link),
        Ok(_) => {
            return Err(format!(
                "{} already exists and is not this mevault, so it was left alone.",
                link.display()
            ))
        }
        Err(_) => {}
    }
    fs::create_dir_all(&dir).map_err(s)?;
    std::os::unix::fs::symlink(target, &link).map_err(s)?;
    Ok(link)
}

/// Remove the placed binary and our own link to it.
pub fn remove_binary(v: &Vault) -> R<()> {
    let target = v.home.join("bin/mevault");
    let link = home()?.join(".local/bin/mevault");
    if fs::read_link(&link).is_ok_and(|t| t == target) {
        fs::remove_file(&link).map_err(s)?;
    }
    if target.exists() {
        fs::remove_file(&target).map_err(s)?;
    }
    let _ = fs::remove_dir(v.home.join("bin"));
    Ok(())
}

/// Whether an agent seems to be on this Mac, judged by its settings folder.
pub fn present(which: &str) -> bool {
    let dir = match which {
        "claude-code" => ".claude",
        "claude-desktop" => "Library/Application Support/Claude",
        "codex" => ".codex",
        "cursor" => ".cursor",
        "muse" => ".config/muse",
        "opencode" => ".config/opencode",
        _ => return false,
    };
    home().is_ok_and(|h| h.join(dir).is_dir())
}

fn read_json(p: &Path) -> R<Value> {
    match fs::read_to_string(p) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(json!({})),
        Err(e) => Err(format!("{}: {e}", p.display())),
        Ok(t) if t.trim().is_empty() => Ok(json!({})),
        Ok(t) => match serde_json::from_str::<Value>(&t) {
            Ok(v @ Value::Object(_)) => Ok(v),
            _ => Err(format!(
                "{} is not plain JSON, so it was left alone. Edit the mevault entry by hand.",
                p.display()
            )),
        },
    }
}

/// Back up, then replace in one step, keeping the file's permissions.
fn write_json(p: &Path, v: &Value) -> R<()> {
    let p = &fs::canonicalize(p).unwrap_or(p.to_path_buf());
    if let Some(d) = p.parent() {
        fs::create_dir_all(d).map_err(s)?;
    }
    let side = |ext: &str| PathBuf::from(format!("{}.{ext}", p.display()));
    if p.exists() {
        let stamp = jiff::ZonedDateTime::now().strftime("%Y%m%d%H%M%S%3f");
        fs::copy(p, side(&format!("mevault-{stamp}.bak"))).map_err(s)?;
    }
    let tmp = side("mevault.tmp");
    fs::write(&tmp, serde_json::to_string_pretty(v).map_err(s)? + "\n").map_err(s)?;
    if let Ok(m) = fs::metadata(p) {
        fs::set_permissions(&tmp, m.permissions()).map_err(s)?;
    }
    fs::rename(&tmp, p).map_err(s)
}

fn slot<'a>(v: &'a mut Value, key: &str) -> R<&'a mut Map<String, Value>> {
    v.as_object_mut()
        .ok_or("config is not an object")?
        .entry(key)
        .or_insert(json!({}))
        .as_object_mut()
        .ok_or(format!(
            "'{key}' in the config is not an object, so it was left alone."
        ))
}

/// Set one entry under `section`. Returns false if it was already right.
fn put(path: &Path, section: &str, entry: &Value, defaults: &[(&str, Value)]) -> R<bool> {
    let mut v = read_json(path)?;
    for (k, d) in defaults {
        v.as_object_mut()
            .ok_or("config is not an object")?
            .entry(*k)
            .or_insert(d.clone());
    }
    let m = slot(&mut v, section)?;
    if m.get("mevault") == Some(entry) {
        return Ok(false);
    }
    m.insert("mevault".into(), entry.clone());
    write_json(path, &v)?;
    Ok(true)
}

/// Remove our entry under `section`. Returns false if there was none.
fn take(path: &Path, section: &str) -> R<bool> {
    let mut v = read_json(path)?;
    let Some(m) = v.get_mut(section).and_then(Value::as_object_mut) else {
        return Ok(false);
    };
    if m.shift_remove("mevault").is_none() {
        return Ok(false);
    }
    write_json(path, &v)?;
    Ok(true)
}

fn run(cmd: &str, args: &[&str]) -> R<()> {
    let o = Command::new(cmd)
        .args(args)
        .output()
        .map_err(|e| format!("could not run {cmd}: {e}"))?;
    if o.status.success() {
        Ok(())
    } else {
        Err(format!(
            "{cmd}: {}",
            String::from_utf8_lossy(&o.stderr).trim()
        ))
    }
}

fn cli(name: &str) -> String {
    home()
        .map(|h| h.join(".local/bin").join(name))
        .ok()
        .filter(|p| p.exists())
        .map_or(name.to_string(), |p| p.display().to_string())
}

pub fn agent(v: &Vault, which: &str) -> R<String> {
    let h = home()?;
    let bin = place_binary(v)?;
    let b = bin.to_str().ok_or("path is not valid text")?;
    let entry = json!({ "command": b, "args": ["serve", "--client", which] });
    let said = |changed: bool, p: &Path| {
        format!(
            "{which}: {} ({})",
            if changed {
                "connected"
            } else {
                "already connected"
            },
            p.display()
        )
    };
    match which {
        "claude-code" => {
            // Its own CLI, because a running Claude Code rewrites ~/.claude.json.
            let c = cli("claude");
            let _ = run(&c, &["mcp", "remove", "--scope", "user", "mevault"]);
            run(
                &c,
                &[
                    "mcp", "add", "--scope", "user", "mevault", "--", b, "serve", "--client", which,
                ],
            )?;
            Ok("claude-code: connected".into())
        }
        "codex" => {
            let c = cli("codex");
            run(
                &c,
                &["mcp", "add", "mevault", "--", b, "serve", "--client", which],
            )?;
            Ok("codex: connected".into())
        }
        "claude-desktop" => {
            let p = h.join("Library/Application Support/Claude/claude_desktop_config.json");
            Ok(said(put(&p, "mcpServers", &entry, &[])?, &p))
        }
        "cursor" => {
            let p = h.join(".cursor/mcp.json");
            Ok(said(put(&p, "mcpServers", &entry, &[])?, &p))
        }
        "muse" => {
            let p = h.join(".config/muse/settings.json");
            Ok(said(
                put(&p, "mcpServers", &entry, &[("schema_version", json!(1))])?,
                &p,
            ))
        }
        "opencode" => {
            let dir = h.join(".config/opencode");
            let p = ["opencode.jsonc", "opencode.json"]
                .iter()
                .map(|f| dir.join(f))
                .find(|p| p.exists())
                .unwrap_or(dir.join("opencode.json"));
            let e = json!({ "type": "local", "command": [b, "serve", "--client", which], "enabled": true });
            Ok(said(put(&p, "mcp", &e, &[])?, &p))
        }
        other => Err(format!(
            "Unknown agent '{other}'. Choose from: {}.",
            AGENTS.join(", ")
        )),
    }
}

/// Undo `agent` and `hooks` for one agent. The vault itself is not touched.
pub fn remove(which: &str) -> R<String> {
    let h = home()?;
    let mut gone = match which {
        "claude-code" | "codex" => {
            let c = cli(if which == "codex" { "codex" } else { "claude" });
            if run(&c, &["mcp", "get", "mevault"]).is_err() {
                false
            } else if which == "codex" {
                run(&c, &["mcp", "remove", "mevault"])?;
                true
            } else {
                run(&c, &["mcp", "remove", "--scope", "user", "mevault"])?;
                true
            }
        }
        "claude-desktop" => take(
            &h.join("Library/Application Support/Claude/claude_desktop_config.json"),
            "mcpServers",
        )?,
        "cursor" => take(&h.join(".cursor/mcp.json"), "mcpServers")?,
        "muse" => take(&h.join(".config/muse/settings.json"), "mcpServers")?,
        "opencode" => {
            let dir = h.join(".config/opencode");
            let mut any = false;
            for f in ["opencode.jsonc", "opencode.json"] {
                any |= take(&dir.join(f), "mcp")?;
            }
            any
        }
        other => {
            return Err(format!(
                "Unknown agent '{other}'. Choose from: {}.",
                AGENTS.join(", ")
            ))
        }
    };
    if HOOK_AGENTS.contains(&which) {
        gone |= take_hooks(&hook_file(&h, which)?)?;
    }
    Ok(format!(
        "{which}: {}",
        if gone {
            "disconnected"
        } else {
            "was not connected"
        }
    ))
}

fn hook_file(home: &Path, which: &str) -> R<PathBuf> {
    match which {
        "claude-code" => Ok(home.join(".claude/settings.json")),
        "codex" => Ok(home.join(".codex/hooks.json")),
        other => Err(format!(
            "Hooks are supported for claude-code and codex, not '{other}'."
        )),
    }
}

/// Whether a hook group is one that mevault added.
fn our_hook(g: &Value) -> bool {
    g["hooks"].as_array().is_some_and(|hs| {
        hs.iter().any(|x| {
            x["command"]
                .as_str()
                .is_some_and(|c| c.contains("/mevault' hook "))
        })
    })
}

fn take_hooks(path: &Path) -> R<bool> {
    let before = read_json(path)?;
    let mut v = before.clone();
    if let Some(all) = v.get_mut("hooks").and_then(Value::as_object_mut) {
        for list in all.values_mut().filter_map(Value::as_array_mut) {
            list.retain(|g| !our_hook(g));
        }
        all.retain(|k, l| before["hooks"][k] == *l || l.as_array().is_none_or(|l| !l.is_empty()));
    }
    if v == before {
        return Ok(false);
    }
    write_json(path, &v)?;
    Ok(true)
}

/// Add the session-start card and the save reminder.
pub fn hooks(v: &Vault, which: &str) -> R<String> {
    let h = home()?;
    let path = hook_file(&h, which)?;
    let bin = place_binary(v)?;
    let changed = put_hooks(&path, bin.to_str().ok_or("path is not valid text")?, which)?;
    Ok(format!(
        "{which} hooks: {} ({})",
        if changed { "added" } else { "already there" },
        path.display()
    ))
}

fn put_hooks(path: &Path, bin: &str, which: &str) -> R<bool> {
    let before = read_json(path)?;
    let mut v = before.clone();
    let all = slot(&mut v, "hooks")?;
    for (event, arg) in [
        ("SessionStart", "session-start"),
        ("UserPromptSubmit", "prompt"),
    ] {
        let cmd = format!("'{bin}' hook {arg} --client {which}");
        let list = all
            .entry(event)
            .or_insert(json!([]))
            .as_array_mut()
            .ok_or(format!(
                "hooks.{event} is not a list, so it was left alone."
            ))?;
        // Replace only an earlier mevault entry.
        list.retain(|g| !our_hook(g));
        list.push(json!({ "hooks": [{ "type": "command", "command": cmd, "timeout": 5 }] }));
    }
    if v == before {
        return Ok(false);
    }
    write_json(path, &v)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn put_keeps_everything_else_and_backs_up() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("c.json");
        fs::write(
            &p,
            r#"{"z":1,"mcpServers":{"other":{"command":"x"}},"a":[2]}"#,
        )
        .unwrap();
        let e = json!({"command":"b"});
        assert!(put(&p, "mcpServers", &e, &[]).unwrap());
        assert!(!put(&p, "mcpServers", &e, &[]).unwrap());
        let v = read_json(&p).unwrap();
        assert_eq!(v["mcpServers"]["other"]["command"], "x");
        assert_eq!(
            v.as_object().unwrap().keys().collect::<Vec<_>>(),
            ["z", "mcpServers", "a"]
        );
        assert_eq!(
            fs::read_dir(d.path()).unwrap().count(),
            2,
            "file plus one backup"
        );
    }

    #[test]
    fn unparseable_config_is_left_alone() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("c.json");
        fs::write(&p, "{ // comment\n}").unwrap();
        assert!(put(&p, "mcp", &json!({}), &[]).is_err());
        assert_eq!(fs::read_to_string(&p).unwrap(), "{ // comment\n}");
    }

    #[test]
    fn take_removes_only_our_entry() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("c.json");
        assert!(!take(&p, "mcpServers").unwrap());
        assert!(!p.exists(), "a missing file is not created");
        fs::write(&p, r#"{"a":1,"mcpServers":{"x":{},"mevault":{},"y":{}}}"#).unwrap();
        assert!(take(&p, "mcpServers").unwrap());
        assert!(!take(&p, "mcpServers").unwrap());
        assert_eq!(
            read_json(&p).unwrap().to_string(),
            r#"{"a":1,"mcpServers":{"x":{},"y":{}}}"#
        );
    }

    #[test]
    fn hooks_come_out_as_they_went_in() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("s.json");
        let mine = json!({"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"mine"}]}],"Stop":[]}});
        fs::write(&p, mine.to_string()).unwrap();
        assert!(put_hooks(&p, "/x y/mevault", "codex").unwrap());
        assert!(take_hooks(&p).unwrap());
        assert_eq!(read_json(&p).unwrap(), mine);
        assert!(!take_hooks(&p).unwrap());
    }

    #[test]
    fn hooks_are_added_once_beside_others() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("s.json");
        fs::write(
            &p,
            r#"{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"mine"}]}]}}"#,
        )
        .unwrap();
        assert!(put_hooks(&p, "/x y/mevault", "codex").unwrap());
        assert!(!put_hooks(&p, "/x y/mevault", "codex").unwrap());
        let v = read_json(&p).unwrap();
        assert_eq!(v["hooks"]["SessionStart"].as_array().unwrap().len(), 2);
        assert_eq!(v["hooks"]["SessionStart"][0]["hooks"][0]["command"], "mine");
    }
}
