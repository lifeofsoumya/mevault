//! mevault: the server agents start, and the owner's command line.

use std::io::{self, IsTerminal, Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use mevault::db::Vault;
use mevault::store::{self, Ctx};
use mevault::{hooks, install, keys, mcp, query, R};
use serde_json::{json, Value};

const USAGE: &str = "\
mevault: a private, local memory about you, shared with your AI agents

Setup
  mevault place-binary                install this program and put it on your PATH
  mevault init                        create the encrypted vault
  mevault install <agent>... | all    connect agents: claude-code claude-desktop codex muse opencode cursor
  mevault install-hooks <agent>...    auto-save reminders: claude-code codex, or all
  mevault recovery-key                show your recovery code (write it down, keep it offline)

Look
  mevault status                      counts, backups, health
  mevault search <words>              find records (--private to include private ones)
  mevault query '<json>'              same options as the query tool
  mevault describe [type]             types, or one type's fields
  mevault show <id>                   one record, with its links
  mevault audit [n]                   which agent touched what

Control
  mevault inbox                       facts agents inferred, waiting for you
  mevault approve <id>... | all       accept them
  mevault reject <id>...              drop them
  mevault undo <id>                   reverse the latest change to a record
  mevault private|normal <id>         change how private a record is
  mevault allow|deny <agent>          let an agent read private records, or stop it
  mevault purge <id>                  erase a record and its history for good

Safety
  mevault backup                      make an encrypted backup now
  mevault restore <file>              load a backup (saves the current vault first)
  mevault recover                     set the key from a recovery code
  mevault export <file>               write everything as plain JSON (not encrypted!)

Remove
  mevault uninstall <agent>... | all  disconnect agents and hooks; keeps your vault
  mevault destroy                     erase the vault, backups and key for good";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("mevault: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Owner-only commands need a real terminal. This stops an agent from running
/// them by accident through its shell; it is not a wall against a hostile one.
fn need_terminal(what: &str) -> R<()> {
    if io::stdin().is_terminal() && io::stdout().is_terminal() {
        Ok(())
    } else {
        Err(format!(
            "'{what}' is for you, so it only runs in your own terminal window."
        ))
    }
}

fn ask(prompt: &str) -> R<String> {
    print!("{prompt}");
    io::stdout().flush().map_err(|e| e.to_string())?;
    let mut t = String::new();
    io::stdin().read_line(&mut t).map_err(|e| e.to_string())?;
    Ok(t.trim().to_string())
}

fn flag(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

fn id_arg(args: &[String]) -> R<i64> {
    args.get(1)
        .and_then(|a| a.parse().ok())
        .ok_or("Give a record id.".into())
}

fn show(v: &Value) {
    println!("{}", serde_json::to_string_pretty(v).unwrap_or_default());
}

fn run(args: &[String]) -> R<()> {
    let v = Vault::locate()?;
    let cmd = args.first().map_or("help", String::as_str);
    let s = |e: std::io::Error| e.to_string();
    match cmd {
        "serve" => {
            let client = flag(args, "--client").unwrap_or("unknown".into());
            mcp::Server::new(v, &client)
                .serve(io::stdin().lock(), io::stdout().lock())
                .map_err(s)
        }
        "hook" => {
            let mut text = String::new();
            let _ = io::stdin().take(1 << 20).read_to_string(&mut text);
            let client = flag(args, "--client").unwrap_or("unknown".into());
            if let Some(out) = hooks::run(args.get(1).map_or("", String::as_str), &client, &text) {
                println!("{out}");
            }
            Ok(())
        }
        "init" => {
            let made = v.init()?;
            println!(
                "{} at {}",
                if made {
                    "Created your vault"
                } else {
                    "Your vault already exists"
                },
                v.home.display()
            );
            if made {
                println!("Next, in your own terminal, run: mevault recovery-key");
            }
            Ok(())
        }
        "place-binary" => {
            let target = install::place_binary(&v)?;
            println!("Installed {}", target.display());
            let link = install::link_binary(&target)?;
            println!("Linked {}", link.display());
            let path = std::env::var_os("PATH").unwrap_or_default();
            if !std::env::split_paths(&path).any(|p| Some(p.as_path()) == link.parent()) {
                println!("That folder is not on your PATH. Add this line to ~/.zshrc, then open a new terminal:\n  export PATH=\"$HOME/.local/bin:$PATH\"");
            }
            Ok(())
        }
        "install" | "install-hooks" | "uninstall" => {
            if cmd != "uninstall" {
                v.open()?;
            }
            let known = if cmd == "install-hooks" {
                install::HOOK_AGENTS
            } else {
                install::AGENTS
            };
            let mut list: Vec<&str> = args[1..].iter().map(String::as_str).collect();
            if list == ["all"] {
                list = known
                    .iter()
                    .copied()
                    .filter(|a| install::present(a))
                    .collect();
                if list.is_empty() {
                    println!("None of these agents were found: {}.", known.join(", "));
                    return Ok(());
                }
            }
            if list.is_empty() {
                return Err(format!("Name an agent, or all: {}.", known.join(", ")));
            }
            let mut failed = false;
            for a in list {
                let r = match cmd {
                    "install" => install::agent(&v, a),
                    "install-hooks" => install::hooks(&v, a),
                    _ => install::remove(a),
                };
                match r {
                    Ok(t) => println!("{t}"),
                    Err(e) => {
                        failed = true;
                        eprintln!("{a}: {e}");
                    }
                }
            }
            if failed {
                return Err("some agents were not changed (see above)".into());
            }
            if cmd == "uninstall" {
                println!("Your vault, backups and key were kept. To erase those too, run: mevault destroy");
            }
            Ok(())
        }
        "destroy" => {
            need_terminal(cmd)?;
            println!("This erases the vault, all its backups and its key in {}.\nIt cannot be undone. Run `mevault uninstall all` first if agents are still connected.", v.home.display());
            if ask("Type erase to continue: ")? != "erase" {
                return Err("nothing was changed".into());
            }
            let key_removed = v.destroy()?;
            install::remove_binary(&v)?;
            println!("Erased.");
            if !key_removed {
                println!("The Keychain key was kept, because it did not open this vault. You can delete the 'mevault' item in Keychain Access.");
            }
            Ok(())
        }
        "recovery-key" => {
            need_terminal(cmd)?;
            println!("Anyone with this code and your vault file can read everything.\nWrite it down and keep it offline.\n\n{}\n", *keys::to_recovery_code(&v.key()?));
            Ok(())
        }
        "recover" => {
            need_terminal(cmd)?;
            let k = keys::from_recovery_code(&ask("Recovery code: ")?)?;
            if v.db_path().exists() {
                v.open_with(&k, false)
                    .map_err(|_| "That code does not open this vault, so nothing was changed.")?;
            } else if keys::load(&v.home)?.is_some()
                && ask("A key already exists. Replace it? Type yes: ")? != "yes"
            {
                return Err("nothing was changed".into());
            }
            keys::save(&v.home, &k)?;
            println!(
                "Key saved. {}",
                if v.db_path().exists() {
                    "Your vault opens."
                } else {
                    "Now run: mevault restore <backup file>"
                }
            );
            Ok(())
        }
        "backup" => {
            println!("{}", v.backup(&v.key()?)?.display());
            Ok(())
        }
        "restore" => {
            need_terminal(cmd)?;
            let f = PathBuf::from(args.get(1).ok_or("Give a backup file.")?);
            if let Some(old) = v.restore(&f, &v.key()?)? {
                println!("The vault as it was is saved at {}", old.display());
            }
            println!("Restored.");
            Ok(())
        }
        "status" => {
            let c = v.open()?;
            let n = |sql: &str| c.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap_or(0);
            let backups = v.backups()?;
            show(&json!({
                "version": env!("CARGO_PKG_VERSION"), "folder": v.home, "cipher":
                c.query_row("PRAGMA cipher_version", [], |r| r.get::<_, String>(0)).unwrap_or_default(),
                "records": n("SELECT count(*) FROM records WHERE status='active'"),
                "private": n("SELECT count(*) FROM records WHERE status='active' AND sensitivity='private'"),
                "inbox": n("SELECT count(*) FROM records WHERE status='pending'"),
                "forgotten": n("SELECT count(*) FROM records WHERE status='deleted'"),
                "types": n("SELECT count(*) FROM types"), "backups": backups.len(),
                "latest_backup": backups.last(),
                "healthy": c.query_row("PRAGMA quick_check", [], |r| r.get::<_, String>(0)).is_ok_and(|t| t == "ok"),
                "size_kb": std::fs::metadata(v.db_path()).map(|m| m.len() / 1024).unwrap_or(0),
            }));
            Ok(())
        }
        "search" | "query" | "describe" => {
            let c = v.open()?;
            let private = args.iter().any(|a| a == "--private");
            let words: Vec<&str> = args[1..]
                .iter()
                .map(String::as_str)
                .filter(|a| *a != "--private")
                .collect();
            let mut q = match cmd {
                "search" => json!({ "query": words.join(" ") }),
                "query" => serde_json::from_str(&words.join(" "))
                    .map_err(|e| format!("that is not valid JSON: {e}"))?,
                _ => json!({ "type": words.first() }),
            };
            // Without a terminal, this is an agent's shell: normal records only.
            if private || q["include_private"] == true {
                need_terminal("--private")?;
                q["include_private"] = json!(true);
            }
            let ctx = if io::stdout().is_terminal() {
                Ctx::owner()
            } else {
                Ctx::agent("shell")
            };
            show(&match cmd {
                "search" => query::search(&c, &ctx, &q)?,
                "query" => query::query(&c, &ctx, &q)?,
                _ => query::describe(&c, &ctx, &q)?,
            });
            Ok(())
        }
        "show" => {
            need_terminal(cmd)?;
            let c = v.open()?;
            show(&query::query(
                &c,
                &Ctx::owner(),
                &json!({ "ids": [id_arg(args)?], "with_links": true, "include_private": true }),
            )?);
            Ok(())
        }
        "audit" => {
            need_terminal(cmd)?;
            let c = v.open()?;
            let n: i64 = args.get(1).and_then(|a| a.parse().ok()).unwrap_or(30);
            let mut st = c
                .prepare("SELECT at, client, action, ids FROM audit ORDER BY id DESC LIMIT ?1")
                .map_err(|e| e.to_string())?;
            let rows = st
                .query_map([n], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                    ))
                })
                .map_err(|e| e.to_string())?;
            for (at, who, what, ids) in rows.flatten() {
                println!("{at}  {who:<15} {what:<12} {ids}");
            }
            Ok(())
        }
        "inbox" => {
            need_terminal(cmd)?;
            let list = store::inbox(&v.open()?)?;
            if list.is_empty() {
                println!("Your inbox is empty.");
            }
            for r in list {
                let what = if r["changes"].is_null() {
                    "new".into()
                } else {
                    format!("change to {}", r["changes"])
                };
                println!(
                    "[{}] {} {}: {} ({} by {})\n     {}",
                    r["id"], what, r["type"], r["title"], r["source"], r["client"], r["data"]
                );
            }
            Ok(())
        }
        "approve" | "reject" => {
            need_terminal(cmd)?;
            let mut c = v.open()?;
            let ids: Vec<i64> = if args.get(1).is_some_and(|a| a == "all") && cmd == "approve" {
                store::inbox(&c)?
                    .iter()
                    .filter_map(|r| r["id"].as_i64())
                    .collect()
            } else {
                args[1..]
                    .iter()
                    .map(|a| a.parse().map_err(|_| format!("'{a}' is not an id")))
                    .collect::<R<_>>()?
            };
            for id in ids {
                let r = if cmd == "approve" {
                    store::approve(&mut c, id)
                } else {
                    store::reject(&mut c, id)
                };
                match r {
                    Ok(v) => println!("{v}"),
                    Err(e) => eprintln!("{id}: {e}"),
                }
            }
            Ok(())
        }
        "undo" => {
            need_terminal(cmd)?;
            println!(
                "{}",
                store::undo(&mut v.open()?, &Ctx::owner(), id_arg(args)?)?
            );
            Ok(())
        }
        "private" | "normal" => {
            need_terminal(cmd)?;
            println!(
                "{}",
                store::set_sensitivity(&mut v.open()?, id_arg(args)?, cmd)?
            );
            Ok(())
        }
        "allow" | "deny" => {
            need_terminal(cmd)?;
            let who = args.get(1).ok_or("Name an agent.")?;
            store::allow_private(&v.open()?, who, cmd == "allow")?;
            println!(
                "{who} {} read private records.",
                if cmd == "allow" {
                    "can now"
                } else {
                    "can no longer"
                }
            );
            Ok(())
        }
        "purge" => {
            need_terminal(cmd)?;
            let id = id_arg(args)?;
            if ask(&format!("Erase record {id} and its history for good? Older backups still hold it. Type yes: "))? != "yes" {
                return Err("nothing was changed".into());
            }
            println!("{}", store::purge(&mut v.open()?, id)?);
            Ok(())
        }
        "export" => {
            need_terminal(cmd)?;
            let path = PathBuf::from(args.get(1).ok_or("Give a file to write.")?);
            if path.exists() {
                return Err("That file already exists.".into());
            }
            if ask("The export is NOT encrypted. Type yes to continue: ")? != "yes" {
                return Err("nothing was written".into());
            }
            let c = v.open()?;
            let mut all = vec![];
            let mut offset = 0;
            loop {
                let page = query::query(
                    &c,
                    &Ctx::owner(),
                    &json!({ "include_private": true, "limit": 50, "offset": offset, "sort": "@id", "with_links": true }),
                )?;
                all.extend(page["records"].as_array().cloned().unwrap_or_default());
                match page["next_offset"].as_i64() {
                    Some(n) => offset = n,
                    None => break,
                }
            }
            std::fs::write(&path, "").map_err(s)?;
            mevault::db::private_file(&path)?;
            std::fs::write(
                &path,
                serde_json::to_string_pretty(&all).map_err(|e| e.to_string())?,
            )
            .map_err(s)?;
            println!("Wrote {} records.", all.len());
            Ok(())
        }
        "help" | "-h" | "--help" => {
            println!("{USAGE}");
            Ok(())
        }
        "-V" | "--version" => {
            println!("mevault {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        other => Err(format!("unknown command '{other}'\n\n{USAGE}")),
    }
}
