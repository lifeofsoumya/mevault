//! Saving, changing and undoing records. Every write is one transaction.

use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde_json::{json, Map, Value};

use crate::types::{self, Type};
use crate::util::{clip, depth, leaf_text, leaves, norm, normalize_keys, now, snake};
use crate::{s, R};

const MAX_DATA: usize = 16 * 1024;

/// Who is asking. `owner` is the person at their own terminal.
#[derive(Clone, Debug)]
pub struct Ctx {
    pub client: String,
    pub owner: bool,
}

impl Ctx {
    pub fn agent(client: &str) -> Self {
        Self {
            client: clip(client, 60),
            owner: false,
        }
    }
    pub fn owner() -> Self {
        Self {
            client: "owner".into(),
            owner: true,
        }
    }
    pub fn may_see_private(&self, c: &Connection) -> R<bool> {
        if self.owner {
            return Ok(true);
        }
        c.prepare_cached("SELECT allow_private FROM clients WHERE name = ?1")
            .map_err(s)?
            .query_row([&self.client], |r| r.get::<_, bool>(0))
            .optional()
            .map_err(s)
            .map(|v| v.unwrap_or(false))
    }
}

pub struct Record {
    pub id: i64,
    pub kind: String,
    pub key: Option<String>,
    pub title: String,
    pub data: Map<String, Value>,
    pub sensitivity: String,
    pub status: String,
    pub pinned: bool,
    pub occurred_at: Option<String>,
    pub proposes: Option<i64>,
    pub patch: Option<Value>,
}

pub fn get(c: &Connection, id: i64) -> R<Option<Record>> {
    c.prepare_cached(
        "SELECT id, type, key, title, data, sensitivity, status, pinned, occurred_at, proposes, patch
         FROM records WHERE id = ?1",
    )
    .map_err(s)?
    .query_row([id], |r| {
        Ok(Record {
            id: r.get(0)?,
            kind: r.get(1)?,
            key: r.get(2)?,
            title: r.get(3)?,
            data: serde_json::from_str(&r.get::<_, String>(4)?).unwrap_or_default(),
            sensitivity: r.get(5)?,
            status: r.get(6)?,
            pinned: r.get(7)?,
            occurred_at: r.get(8)?,
            proposes: r.get(9)?,
            patch: r.get::<_, Option<String>>(10)?.and_then(|t| serde_json::from_str(&t).ok()),
        })
    })
    .optional()
    .map_err(s)
}

pub fn tags_of(c: &Connection, id: i64) -> R<Vec<String>> {
    let mut st = c
        .prepare_cached("SELECT tag FROM tags WHERE record_id = ?1 ORDER BY tag")
        .map_err(s)?;
    let rows = st.query_map([id], |r| r.get(0)).map_err(s)?;
    rows.collect::<Result<_, _>>().map_err(s)
}

pub fn audit(c: &Connection, ctx: &Ctx, action: &str, ids: &[i64]) -> R<()> {
    let ids = ids.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
    c.prepare_cached("INSERT INTO audit(at, client, action, ids) VALUES (?1,?2,?3,?4)")
        .map_err(s)?
        .execute(params![now(), ctx.client, action, ids])
        .map_err(s)?;
    Ok(())
}

fn begin(c: &mut Connection) -> R<Transaction<'_>> {
    c.transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(s)
}

/// Rebuild the search and field indexes for one record.
fn index(c: &Connection, id: i64) -> R<()> {
    c.prepare_cached("DELETE FROM fields WHERE record_id = ?1")
        .map_err(s)?
        .execute([id])
        .map_err(s)?;
    c.prepare_cached("DELETE FROM records_fts WHERE rowid = ?1")
        .map_err(s)?
        .execute([id])
        .map_err(s)?;
    let Some(r) = get(c, id)? else { return Ok(()) };
    if r.status != "active" {
        return Ok(());
    }
    let mut body = r.kind.replace('_', " ");
    if let Some(t) = types::find(c, &r.kind)? {
        for a in t.aliases() {
            body.push(' ');
            body.push_str(&a.replace('_', " "));
        }
    }
    let mut rows: Vec<(String, String, Option<f64>, Option<String>)> = vec![];
    leaves(&Value::Object(r.data.clone()), "", &mut |path, v| {
        let text = leaf_text(v);
        body.push('\n');
        body.push_str(&path.replace(['_', '.'], " "));
        body.push(' ');
        body.push_str(&text);
        let raw = clip(&text, 512);
        let txt = norm(&raw);
        let num = v.as_f64().or(v.as_bool().map(|b| f64::from(u8::from(b))));
        let raw = (raw != txt).then_some(raw);
        rows.push((path.to_string(), txt, num, raw));
    });
    let mut st = c
        .prepare_cached(
            "INSERT INTO fields(record_id, type, path, txt, num, raw) VALUES (?1,?2,?3,?4,?5,?6)",
        )
        .map_err(s)?;
    for (path, txt, num, raw) in rows {
        st.execute(params![id, r.kind, path, txt, num, raw])
            .map_err(s)?;
    }
    let tags = tags_of(c, id)?.join(" ").replace('_', " ");
    c.prepare_cached("INSERT INTO records_fts(rowid, title, tags, body) VALUES (?1,?2,?3,?4)")
        .map_err(s)?
        .execute(params![id, r.title, tags, body])
        .map_err(s)?;
    Ok(())
}

fn snapshot(c: &Connection, r: &Record) -> R<Value> {
    Ok(json!({
        "key": r.key, "title": r.title, "data": r.data, "sensitivity": r.sensitivity,
        "status": r.status, "pinned": r.pinned, "occurred_at": r.occurred_at, "tags": tags_of(c, r.id)?,
    }))
}

fn revise(c: &Connection, ctx: &Ctx, id: i64, action: &str, snap: &Value) -> R<()> {
    c.prepare_cached(
        "INSERT INTO revisions(record_id, at, client, action, snapshot) VALUES (?1,?2,?3,?4,?5)",
    )
    .map_err(s)?
    .execute(params![id, now(), ctx.client, action, snap.to_string()])
    .map_err(s)?;
    Ok(())
}

/// A save request after cleaning and checking.
#[derive(Default)]
struct Input {
    title: Option<String>,
    data: Map<String, Value>,
    key: Option<String>,
    tags: Vec<String>,
    untag: Vec<String>,
    private: bool,
    pinned: Option<bool>,
    occurred_at: Option<String>,
    links: Vec<(i64, String)>,
    stated: bool,
    origin: String,
}

fn parse(ctx: &Ctx, t: &Type, a: &Value) -> R<Input> {
    // The request exactly as sent: cleaning up case or spacing can hide a secret.
    let mut raw = a.clone();
    if let Some(text) = a["data"].as_str() {
        raw["data"] = serde_json::from_str(text).unwrap_or(a["data"].clone());
    }
    crate::secrets::check(&raw)?;
    let data = match &a["data"] {
        Value::Null => Map::new(),
        Value::Object(_) => normalize_keys(&a["data"])
            .as_object()
            .cloned()
            .unwrap_or_default(),
        // Some clients send objects as JSON text.
        Value::String(t) => match serde_json::from_str::<Value>(t) {
            Ok(v @ Value::Object(_)) => normalize_keys(&v).as_object().cloned().unwrap_or_default(),
            _ => return Err("'data' should be an object of fields.".into()),
        },
        _ => return Err("'data' should be an object of fields.".into()),
    };
    let data = t.apply(&data)?;
    if depth(&Value::Object(data.clone())) > 6 {
        return Err("'data' is nested too deeply (6 levels at most).".into());
    }
    if Value::Object(data.clone()).to_string().len() > MAX_DATA {
        return Err("'data' is over 16 KB. Save a shorter summary, or several records.".into());
    }
    let title = a["title"]
        .as_str()
        .map(|t| clip(t.trim(), 200))
        .filter(|t| !t.is_empty());
    let tag = |v: &Value| -> Vec<String> {
        types::strings(v)
            .iter()
            .map(|t| clip(&snake(t), 40))
            .filter(|t| !t.is_empty())
            .take(20)
            .collect()
    };
    let sensitivity = a["sensitivity"].as_str().unwrap_or("");
    if !matches!(sensitivity, "" | "normal" | "private") {
        return Err("'sensitivity' is normal or private. Anything that must never reach an agent should not be typed into a chat.".into());
    }
    let occurred_at = match a["occurred_at"].as_str() {
        Some(d) if !types::valid_date(d) => {
            return Err("'occurred_at' should be YYYY-MM-DD.".into())
        }
        other => other.map(String::from),
    };
    let mut links = vec![];
    for l in a["links"].as_array().into_iter().flatten() {
        let to = l["to"]
            .as_i64()
            .ok_or("Each link needs 'to', a record id.")?;
        links.push((to, clip(&snake(l["rel"].as_str().unwrap_or("related")), 40)));
    }
    let origin = a["source"]
        .as_str()
        .unwrap_or(if ctx.owner { "stated" } else { "inferred" });
    if !matches!(origin, "stated" | "inferred" | "observed") {
        return Err("'source' is stated, inferred or observed.".into());
    }
    let key = a["key"]
        .as_str()
        .map(|k| clip(&norm(k), 120))
        .filter(|k| !k.is_empty());
    let input = Input {
        title,
        data,
        key,
        tags: tag(&a["tags"]),
        untag: tag(&a["remove_tags"]),
        private: sensitivity == "private",
        pinned: a["pinned"].as_bool(),
        occurred_at,
        links,
        stated: origin == "stated",
        origin: origin.into(),
    };
    crate::secrets::check(&json!({
        "title": input.title, "data": input.data, "key_text": input.key, "tags": input.tags,
    }))?;
    Ok(input)
}

fn field_text(data: &Map<String, Value>, f: &str) -> Option<String> {
    data.get(f)
        .filter(|v| !v.is_null() && !v.is_object() && !v.is_array())
        .map(|v| norm(&leaf_text(v)))
        .filter(|t| !t.is_empty())
}

fn derived_key(t: &Type, data: &Map<String, Value>) -> Option<String> {
    let k = t.key_fields();
    if k.is_empty() {
        return None;
    }
    let parts: Option<Vec<String>> = k.iter().map(|f| field_text(data, f)).collect();
    parts.map(|p| clip(&p.join(" | "), 240))
}

fn make_title(t: &Type, data: &Map<String, Value>) -> R<String> {
    let raw = |f: &str| {
        data.get(f)
            .filter(|v| !v.is_null() && !v.is_object() && !v.is_array())
            .map(leaf_text)
    };
    if let Some(v) = t.spec["title"].as_str().and_then(raw) {
        return Ok(clip(&v, 200));
    }
    let parts: Vec<String> = t.key_fields().iter().filter_map(|f| raw(f)).collect();
    if !parts.is_empty() {
        return Ok(clip(&parts.join(" - "), 200));
    }
    let mut first = None;
    leaves(&Value::Object(data.clone()), "", &mut |_, v| {
        if first.is_none() && v.is_string() {
            first = Some(leaf_text(v));
        }
    });
    first
        .map(|f| clip(&f, 120))
        .ok_or("Give a 'title', or some 'data'.".into())
}

fn default_occurred(data: &Map<String, Value>) -> Option<String> {
    ["date", "applied_on", "start"]
        .iter()
        .find_map(|f| data.get(*f).and_then(Value::as_str))
        .filter(|d| types::valid_date(d))
        .map(String::from)
}

fn active_by_key(c: &Connection, kind: &str, key: &str) -> R<Option<i64>> {
    c.prepare_cached("SELECT id FROM records WHERE type = ?1 AND key = ?2 AND status = 'active'")
        .map_err(s)?
        .query_row([kind, key], |r| r.get(0))
        .optional()
        .map_err(s)
}

fn add_links(c: &Connection, ctx: &Ctx, id: i64, links: &[(i64, String)]) -> R<()> {
    let private = ctx.may_see_private(c)?;
    for (to, rel) in links {
        match get(c, *to)? {
            Some(r)
                if r.status == "active" && (r.sensitivity == "normal" || private) && *to != id => {}
            _ => return Err(format!("Cannot link to record {to}: not found.")),
        }
        c.execute(
            "INSERT OR IGNORE INTO links(from_id, to_id, rel) VALUES (?1,?2,?3)",
            params![id, to, rel],
        )
        .map_err(s)?;
    }
    Ok(())
}

fn set_tags(c: &Connection, id: i64, add: &[String], remove: &[String]) -> R<()> {
    for t in remove {
        c.execute(
            "DELETE FROM tags WHERE record_id = ?1 AND tag = ?2",
            params![id, t],
        )
        .map_err(s)?;
    }
    for t in add {
        c.execute(
            "INSERT OR IGNORE INTO tags(record_id, tag) VALUES (?1,?2)",
            params![id, t],
        )
        .map_err(s)?;
    }
    Ok(())
}

/// Merge an input into an active record. Returns the names of changed fields.
fn merge(c: &Connection, ctx: &Ctx, t: &Type, r: &Record, i: &Input) -> R<Vec<String>> {
    let mut data = r.data.clone();
    let mut changed = vec![];
    for (k, v) in &i.data {
        if v.is_null() {
            if data.remove(k).is_some() {
                changed.push(k.clone());
            }
        } else if data.get(k) != Some(v) {
            data.insert(k.clone(), v.clone());
            changed.push(k.clone());
        }
    }
    let total = Value::Object(data.clone()).to_string().len();
    if total > MAX_DATA {
        return Err("That would make the record larger than 16 KB. Save a separate record.".into());
    }
    // A derived key and title follow the fields they came from; chosen ones stay.
    let old_key = derived_key(t, &r.data);
    let key = if i.key.is_some() {
        i.key.clone()
    } else if r.key == old_key {
        derived_key(t, &data)
    } else {
        r.key.clone()
    };
    if let Some(k) = &key {
        if let Some(other) = active_by_key(c, &r.kind, k)?.filter(|o| *o != r.id) {
            return Err(format!(
                "Record {other} is already that {}. Update it instead.",
                r.kind
            ));
        }
    }
    let title = match &i.title {
        Some(t) => t.clone(),
        None if make_title(t, &r.data).ok().as_deref() == Some(&r.title) => {
            make_title(t, &data).unwrap_or(r.title.clone())
        }
        None => r.title.clone(),
    };
    let sens = if i.private { "private" } else { &r.sensitivity };
    let old_default = default_occurred(&r.data);
    let occurred = i.occurred_at.clone().or_else(|| {
        if r.occurred_at == old_default {
            default_occurred(&data)
        } else {
            r.occurred_at.clone()
        }
    });
    let pinned = i.pinned.unwrap_or(r.pinned);
    let before = tags_of(c, r.id)?;
    let retag =
        i.tags.iter().any(|t| !before.contains(t)) || i.untag.iter().any(|t| before.contains(t));
    for (hit, name) in [
        (title != r.title, "title"),
        (sens != r.sensitivity, "sensitivity"),
        (pinned != r.pinned, "pinned"),
        (occurred != r.occurred_at, "occurred_at"),
        (retag, "tags"),
        (key != r.key, "key"),
    ] {
        if hit {
            changed.push(format!("@{name}"));
        }
    }
    add_links(c, ctx, r.id, &i.links)?;
    if changed.is_empty() {
        return Ok(changed);
    }
    revise(c, ctx, r.id, "update", &snapshot(c, r)?)?;
    c.execute(
        "UPDATE records SET key=?2, title=?3, data=?4, sensitivity=?5, pinned=?6, occurred_at=?7, updated_at=?8 WHERE id=?1",
        params![r.id, key, title, Value::Object(data).to_string(), sens, pinned, occurred, now()],
    )
    .map_err(s)?;
    set_tags(c, r.id, &i.tags, &i.untag)?;
    index(c, r.id)?;
    Ok(changed)
}

fn insert(
    c: &Connection,
    ctx: &Ctx,
    t: &Type,
    i: &Input,
    key: Option<&str>,
    status: &str,
) -> R<i64> {
    let data: Map<String, Value> = i
        .data
        .iter()
        .filter(|(_, v)| !v.is_null())
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let title = match &i.title {
        Some(t) => t.clone(),
        None => make_title(t, &data)?,
    };
    let sens = if i.private { "private" } else { &t.sensitivity };
    c.execute(
        "INSERT INTO records(type,key,title,data,sensitivity,status,pinned,origin,client,occurred_at,created_at,updated_at)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?11)",
        params![
            t.name, key, title, Value::Object(data.clone()).to_string(), sens, status,
            i.pinned.unwrap_or(false), i.origin, ctx.client,
            i.occurred_at.clone().or_else(|| default_occurred(&data)), now()
        ],
    )
    .map_err(s)?;
    let id = c.last_insert_rowid();
    set_tags(c, id, &i.tags, &[])?;
    add_links(c, ctx, id, &i.links)?;
    revise(c, ctx, id, "create", &Value::Null)?;
    index(c, id)?;
    Ok(id)
}

/// Hold a change to an existing record in the inbox.
fn propose(c: &Connection, ctx: &Ctx, r: &Record, i: &Input, args: &Value) -> R<i64> {
    let dup: Option<i64> = c
        .query_row(
            "SELECT id FROM records WHERE status='pending' AND proposes=?1 AND patch=?2",
            params![r.id, args.to_string()],
            |x| x.get(0),
        )
        .optional()
        .map_err(s)?;
    if let Some(id) = dup {
        return Ok(id);
    }
    c.execute(
        "INSERT INTO records(type,title,data,sensitivity,status,origin,client,proposes,patch,created_at,updated_at)
         VALUES (?1,?2,?3,?4,'pending',?5,?6,?7,?8,?9,?9)",
        params![
            r.kind, r.title, Value::Object(i.data.clone()).to_string(),
            if i.private { "private" } else { &r.sensitivity },
            i.origin, ctx.client, r.id, args.to_string(), now()
        ],
    )
    .map_err(s)?;
    Ok(c.last_insert_rowid())
}

/// Save a fact: creates it, or merges into the record with the same key.
pub fn remember(c: &mut Connection, ctx: &Ctx, args: &Value) -> R<Value> {
    let tx = begin(c)?;
    let out = remember_in(&tx, ctx, args)?;
    tx.commit().map_err(s)?;
    Ok(out)
}

fn remember_in(c: &Connection, ctx: &Ctx, args: &Value) -> R<Value> {
    // Check the raw request first, so a secret cannot even name a new type.
    crate::secrets::check(&json!({ "type_name": args["type"] }))?;
    let t = types::find_or_create(
        c,
        args["type"].as_str().ok_or("'type' is missing.")?,
        &ctx.client,
    )?;
    let i = parse(ctx, &t, args)?;
    if i.title.is_none() && i.data.is_empty() {
        return Err("Give a 'title', or some 'data'.".into());
    }
    // Being allowed is not enough: private titles are shown only when asked for.
    let private_ok = args["include_private"] == true && ctx.may_see_private(c)?;
    let key = i.key.clone().or_else(|| derived_key(&t, &i.data));

    // Some key fields are missing: a close match may be what was meant.
    if key.is_none() && !t.key_fields().is_empty() && args["new"].as_bool() != Some(true) {
        let known: Vec<(String, String)> = t
            .key_fields()
            .into_iter()
            .filter_map(|f| field_text(&i.data, &f).map(|v| (f, v)))
            .collect();
        if !known.is_empty() {
            let found = candidates(c, &t.name, &known, private_ok)?;
            if !found.is_empty() {
                return Ok(json!({
                    "saved": false, "possible_matches": found,
                    "hint": format!("Use update with one of these ids, or send {} to save a new one, or new: true.", t.key_fields().join(" and ")),
                }));
            }
        }
    }

    if let Some(k) = &key {
        if let Some(id) = active_by_key(c, &t.name, k)? {
            let r = get(c, id)?.ok_or("record vanished")?;
            if !i.stated {
                let same =
                    i.data.iter().all(|(k, v)| r.data.get(k) == Some(v)) && i.tags.is_empty();
                if same {
                    return Ok(json!({ "id": id, "result": "already_saved" }));
                }
                let p = propose(c, ctx, &r, &i, args)?;
                audit(c, ctx, "propose", &[id])?;
                return Ok(json!({ "id": p, "result": "waiting_for_approval" }));
            }
            let changed = merge(c, ctx, &t, &r, &i)?;
            audit(c, ctx, "update", &[id])?;
            if changed.is_empty() {
                return Ok(json!({ "id": id, "result": "already_saved" }));
            }
            // Field names only: the stored values may be more private than the caller.
            return Ok(
                json!({ "id": id, "type": t.name, "result": "updated", "changed": changed }),
            );
        }
    }

    // Without a key, at least never store the exact same thing twice.
    let status = if i.stated { "active" } else { "pending" };
    let title = i
        .title
        .clone()
        .map_or_else(|| make_title(&t, &i.data), Ok)?;
    // The index is pinned because SQLite would otherwise scan the whole type for the ORDER BY.
    let same: Option<(i64, String)> = {
        let mut st = c
            .prepare_cached(
                "SELECT id, status FROM records INDEXED BY records_title WHERE type=?1 AND title=?2 AND data=?3 AND status IN ('active', ?4) ORDER BY +status LIMIT 1",
            )
            .map_err(s)?;
        st.query_row(
            params![
                t.name,
                title,
                Value::Object(i.data.clone()).to_string(),
                status
            ],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(s)?
    };
    if let Some((id, st)) = same {
        let result = if st == "active" {
            "already_saved"
        } else {
            "waiting_for_approval"
        };
        return Ok(json!({ "id": id, "result": result }));
    }

    let id = insert(c, ctx, &t, &i, key.as_deref(), status)?;
    audit(c, ctx, if i.stated { "create" } else { "propose" }, &[id])?;
    if i.stated {
        Ok(json!({ "id": id, "type": t.name, "result": "saved", "title": title }))
    } else {
        Ok(json!({ "id": id, "type": t.name, "result": "waiting_for_approval", "title": title }))
    }
}

fn candidates(
    c: &Connection,
    kind: &str,
    known: &[(String, String)],
    private: bool,
) -> R<Vec<Value>> {
    let mut sql = String::from("SELECT id, title FROM records r WHERE status='active' AND type=?");
    let mut args: Vec<String> = vec![kind.into()];
    if private {
        sql.push_str(" AND sensitivity IN ('normal','private')");
    } else {
        sql.push_str(" AND sensitivity='normal'");
    }
    for (f, v) in known {
        sql.push_str(" AND id IN (SELECT record_id FROM fields WHERE type=? AND path=? AND txt=?)");
        args.extend([kind.into(), f.clone(), v.clone()]);
    }
    sql.push_str(" ORDER BY updated_at DESC LIMIT 5");
    let mut st = c.prepare(&sql).map_err(s)?;
    let rows = st
        .query_map(rusqlite::params_from_iter(args), |r| {
            Ok(json!({ "id": r.get::<_, i64>(0)?, "title": r.get::<_, String>(1)? }))
        })
        .map_err(s)?;
    rows.collect::<Result<_, _>>().map_err(s)
}

/// An active record this caller may see. Hidden ones look like missing ones.
pub fn visible(c: &Connection, ctx: &Ctx, id: i64) -> R<Record> {
    let private = ctx.may_see_private(c)?;
    get(c, id)?
        .filter(|r| {
            r.status == "active"
                && (r.sensitivity == "normal"
                    || (private && r.sensitivity == "private")
                    || ctx.owner)
        })
        .ok_or(format!("There is no record {id}."))
}

pub fn update(c: &mut Connection, ctx: &Ctx, args: &Value) -> R<Value> {
    let tx = begin(c)?;
    let id = args["id"].as_i64().ok_or("'id' is missing.")?;
    let r = visible(&tx, ctx, id)?;
    let t = types::need(&tx, &r.kind)?;
    let i = parse(ctx, &t, args)?;
    let out = if i.stated {
        let changed = merge(&tx, ctx, &t, &r, &i)?;
        audit(&tx, ctx, "update", &[id])?;
        json!({ "id": id, "result": if changed.is_empty() { "unchanged" } else { "updated" }, "changed": changed })
    } else {
        let p = propose(&tx, ctx, &r, &i, args)?;
        audit(&tx, ctx, "propose", &[id])?;
        json!({ "id": p, "result": "waiting_for_approval" })
    };
    tx.commit().map_err(s)?;
    Ok(out)
}

/// Soft delete. `mevault undo <id>` brings it back.
pub fn forget(c: &mut Connection, ctx: &Ctx, id: i64) -> R<Value> {
    let tx = begin(c)?;
    let r = visible(&tx, ctx, id)?;
    revise(&tx, ctx, id, "forget", &snapshot(&tx, &r)?)?;
    set_status(&tx, id, "deleted")?;
    audit(&tx, ctx, "forget", &[id])?;
    tx.commit().map_err(s)?;
    let mut out = json!({ "id": id, "result": "forgotten", "undo": format!("mevault undo {id}") });
    // The caller did not ask to read private content, so do not name it.
    if r.sensitivity == "normal" {
        out["title"] = json!(r.title);
    }
    Ok(out)
}

fn set_status(c: &Connection, id: i64, status: &str) -> R<()> {
    c.execute(
        "UPDATE records SET status=?2, updated_at=?3 WHERE id=?1",
        params![id, status, now()],
    )
    .map_err(s)?;
    index(c, id)
}

/// Put a record back as it was before its latest change.
pub fn undo(c: &mut Connection, ctx: &Ctx, id: i64) -> R<Value> {
    let tx = begin(c)?;
    let r = get(&tx, id)?.ok_or(format!("There is no record {id}."))?;
    let (rev, snap): (i64, String) = tx
        .query_row(
            "SELECT id, snapshot FROM revisions WHERE record_id=?1 ORDER BY id DESC LIMIT 1",
            [id],
            |x| Ok((x.get(0)?, x.get(1)?)),
        )
        .optional()
        .map_err(s)?
        .ok_or("Nothing to undo.")?;
    let old: Value = serde_json::from_str(&snap).map_err(s)?;
    if old.is_null() {
        // Undoing the creation itself.
        if r.status == "deleted" {
            return Err("Nothing left to undo.".into());
        }
        set_status(&tx, id, "deleted")?;
    } else {
        if let Some(k) = old["key"].as_str().filter(|_| old["status"] == "active") {
            if let Some(o) = active_by_key(&tx, &r.kind, k)?.filter(|o| *o != id) {
                return Err(format!(
                    "Record {o} has taken its place; forget that one first."
                ));
            }
        }
        tx.execute(
            "UPDATE records SET key=?2,title=?3,data=?4,sensitivity=?5,status=?6,pinned=?7,occurred_at=?8,updated_at=?9 WHERE id=?1",
            params![
                id, old["key"].as_str(), old["title"].as_str(), old["data"].to_string(), old["sensitivity"].as_str(),
                old["status"].as_str(), old["pinned"].as_bool(), old["occurred_at"].as_str(), now()
            ],
        )
        .map_err(s)?;
        tx.execute("DELETE FROM tags WHERE record_id=?1", [id])
            .map_err(s)?;
        set_tags(&tx, id, &types::strings(&old["tags"]), &[])?;
        index(&tx, id)?;
        tx.execute("DELETE FROM revisions WHERE id=?1", [rev])
            .map_err(s)?;
    }
    audit(&tx, ctx, "undo", &[id])?;
    tx.commit().map_err(s)?;
    Ok(json!({ "id": id, "result": "undone" }))
}

pub fn inbox(c: &Connection) -> R<Vec<Value>> {
    let mut st = c
        .prepare("SELECT id FROM records WHERE status='pending' ORDER BY id")
        .map_err(s)?;
    let ids: Vec<i64> = st
        .query_map([], |r| r.get(0))
        .map_err(s)?
        .collect::<Result<_, _>>()
        .map_err(s)?;
    ids.into_iter()
        .map(|id| {
            let r = get(c, id)?.ok_or("record vanished")?;
            let (origin, client): (String, String) = c
                .query_row("SELECT origin, client FROM records WHERE id=?1", [id], |x| Ok((x.get(0)?, x.get(1)?)))
                .map_err(s)?;
            Ok(json!({ "id": id, "type": r.kind, "title": r.title, "data": r.data, "changes": r.proposes,
                       "source": origin, "client": client }))
        })
        .collect()
}

/// Owner only: accept something an agent inferred or observed.
pub fn approve(c: &mut Connection, id: i64) -> R<Value> {
    let ctx = Ctx::owner();
    let tx = begin(c)?;
    let p = get(&tx, id)?
        .filter(|r| r.status == "pending")
        .ok_or(format!("{id} is not in the inbox."))?;
    let t = types::need(&tx, &p.kind)?;
    let target = match p.proposes {
        Some(x) => Some(x),
        None => match &p.key {
            Some(k) => active_by_key(&tx, &p.kind, k)?,
            None => None,
        },
    };
    let out = match target {
        Some(to) => {
            let r = get(&tx, to)?
                .filter(|r| r.status == "active")
                .ok_or("The record this would change is gone. Reject it instead.")?;
            let mut args = p
                .patch
                .clone()
                .unwrap_or(json!({ "data": p.data, "tags": tags_of(&tx, id)? }));
            args["source"] = json!("stated");
            let i = parse(&ctx, &t, &args)?;
            let changed = merge(&tx, &ctx, &t, &r, &i)?;
            tx.execute("DELETE FROM records WHERE id=?1", [id])
                .map_err(s)?;
            json!({ "id": to, "result": "updated", "changed": changed })
        }
        None => {
            set_status(&tx, id, "active")?;
            json!({ "id": id, "result": "saved" })
        }
    };
    audit(&tx, &ctx, "approve", &[id])?;
    tx.commit().map_err(s)?;
    Ok(out)
}

pub fn reject(c: &mut Connection, id: i64) -> R<Value> {
    let tx = begin(c)?;
    let n = tx
        .execute("DELETE FROM records WHERE id=?1 AND status='pending'", [id])
        .map_err(s)?;
    if n == 0 {
        return Err(format!("{id} is not in the inbox."));
    }
    audit(&tx, &Ctx::owner(), "reject", &[id])?;
    tx.commit().map_err(s)?;
    Ok(json!({ "id": id, "result": "rejected" }))
}

/// Owner only: erase a record and its whole history for good.
pub fn purge(c: &mut Connection, id: i64) -> R<Value> {
    let tx = begin(c)?;
    tx.execute("DELETE FROM records_fts WHERE rowid=?1", [id])
        .map_err(s)?;
    if tx
        .execute("DELETE FROM records WHERE id=?1", [id])
        .map_err(s)?
        == 0
    {
        return Err(format!("There is no record {id}."));
    }
    tx.execute(
        "INSERT INTO records_fts(records_fts) VALUES ('optimize')",
        [],
    )
    .map_err(s)?;
    audit(&tx, &Ctx::owner(), "purge", &[id])?;
    tx.commit().map_err(s)?;
    Ok(json!({ "id": id, "result": "erased" }))
}

/// Owner only: change how private a record is, in either direction.
pub fn set_sensitivity(c: &mut Connection, id: i64, level: &str) -> R<Value> {
    if !matches!(level, "normal" | "private") {
        return Err("The level is normal or private.".into());
    }
    let ctx = Ctx::owner();
    let tx = begin(c)?;
    let r = get(&tx, id)?.ok_or(format!("There is no record {id}."))?;
    revise(&tx, &ctx, id, "update", &snapshot(&tx, &r)?)?;
    tx.execute(
        "UPDATE records SET sensitivity=?2 WHERE id=?1",
        params![id, level],
    )
    .map_err(s)?;
    audit(&tx, &ctx, "sensitivity", &[id])?;
    tx.commit().map_err(s)?;
    Ok(json!({ "id": id, "result": level }))
}

pub fn allow_private(c: &Connection, client: &str, on: bool) -> R<()> {
    c.execute(
        "INSERT INTO clients(name, allow_private) VALUES (?1,?2) ON CONFLICT(name) DO UPDATE SET allow_private=?2",
        params![client, on],
    )
    .map_err(s)?;
    audit(
        c,
        &Ctx::owner(),
        if on { "allow_private" } else { "deny_private" },
        &[],
    )
}

pub fn define_type(c: &mut Connection, ctx: &Ctx, def: &Value) -> R<Value> {
    let tx = begin(c)?;
    // Values only: a field may legitimately be *called* "token".
    let text = json!({ "d": def["description"], "n": def["name"], "a": def["aliases"] });
    crate::secrets::check(&text)?;
    let t = types::define(&tx, def, &ctx.client)?;
    audit(&tx, ctx, "define_type", &[])?;
    tx.commit().map_err(s)?;
    Ok(json!({ "type": t.name, "result": "defined", "sensitivity": t.sensitivity, "spec": t.spec }))
}
