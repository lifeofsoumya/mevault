use mevault::db::Vault;
use mevault::mcp::call;
use mevault::store::{self, Ctx};
use mevault::{keys, query};
use rusqlite::Connection;
use serde_json::{json, Value};

struct T {
    dir: tempfile::TempDir,
    key: keys::Key,
    c: Connection,
}

fn vault(dir: &std::path::Path) -> Vault {
    Vault {
        home: dir.join("v"),
    }
}

fn setup() -> T {
    let dir = tempfile::tempdir().unwrap();
    let key = keys::generate().unwrap();
    std::fs::create_dir_all(dir.path().join("v")).unwrap();
    let c = vault(dir.path()).open_with(&key, true).unwrap();
    T { dir, key, c }
}

fn a() -> Ctx {
    Ctx::agent("codex")
}

impl T {
    fn ok(&mut self, tool: &str, args: Value) -> Value {
        call(&mut self.c, &a(), tool, &args).unwrap_or_else(|e| panic!("{tool} {args}: {e}"))
    }
    fn err(&mut self, tool: &str, args: Value) -> String {
        call(&mut self.c, &a(), tool, &args).expect_err("should fail")
    }
    fn save(&mut self, kind: &str, data: Value) -> i64 {
        self.ok(
            "remember",
            json!({"type": kind, "data": data, "source": "stated"}),
        )["id"]
            .as_i64()
            .unwrap()
    }
    fn titles(&mut self, args: Value) -> Vec<String> {
        let mut v: Vec<String> = self.ok("query", args)["records"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["title"].as_str().unwrap().into())
            .collect();
        v.sort();
        v
    }
}

#[test]
fn same_key_merges_and_aliases_resolve() {
    let mut t = setup();
    let id = t.save(
        "job_application",
        json!({"company":"Acme","role":"Engineer","status":"applied"}),
    );
    let r = t.ok("remember", json!({"type":"job","source":"stated","data":{"Employer":" ACME ","position":"engineer","status":"Interview","salary_max":"24,00,000"}}));
    assert_eq!(r["id"], id);
    assert_eq!(r["result"], "updated");
    let q = t.ok("query", json!({"type":"job_application"}));
    assert_eq!(q["total"], 1);
    assert_eq!(q["records"][0]["data"]["status"], "interview");
    assert_eq!(q["records"][0]["data"]["salary_max"], 2400000);
}

#[test]
fn partial_key_offers_matches_instead_of_duplicating() {
    let mut t = setup();
    let id = t.save(
        "job_application",
        json!({"company":"Acme","role":"Engineer"}),
    );
    let r = t.ok("remember", json!({"type":"job_application","source":"stated","data":{"company":"acme","status":"interview"}}));
    assert_eq!(r["saved"], false);
    assert_eq!(r["possible_matches"][0]["id"], id);
    let u = t.ok(
        "update",
        json!({"id":id,"source":"stated","data":{"status":"interview"}}),
    );
    assert_eq!(u["changed"], json!(["status"]));
    assert_eq!(t.ok("query", json!({"type":"job_application"}))["total"], 1);
}

#[test]
fn exact_repeat_is_not_stored_twice() {
    let mut t = setup();
    let id = t.save("note", json!({"text":"The spare key is with Riya"}));
    assert_eq!(
        t.save("note", json!({"text":"The spare key is with Riya"})),
        id
    );
}

#[test]
fn new_types_appear_but_typos_do_not() {
    let mut t = setup();
    t.save("workout_log", json!({"exercise":"squat","kg":80}));
    let e = t.err(
        "remember",
        json!({"type":"prefrence","source":"stated","data":{"topic":"x"}}),
    );
    assert!(e.contains("preference"), "{e}");
    t.ok("define_type", json!({"name":"workout_log","fields":{"kg":"number","mood":{"type":"enum","values":["good","bad"]}}}));
    assert!(t
        .err(
            "remember",
            json!({"type":"workout_log","source":"stated","data":{"mood":"odd"}})
        )
        .contains("good, bad"));
    let d = t.ok("describe", json!({"type":"workout_log"}));
    assert!(d["fields_in_use"].to_string().contains("exercise"));
}

#[test]
fn declared_fields_are_checked() {
    let mut t = setup();
    assert!(t.err("remember", json!({"type":"job_application","source":"stated","data":{"company":"A","role":"B","applied_on":"last week"}})).contains("date"));
    assert!(t.err("remember", json!({"type":"job_application","source":"stated","data":{"company":"A","role":"B","employer":"C"}})).contains("company"));
}

#[test]
fn query_operators() {
    let mut t = setup();
    for (c, st, d, pay, skills) in [
        ("Acme", "applied", "2026-10-03", 10, vec!["rust", "sql"]),
        ("Beta", "interview", "2026-11-15", 20, vec!["go"]),
        ("Cyan", "rejected", "2026-11-30", 30, vec!["rust"]),
        ("Dune_x", "applied", "2026-12-01", 40, vec![]),
    ] {
        t.ok("remember", json!({"type":"job_application","source":"stated","title":c,"tags":["Remote OK"],
            "data":{"company":c,"role":"Dev","status":st,"applied_on":d,"salary_min":pay,"skills":skills,"meta":{"round":pay}}}));
    }
    let k = "job_application";
    let mut w = |w: Value| t.titles(json!({"type":k,"where":w}));
    assert_eq!(w(json!({"status":"applied"})), ["Acme", "Dune_x"]);
    assert_eq!(
        w(json!({"status":["applied","rejected"]})),
        ["Acme", "Cyan", "Dune_x"]
    );
    assert_eq!(
        w(json!([{"field":"status","op":"ne","value":"applied"}])),
        ["Beta", "Cyan"]
    );
    assert_eq!(
        w(
            json!([{"field":"salary_min","op":"gte","value":20},{"field":"salary_min","op":"lt","value":"40"}])
        ),
        ["Beta", "Cyan"]
    );
    assert_eq!(
        w(json!([{"field":"applied_on","op":"lte","value":"2026-11"}])),
        ["Acme", "Beta", "Cyan"]
    );
    assert_eq!(
        w(json!([{"field":"applied_on","op":"gt","value":"2026-10"}])),
        ["Beta", "Cyan", "Dune_x"]
    );
    assert_eq!(
        w(json!([{"field":"date_applied","op":"prefix","value":"2026-11"}])),
        ["Beta", "Cyan"]
    );
    assert_eq!(w(json!({"skills":"Rust"})), ["Acme", "Cyan"]);
    assert_eq!(w(json!([{"field":"skills","op":"missing"}])), ["Dune_x"]);
    assert_eq!(w(json!({"meta.round":30})), ["Cyan"]);
    assert_eq!(
        w(json!([{"field":"company","op":"contains","value":"e_x"}])),
        ["Dune_x"]
    );
    assert_eq!(
        w(json!([{"field":"company","op":"contains","value":"%"}])),
        Vec::<String>::new()
    );
    assert_eq!(w(json!({"@tag":"remote ok"})).len(), 4);
    assert_eq!(
        w(json!([{"field":"@occurred_at","op":"gte","value":"2026-12"}])),
        ["Dune_x"]
    );

    let g = t.ok("query", json!({"type":k,"group_by":"status"}));
    assert_eq!(g["groups"][0], json!({"group":"applied","count":2}));
    let g = t.ok("query", json!({"type":k,"group_by":"applied_on","bucket":"month","agg":{"op":"sum","field":"salary_min"}}));
    assert_eq!(
        g["groups"][1],
        json!({"group":"2026-11","sum":50,"count":2})
    );
    let g = t.ok(
        "query",
        json!({"type":k,"agg":{"op":"avg","field":"salary_min"}}),
    );
    assert_eq!(g["groups"][0]["avg"], 25);
    let g = t.ok("query", json!({"type":k,"group_by":"skills"}));
    assert_eq!(g["groups"][0]["group"], "rust");

    let s = t.ok("query", json!({"type":k,"sort":"salary_min","desc":true,"limit":2,"fields":["company","meta.round"]}));
    assert_eq!(
        s["records"][0]["data"],
        json!({"company":"Dune_x","meta.round":40})
    );
    assert_eq!(s["next_offset"], 2);
    assert_eq!(t.ok("query", json!({"type":k,"limit":0}))["total"], 4);
}

#[test]
fn search_handles_stems_phrasings_and_odd_input() {
    let mut t = setup();
    t.save(
        "preference",
        json!({"topic":"editor theme","value":"dark mode"}),
    );
    t.save(
        "like",
        json!({"item":"Trekking in Himachal","category":"travel"}),
    );
    let r = t.ok("search", json!({"query":["what hobbies","treks"]}));
    assert_eq!(r["records"][0]["title"], "Trekking in Himachal");
    assert_eq!(
        t.ok(
            "search",
            json!({"query":"which theme do I like in my editor"})
        )["records"][0]["title"],
        "editor theme"
    );
    for odd in [
        "\" OR 1=1 --",
        "a* NEAR(b)",
        "title:x AND",
        "';drop table records",
    ] {
        let _ = call(&mut t.c, &a(), "search", &json!({"query": odd}));
    }
    assert_eq!(t.ok("query", json!({}))["total"], 2);
}

#[test]
fn sql_cannot_be_injected_through_names() {
    let mut t = setup();
    t.save("note", json!({"text":"x"}));
    for f in [
        "x' OR '1'='1",
        "@id; drop table records",
        "a) UNION SELECT 1 --",
    ] {
        let _ = call(&mut t.c, &a(), "query", &json!({"where":{f:"1"}}));
        let _ = call(&mut t.c, &a(), "query", &json!({"sort":f}));
        let _ = call(&mut t.c, &a(), "query", &json!({"group_by":f}));
        let _ = call(&mut t.c, &a(), "query", &json!({"fields":[f]}));
    }
    assert_eq!(t.ok("query", json!({}))["total"], 1);
}

#[test]
fn private_records_stay_hidden_everywhere() {
    let mut t = setup();
    let p = t.save("health", json!({"topic":"zzallergy","value":"peanutqq"}));
    let n = t.save("note", json!({"text":"ordinary"}));
    for (tool, args) in [
        ("search", json!({"query":"zzallergy peanutqq"})),
        ("query", json!({})),
        ("query", json!({"ids":[p]})),
        ("query", json!({"where":{"topic":"zzallergy"}})),
        ("query", json!({"group_by":"topic"})),
        ("query", json!({"group_by":"@title"})),
        ("describe", json!({})),
        ("describe", json!({"type":"health"})),
        ("query", json!({"agg":{"op":"max","field":"value"}})),
    ] {
        let out = t.ok(tool, args.clone()).to_string();
        assert!(
            !out.contains("zzallergy") && !out.contains("peanutqq"),
            "{tool} {args}: {out}"
        );
    }
    assert!(t
        .err("query", json!({"include_private":true}))
        .contains("not allowed"));
    for (tool, args) in [
        (
            "update",
            json!({"id":p,"source":"stated","data":{"value":"x"}}),
        ),
        ("forget", json!({"id":p})),
        ("query", json!({"linked_to":p})),
        (
            "update",
            json!({"id":n,"source":"stated","links":[{"to":p}]}),
        ),
    ] {
        let e = t.err(tool, args);
        assert!(e.contains("no record") || e.contains("not found"), "{e}");
    }
    let card = query::profile_card(&t.c, &a(), 1200).unwrap();
    assert!(!card.contains("zzallergy") && !card.contains("health"));

    // Allowed, but still only when asked.
    store::allow_private(&t.c, "codex", true).unwrap();
    assert_eq!(t.ok("query", json!({}))["total"], 1);
    assert_eq!(t.ok("query", json!({"include_private":true}))["total"], 2);
    t.save("health", json!({"topic":"zzallergy","value":"peanutqq"}));
    t.ok("remember", json!({"type":"health","source":"stated","new":true,"data":{"topic":"zzallergy","value":"peanutqq","x":"2"}}));
    let quiet = t.ok("describe", json!({"type":"health"}));
    assert_eq!(quiet["records"], 0);
    assert!(!quiet.to_string().contains("zzallergy"), "{quiet}");
    let asked = t.ok("describe", json!({"type":"health","include_private":true}));
    assert!(asked.to_string().contains("zzallergy"), "{asked}");
    // An agent may hide a record, never unhide one.
    t.ok(
        "update",
        json!({"id":n,"source":"stated","sensitivity":"private"}),
    );
    t.ok(
        "update",
        json!({"id":n,"source":"stated","sensitivity":"normal","data":{"x":"1"}}),
    );
    assert_eq!(t.ok("query", json!({}))["total"], 0);
}

#[test]
fn saving_onto_a_private_key_does_not_reveal_it() {
    let mut t = setup();
    t.save(
        "family",
        json!({"name":"Asha","relation":"sister","birthday":"1999-01-02"}),
    );
    let r = t
        .ok(
            "remember",
            json!({"type":"family","source":"stated","data":{"name":"asha","city":"Pune"}}),
        )
        .to_string();
    assert!(!r.contains("sister") && !r.contains("1999"), "{r}");
    let r = t.ok("remember", json!({"type":"family","source":"stated","data":{"city":"Pune","relation":"sister"},"title":"t"})).to_string();
    assert!(!r.contains("Asha"), "{r}");
}

#[test]
fn inferred_facts_wait_for_approval() {
    let mut t = setup();
    let id = t.save("preference", json!({"topic":"tea","value":"green"}));
    let r = t.ok(
        "remember",
        json!({"type":"preference","source":"observed","data":{"topic":"tea","value":"black"}}),
    );
    assert_eq!(r["result"], "waiting_for_approval");
    let n = t.ok(
        "remember",
        json!({"type":"note","source":"inferred","data":{"text":"may like jazz"}}),
    );
    // A missing source is treated as a guess, not as the user's word.
    let m = t.ok(
        "remember",
        json!({"type":"note","data":{"text":"no source"}}),
    );
    assert_eq!(m["result"], "waiting_for_approval");
    assert_eq!(t.ok("query", json!({}))["total"], 1);
    assert_eq!(t.ok("search", json!({"query":"jazz"}))["count"], 0);
    assert_eq!(store::inbox(&t.c).unwrap().len(), 3);
    store::approve(&mut t.c, r["id"].as_i64().unwrap()).unwrap();
    store::approve(&mut t.c, n["id"].as_i64().unwrap()).unwrap();
    store::reject(&mut t.c, m["id"].as_i64().unwrap()).unwrap();
    assert_eq!(
        t.ok("query", json!({"ids":[id]}))["records"][0]["data"]["value"],
        "black"
    );
    assert_eq!(t.ok("search", json!({"query":"jazz"}))["count"], 1);
    assert!(store::inbox(&t.c).unwrap().is_empty());
}

#[test]
fn forget_undo_and_history() {
    let mut t = setup();
    let id = t.save("like", json!({"item":"Coffee","sentiment":"love"}));
    t.ok(
        "update",
        json!({"id":id,"source":"stated","data":{"sentiment":"hate"},"tags":["drink"]}),
    );
    t.ok("forget", json!({"id":id}));
    assert_eq!(t.ok("search", json!({"query":"coffee"}))["count"], 0);
    let o = Ctx::owner();
    store::undo(&mut t.c, &o, id).unwrap();
    assert_eq!(
        t.ok("search", json!({"query":"coffee drink"}))["records"][0]["data"]["sentiment"],
        "hate"
    );
    store::undo(&mut t.c, &o, id).unwrap();
    let r = t.ok("query", json!({"ids":[id]}));
    assert_eq!(r["records"][0]["data"]["sentiment"], "love");
    assert!(r["records"][0]["tags"].is_null());
    assert_eq!(
        t.ok("query", json!({"where":{"sentiment":"hate"}}))["total"],
        0
    );
    store::undo(&mut t.c, &o, id).unwrap();
    assert_eq!(t.ok("query", json!({}))["total"], 0);
}

#[test]
fn secrets_are_refused_on_every_path() {
    let mut t = setup();
    let id = t.save("note", json!({"text":"ok"}));
    for (tool, args) in [
        (
            "remember",
            json!({"type":"note","source":"stated","title":"my password is hunter22"}),
        ),
        (
            "remember",
            json!({"type":"note","source":"inferred","data":{"card":"4111-1111-1111-1111"}}),
        ),
        (
            "remember",
            json!({"type":"biodata","source":"stated","data":{"topic":"wifi password","value":"abc"}}),
        ),
        (
            "update",
            json!({"id":id,"source":"stated","data":{"api_key":"abc"}}),
        ),
        (
            "update",
            json!({"id":id,"source":"stated","tags":["AKIAIOSFODNN7EXAMPLE"]}),
        ),
    ] {
        let e = t.err(tool, args.clone());
        assert!(e.contains("Not saved"), "{args}: {e}");
        assert!(
            !e.contains("hunter22") && !e.contains("4111"),
            "the message must not repeat it: {e}"
        );
    }
    assert!(store::inbox(&t.c).unwrap().is_empty());
}

#[test]
fn links_connect_types() {
    let mut t = setup();
    let p = t.save("person", json!({"name":"Dev"}));
    let j = t.ok("remember", json!({"type":"job_application","source":"stated","data":{"company":"A","role":"B"},"links":[{"to":p,"rel":"recruiter"}]}))["id"].clone();
    assert_eq!(t.ok("query", json!({"linked_to":p}))["records"][0]["id"], j);
    let r = t.ok("query", json!({"ids":[p],"with_links":true}));
    assert_eq!(r["records"][0]["links"][0]["rel"], "recruiter");
}

#[test]
fn answers_are_capped() {
    let mut t = setup();
    for i in 0..60 {
        t.save(
            "note",
            json!({"text": format!("{i} {}", "filler words ".repeat(200))}),
        );
    }
    let r = t.ok("query", json!({"limit":100000}));
    assert!(r.to_string().len() < 30_000);
    assert_eq!(r["total"], 60);
    assert!(r["next_offset"].as_i64().unwrap() < 50);
    assert!(
        t.ok("search", json!({"query":"filler","limit":999}))["count"]
            .as_i64()
            .unwrap()
            <= 20
    );
}

#[test]
fn nothing_readable_reaches_the_disk() {
    let mut t = setup();
    t.save("note", json!({"text":"xylophonequartz"}));
    vault(t.dir.path()).backup(&t.key).unwrap();
    let mut files = 0;
    let mut stack = vec![t.dir.path().to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
                continue;
            }
            files += 1;
            let b = std::fs::read(&p).unwrap();
            assert!(!b.windows(15).any(|w| w == b"xylophonequartz"), "{p:?}");
            assert!(!b.starts_with(b"SQLite format 3"), "{p:?}");
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                e.metadata().unwrap().permissions().mode() & 0o077,
                0,
                "{p:?} is readable by others"
            );
        }
    }
    assert!(files >= 3);
    let wrong = keys::generate().unwrap();
    assert!(vault(t.dir.path()).open_with(&wrong, false).is_err());
}

#[test]
fn backup_and_live_restore() {
    let mut t = setup();
    t.save("note", json!({"text":"before"}));
    let v = vault(t.dir.path());
    let b = v.backup(&t.key).unwrap();
    t.save("note", json!({"text":"after"}));
    // t.c stays open, like an agent mid-session.
    let saved = v.restore(&b, &t.key).unwrap();
    assert!(saved.is_some());
    assert_eq!(t.titles(json!({})), ["before"]);
    t.save("note", json!({"text":"later"}));
    assert_eq!(t.titles(json!({})), ["before", "later"]);
    let junk = t.dir.path().join("junk.mvbak");
    std::fs::write(&junk, b"not a backup").unwrap();
    assert!(v.restore(&junk, &t.key).is_err());
    assert_eq!(t.titles(json!({})).len(), 2);
    // A new machine: no vault, only the backup and the recovery code.
    let fresh = Vault {
        home: t.dir.path().join("fresh"),
    };
    let key = keys::from_recovery_code(&keys::to_recovery_code(&t.key)).unwrap();
    fresh.restore(&b, &key).unwrap();
    assert!(fresh.open_with(&key, false).is_ok());
}

#[test]
fn backups_rotate() {
    let t = setup();
    let v = vault(t.dir.path());
    for _ in 0..17 {
        v.backup(&t.key).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert_eq!(v.backups().unwrap().len(), 14);
}

#[test]
fn possible_matches_do_not_name_private_records_unasked() {
    let mut t = setup();
    store::allow_private(&t.c, "codex", true).unwrap();
    t.ok("remember", json!({"type":"job_application","source":"stated","sensitivity":"private","data":{"company":"Secretco","role":"Spy"}}));
    let guess = json!({"type":"job_application","source":"inferred","data":{"company":"Secretco"}});
    let out = t.ok("remember", guess.clone());
    assert!(!out.to_string().contains("Spy"), "{out}");
    let mut asked = guess;
    asked["include_private"] = json!(true);
    let out = t.ok("remember", asked);
    assert!(out.to_string().contains("Spy"), "{out}");
}

#[test]
fn forget_does_not_name_a_private_record() {
    let mut t = setup();
    store::allow_private(&t.c, "codex", true).unwrap();
    let p = t.save("health", json!({"topic":"zzallergy","value":"x"}));
    let n = t.save("preference", json!({"topic":"tabs","value":"x"}));
    let out = t.ok("forget", json!({"id":p}));
    assert!(!out.to_string().contains("zzallergy"), "{out}");
    assert_eq!(t.ok("forget", json!({"id":n}))["title"], "tabs");
}

#[test]
fn purge_erases() {
    let mut t = setup();
    let id = t.save("note", json!({"text":"gone"}));
    store::purge(&mut t.c, id).unwrap();
    let n: i64 = t.c.query_row("SELECT (SELECT count(*) FROM revisions WHERE record_id=?1) + (SELECT count(*) FROM fields WHERE record_id=?1)", [id], |r| r.get(0)).unwrap();
    assert_eq!(n, 0);
}
