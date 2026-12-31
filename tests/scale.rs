//! cargo test --release --test scale -- --ignored --nocapture
use mevault::{db::Vault, keys, mcp::call, store::Ctx};
use serde_json::json;
use std::time::Instant;

#[test]
#[ignore]
fn hundred_thousand_records() {
    let dir = tempfile::tempdir().unwrap();
    let key = keys::generate().unwrap();
    let home = dir.path().join("v");
    std::fs::create_dir_all(&home).unwrap();
    let v = Vault { home };
    let mut c = v.open_with(&key, true).unwrap();
    let x = Ctx::agent("bench");
    let n: usize = std::env::var("N")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(100_000);
    let cat = ["music", "film", "food"];
    let st = ["applied", "screening", "interview", "offer", "rejected"];
    let t = Instant::now();
    for i in 0..n {
        let (kind, data) = match i % 4 {
            0 => (
                "job_application",
                json!({"company":format!("Company {i}"),"role":"Engineer","status":(st[i/4%5]),"salary_min":i,"applied_on":format!("2026-{:02}-{:02}", i/4%12+1, i/4%28+1)}),
            ),
            1 => (
                "note",
                json!({"text":format!("met someone at place {i} about topic {}", i%977),"area":format!("area{}", i%50)}),
            ),
            2 => (
                "like",
                json!({"item":format!("song {i}"),"category":(cat[i%3]),"sentiment":"like"}),
            ),
            _ => (
                "reading_log",
                json!({"book":format!("book {i}"),"pages":i%900,"rating":i%5}),
            ),
        };
        call(
            &mut c,
            &x,
            "remember",
            &json!({"type":kind,"source":"stated","data":data}),
        )
        .unwrap();
    }
    println!(
        "saved {n} in {:?} ({:?} each)",
        t.elapsed(),
        t.elapsed() / n as u32
    );
    println!(
        "size {} MB",
        std::fs::metadata(v.db_path()).unwrap().len() / 1_000_000
    );
    for (name, tool, args) in [
        (
            "exact field",
            "query",
            json!({"type":"job_application","where":{"company":"Company 4000"}}),
        ),
        (
            "status + date range",
            "query",
            json!({"type":"job_application","where":[{"field":"status","op":"eq","value":"interview"},{"field":"applied_on","op":"gte","value":"2026-11"}],"sort":"applied_on","desc":true}),
        ),
        (
            "number range, sorted",
            "query",
            json!({"type":"reading_log","where":[{"field":"pages","op":"gt","value":890}],"sort":"pages"}),
        ),
        (
            "sort a whole type",
            "query",
            json!({"type":"job_application","sort":"salary_min","desc":true}),
        ),
        (
            "no type, any field",
            "query",
            json!({"where":{"area":"area7"}}),
        ),
        (
            "group by status",
            "query",
            json!({"type":"job_application","group_by":"status"}),
        ),
        (
            "group by month, avg",
            "query",
            json!({"type":"job_application","group_by":"applied_on","bucket":"month","agg":{"op":"avg","field":"salary_min"}}),
        ),
        ("search, rare word", "search", json!({"query":"4001"})),
        (
            "search, common words",
            "search",
            json!({"query":["met someone about topic","place"]}),
        ),
        ("describe all", "describe", json!({})),
        (
            "describe one type",
            "describe",
            json!({"type":"reading_log"}),
        ),
        (
            "one more save",
            "remember",
            json!({"type":"note","source":"stated","data":{"text":"final"}}),
        ),
    ] {
        call(&mut c, &x, tool, &args).unwrap();
        let t = Instant::now();
        let r = call(&mut c, &x, tool, &args).unwrap();
        println!(
            "{name:<24} {:>9.2} ms  total={}",
            t.elapsed().as_secs_f64() * 1e3,
            r["total"]
        );
    }
    let t = Instant::now();
    let card = mevault::query::profile_card(&c, &x, 1200).unwrap();
    println!(
        "profile card             {:>9.2} ms  {} chars",
        t.elapsed().as_secs_f64() * 1e3,
        card.len()
    );
    let t = Instant::now();
    v.backup(&key).unwrap();
    println!("backup {:?}", t.elapsed());
    let t = Instant::now();
    drop(v.open_with(&key, false).unwrap());
    println!("open {:?}", t.elapsed());
}
