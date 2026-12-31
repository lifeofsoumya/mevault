//! Reading: full-text search, structured queries over any field, and describe.

use rusqlite::{params_from_iter, types::Value as Sql, Connection};
use serde_json::{json, Map, Value};

use crate::store::{audit, tags_of, Ctx};
use crate::types::{self, strings, Type};
use crate::util::{clip, leaf_text, norm, snake};
use crate::{s, R};

pub const MAX_LIMIT: i64 = 50;
/// Most text one answer may carry, so an agent cannot be talked into a full dump.
const BUDGET: usize = 24 * 1024;

/// SQL that limits records to what this caller may see in this call.
fn visibility(c: &Connection, ctx: &Ctx, args: &Value) -> R<&'static str> {
    let asked = args["include_private"].as_bool().unwrap_or(false);
    if !asked {
        return Ok("r.sensitivity = 'normal'");
    }
    if !ctx.may_see_private(c)? {
        return Err(format!(
            "'{0}' is not allowed to read private records. The user can allow it in a terminal: mevault allow {0}",
            ctx.client
        ));
    }
    Ok("r.sensitivity IN ('normal','private')")
}

fn one_or_many(v: &Value) -> Vec<String> {
    match v {
        Value::String(t) => vec![t.clone()],
        other => strings(other),
    }
}

fn resolve_types(c: &Connection, v: &Value) -> R<Vec<Type>> {
    one_or_many(v).iter().map(|t| types::need(c, t)).collect()
}

struct Sel {
    wheres: Vec<String>,
    args: Vec<Sql>,
}

impl Sel {
    fn add(&mut self, sql: impl Into<String>, args: impl IntoIterator<Item = Sql>) {
        self.wheres.push(sql.into());
        self.args.extend(args);
    }
}

fn text(t: impl Into<String>) -> Sql {
    Sql::Text(t.into())
}

/// Full-text expression from plain words. Nothing the caller types is FTS syntax.
fn fts(queries: &[String], all_words: bool) -> Option<String> {
    const STOP: &[&str] = &[
        "a", "an", "and", "are", "at", "be", "do", "does", "did", "for", "have", "has", "how", "i",
        "in", "is", "it", "me", "my", "of", "on", "or", "that", "the", "their", "them", "they",
        "to", "user", "was", "what", "when", "where", "which", "who", "with", "you", "your",
        "about",
    ];
    let groups: Vec<String> = queries
        .iter()
        .filter_map(|q| {
            let words: Vec<String> = q
                .split(|c: char| !c.is_alphanumeric())
                .filter(|w| !w.is_empty())
                .map(str::to_lowercase)
                .take(16)
                .collect();
            let kept: Vec<&String> = words
                .iter()
                .filter(|w| !STOP.contains(&w.as_str()))
                .collect();
            let use_words: Vec<&String> = if kept.is_empty() {
                words.iter().collect()
            } else {
                kept
            };
            if use_words.is_empty() {
                return None;
            }
            let terms: Vec<String> = use_words
                .iter()
                .map(|w| {
                    if w.chars().count() >= 3 {
                        format!("\"{w}\"*")
                    } else {
                        format!("\"{w}\"")
                    }
                })
                .collect();
            Some(format!(
                "({})",
                terms.join(if all_words { " AND " } else { " OR " })
            ))
        })
        .collect();
    (!groups.is_empty()).then(|| groups.join(" OR "))
}

struct Row {
    id: i64,
    value: Value,
}

const COLS: &str =
    "r.id, r.type, r.key, r.title, r.data, r.sensitivity, r.pinned, r.occurred_at, r.updated_at";

fn load(c: &Connection, sql: &str, args: Vec<Sql>, only: &[String]) -> R<Vec<Row>> {
    let mut st = c.prepare(sql).map_err(s)?;
    let mut rows = st.query(params_from_iter(args)).map_err(s)?;
    let mut out = vec![];
    while let Some(r) = rows.next().map_err(s)? {
        let id: i64 = r.get(0).map_err(s)?;
        let kind: String = r.get(1).map_err(s)?;
        let data: Map<String, Value> =
            serde_json::from_str(&r.get::<_, String>(4).map_err(s)?).unwrap_or_default();
        let mut m = Map::new();
        m.insert("id".into(), json!(id));
        m.insert("type".into(), json!(kind));
        m.insert("title".into(), json!(r.get::<_, String>(3).map_err(s)?));
        if only.is_empty() {
            m.insert("data".into(), Value::Object(data));
        } else {
            let mut d = Map::new();
            for f in only {
                let v = f
                    .split('.')
                    .try_fold(&Value::Object(data.clone()), |v, k| v.get(k).ok_or(()))
                    .ok()
                    .cloned();
                if let Some(v) = v {
                    d.insert(f.clone(), v);
                }
            }
            m.insert("data".into(), Value::Object(d));
        }
        let tags = tags_of(c, id)?;
        if !tags.is_empty() {
            m.insert("tags".into(), json!(tags));
        }
        if r.get::<_, String>(5).map_err(s)? == "private" {
            m.insert("private".into(), json!(true));
        }
        if r.get::<_, bool>(6).map_err(s)? {
            m.insert("pinned".into(), json!(true));
        }
        if let Some(o) = r.get::<_, Option<String>>(7).map_err(s)? {
            m.insert("occurred_at".into(), json!(o));
        }
        m.insert(
            "updated_at".into(),
            json!(clip(&r.get::<_, String>(8).map_err(s)?, 10)),
        );
        out.push(Row {
            id,
            value: Value::Object(m),
        });
    }
    Ok(out)
}

/// Keep whole rows until the answer is big enough.
fn within_budget(rows: Vec<Row>) -> (Vec<Row>, bool) {
    let (mut used, total) = (0, rows.len());
    let mut kept = vec![];
    for r in rows {
        used += r.value.to_string().len();
        if used > BUDGET && !kept.is_empty() {
            break;
        }
        kept.push(r);
    }
    let cut = kept.len() < total;
    (kept, cut)
}

fn ids(rows: &[Row]) -> Vec<i64> {
    rows.iter().map(|r| r.id).collect()
}

pub fn search(c: &Connection, ctx: &Ctx, args: &Value) -> R<Value> {
    let queries = one_or_many(&args["query"]);
    let vis = visibility(c, ctx, args)?;
    let kinds = resolve_types(c, &args["type"])?;
    let limit = args["limit"].as_i64().unwrap_or(8).clamp(1, 20);
    let expr = fts(&queries, false).ok_or("'query' needs at least one word.")?;
    let mut sel = Sel {
        wheres: vec![vis.into(), "r.status = 'active'".into()],
        args: vec![text(expr)],
    };
    if !kinds.is_empty() {
        let marks = vec!["?"; kinds.len()].join(",");
        sel.add(
            format!("r.type IN ({marks})"),
            kinds.iter().map(|t| text(&t.name)),
        );
    }
    sel.args.push(Sql::Integer(limit));
    // bm25 is lower for better matches; a pin gives a small lift.
    let sql = format!(
        "SELECT {COLS} FROM records_fts f JOIN records r ON r.id = f.rowid
         WHERE records_fts MATCH ? AND {}
         ORDER BY bm25(records_fts, 6.0, 3.0, 1.0) * (1.0 + 0.2 * r.pinned), r.updated_at DESC LIMIT ?",
        sel.wheres.join(" AND ")
    );
    let (rows, cut) = within_budget(load(c, &sql, sel.args, &[])?);
    audit(c, ctx, "search", &ids(&rows))?;
    let mut out = json!({ "count": rows.len(), "records": rows.into_iter().map(|r| r.value).collect::<Vec<_>>() });
    if cut {
        out["cut_short"] = json!(true);
    }
    Ok(out)
}

/// Where a name like "status", "@updated_at" or "@tag" lives.
enum Col {
    Own(&'static str),
    Tag,
    Field(String),
}

fn column(name: &str, kinds: &[Type]) -> R<Col> {
    if let Some(meta) = name.strip_prefix('@') {
        return Ok(match meta {
            "id" => Col::Own("r.id"),
            "type" => Col::Own("r.type"),
            "title" => Col::Own("lower(r.title)"),
            "key" => Col::Own("r.key"),
            "created_at" => Col::Own("r.created_at"),
            "updated_at" => Col::Own("r.updated_at"),
            "occurred_at" => Col::Own("r.occurred_at"),
            "source" => Col::Own("r.origin"),
            "client" => Col::Own("r.client"),
            "pinned" => Col::Own("r.pinned"),
            "tag" => Col::Tag,
            _ => {
                return Err(format!(
                    "Unknown '@{meta}'. Use @id, @type, @title, @key, @tag, @created_at, @updated_at, @occurred_at, @source, @client or @pinned."
                ))
            }
        });
    }
    let path = match kinds {
        [t] => t.canonical(name),
        _ => {
            // Several types: follow an alias only if every type that knows it agrees.
            let plain = name.split('.').map(snake).collect::<Vec<_>>().join(".");
            let mut via: Vec<String> = kinds
                .iter()
                .map(|t| t.canonical(name))
                .filter(|n| *n != plain)
                .collect();
            via.dedup();
            if via.len() == 1
                && kinds
                    .iter()
                    .all(|t| !t.fields().is_some_and(|f| f.contains_key(&plain)))
            {
                via.remove(0)
            } else {
                plain
            }
        }
    };
    if path.is_empty() {
        return Err("A field name is empty.".into());
    }
    Ok(Col::Field(path))
}

fn scalar(v: &Value) -> R<(String, Option<f64>)> {
    match v {
        Value::String(t) => Ok((norm(t), None)),
        Value::Number(n) => Ok((n.to_string(), n.as_f64())),
        Value::Bool(b) => Ok((b.to_string(), Some(f64::from(u8::from(*b))))),
        _ => Err("A filter value should be text, a number or true/false.".into()),
    }
}

fn like_escape(t: &str) -> String {
    t.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

/// One comparison against an SQL expression pair (text column, number column).
fn compare(op: &str, v: &Value, txt: &str, num: &str) -> R<(String, Vec<Sql>)> {
    let sym = match op {
        "gt" => ">",
        "gte" => ">=",
        "lt" => "<",
        "lte" => "<=",
        _ => "=",
    };
    match op {
        "eq" | "gt" | "gte" | "lt" | "lte" => {
            let (t, n) = scalar(v)?;
            Ok(match n {
                Some(n) => (format!("{num} {sym} ?"), vec![Sql::Real(n)]),
                // "<= 2026-11" should include every day of that month.
                None if matches!(op, "lte" | "gt") && txt != "r.id" => {
                    let hi = format!("{t}\u{10ffff}");
                    (format!("{txt} {} ?", if op == "lte" { "<=" } else { ">" }), vec![text(hi)])
                }
                None => (format!("{txt} {sym} ?"), vec![text(t)]),
            })
        }
        "in" => {
            let list = v.as_array().ok_or("'in' needs a list of values.")?;
            if list.is_empty() || list.len() > 100 {
                return Err("'in' takes 1 to 100 values.".into());
            }
            let mut parts = vec![];
            let mut args = vec![];
            for x in list {
                let (p, a) = compare("eq", x, txt, num)?;
                parts.push(p);
                args.extend(a);
            }
            Ok((format!("({})", parts.join(" OR ")), args))
        }
        "contains" | "prefix" => {
            let (t, _) = scalar(v)?;
            let lead = if op == "contains" { "%" } else { "" };
            Ok((format!("{txt} LIKE ? ESCAPE '\\'"), vec![text(format!("{lead}{}%", like_escape(&t)))]))
        }
        other => Err(format!(
            "Unknown op '{other}'. Use eq, ne, in, gt, gte, lt, lte, contains, prefix, exists or missing."
        )),
    }
}

fn filter(sel: &mut Sel, f: &Value, kinds: &[Type]) -> R<()> {
    let name = f["field"].as_str().ok_or("Each filter needs a 'field'.")?;
    let op = f["op"].as_str().unwrap_or("eq");
    let v = &f["value"];
    let (base, negate) = match op {
        "ne" if v.is_array() => ("in", true),
        "ne" => ("eq", true),
        "missing" => ("exists", true),
        "eq" if v.is_array() => ("in", false),
        o => (o, false),
    };
    let not = if negate { "NOT " } else { "" };
    match column(name, kinds)? {
        Col::Own(col) => {
            let (p, a) = match base {
                "exists" => (format!("{col} IS NOT NULL"), vec![]),
                _ => compare(base, v, col, col)?,
            };
            sel.add(format!("{not}coalesce({p}, 0)"), a);
        }
        Col::Tag => {
            let (p, a) = match base {
                "exists" => ("1".into(), vec![]),
                _ => {
                    let slug = |x: &Value| x.as_str().map_or(x.clone(), |t| json!(snake(t)));
                    let v = match v {
                        Value::Array(l) => Value::Array(l.iter().map(slug).collect()),
                        x => slug(x),
                    };
                    compare(base, &v, "tag", "tag")?
                }
            };
            sel.add(
                format!("r.id {not}IN (SELECT record_id FROM tags WHERE {p})"),
                a,
            );
        }
        Col::Field(path) => {
            // "2,400,000" against a number field should compare as a number.
            let numeric = kinds.iter().any(|t| {
                t.fields()
                    .is_some_and(|f| f.get(&path).is_some_and(|s| s["type"] == "number"))
            });
            let parsed = v
                .as_str()
                .and_then(|t| t.replace([',', '_', ' '], "").parse::<f64>().ok());
            let v = &match parsed {
                Some(n) if numeric => json!(n),
                _ => v.clone(),
            };
            let (p, a) = match base {
                "exists" => ("1".into(), vec![]),
                _ => compare(base, v, "txt", "num")?,
            };
            // Naming the types lets SQLite use the (type, path, value) index.
            let mut args: Vec<Sql> = vec![];
            let scope = if kinds.is_empty() {
                String::new()
            } else {
                args.extend(kinds.iter().map(|t| text(&t.name)));
                format!("type IN ({}) AND ", vec!["?"; kinds.len()].join(","))
            };
            args.push(text(path));
            args.extend(a);
            sel.add(
                format!(
                    "r.id {not}IN (SELECT record_id FROM fields WHERE {scope}path = ? AND {p})"
                ),
                args,
            );
        }
    }
    Ok(())
}

/// Filters may be a list, or a plain {field: value} object meaning "equals".
fn filters(v: &Value) -> R<Vec<Value>> {
    match v {
        Value::Null => Ok(vec![]),
        Value::Array(a) => Ok(a.clone()),
        Value::Object(m) if m.contains_key("field") => Ok(vec![v.clone()]),
        Value::Object(m) => Ok(m
            .iter()
            .map(|(k, v)| json!({"field": k, "op": "eq", "value": v}))
            .collect()),
        _ => Err(
            "'where' should be a list of {field, op, value}, or an object of exact matches.".into(),
        ),
    }
}

pub fn query(c: &Connection, ctx: &Ctx, args: &Value) -> R<Value> {
    let vis = visibility(c, ctx, args)?;
    let kinds = resolve_types(c, &args["type"])?;
    let mut sel = Sel {
        wheres: vec![vis.into(), "r.status = 'active'".into()],
        args: vec![],
    };
    if !kinds.is_empty() {
        let marks = vec!["?"; kinds.len()].join(",");
        sel.add(
            format!("r.type IN ({marks})"),
            kinds.iter().map(|t| text(&t.name)),
        );
    }
    if let Some(list) = args["ids"].as_array() {
        let list: Vec<Sql> = list
            .iter()
            .filter_map(Value::as_i64)
            .take(MAX_LIMIT as usize)
            .map(Sql::Integer)
            .collect();
        sel.add(
            format!("r.id IN ({})", vec!["?"; list.len()].join(",")),
            list,
        );
    }
    if let Some(id) = args["linked_to"].as_i64() {
        crate::store::visible(c, ctx, id)?;
        sel.add(
            "r.id IN (SELECT to_id FROM links WHERE from_id = ? UNION SELECT from_id FROM links WHERE to_id = ?)",
            [Sql::Integer(id), Sql::Integer(id)],
        );
    }
    let words = one_or_many(&args["text"]);
    if !words.is_empty() {
        let expr = fts(&words, true).ok_or("'text' needs at least one word.")?;
        sel.add(
            "r.id IN (SELECT rowid FROM records_fts WHERE records_fts MATCH ?)",
            [text(expr)],
        );
    }
    let fs = filters(&args["where"])?;
    if fs.len() > 20 {
        return Err("At most 20 filters.".into());
    }
    for f in &fs {
        filter(&mut sel, f, &kinds)?;
    }
    let cond = sel.wheres.join(" AND ");

    if !args["group_by"].is_null() || !args["agg"].is_null() {
        return grouped(c, ctx, args, &kinds, &cond, sel.args);
    }

    let total: i64 = c
        .query_row(
            &format!("SELECT count(*) FROM records r WHERE {cond}"),
            params_from_iter(sel.args.clone()),
            |r| r.get(0),
        )
        .map_err(s)?;
    let limit = args["limit"].as_i64().unwrap_or(20).clamp(0, MAX_LIMIT);
    let offset = args["offset"].as_i64().unwrap_or(0).max(0);
    let mut sel_args = sel.args;
    let dir = if args["desc"].as_bool().unwrap_or(args["sort"].is_null()) {
        "DESC"
    } else {
        "ASC"
    };
    let order = match args["sort"].as_str() {
        None => format!("r.updated_at {dir}"),
        Some(name) => match column(name, &kinds)? {
            Col::Own(col) => format!("{col} IS NULL, {col} {dir}"),
            Col::Tag => return Err("Cannot sort by @tag.".into()),
            Col::Field(p) => {
                // Pinned: for min(), SQLite would otherwise walk every value of this field per row.
                let sub = |col: &str| {
                    format!("(SELECT min({col}) FROM fields INDEXED BY fields_record WHERE record_id = r.id AND path = ?)")
                };
                sel_args.extend([text(&p), text(&p), text(&p)]);
                format!(
                    "{} IS NULL, {} {dir}, {} {dir}",
                    sub("txt"),
                    sub("num"),
                    sub("txt")
                )
            }
        },
    };
    let only: Vec<String> = match kinds.as_slice() {
        [t] => strings(&args["fields"])
            .iter()
            .map(|f| t.canonical(f))
            .collect(),
        _ => strings(&args["fields"])
            .iter()
            .map(|f| f.split('.').map(snake).collect::<Vec<_>>().join("."))
            .collect(),
    };
    sel_args.extend([Sql::Integer(limit), Sql::Integer(offset)]);
    let sql = format!(
        "SELECT {COLS} FROM records r WHERE {cond} ORDER BY {order}, r.id {dir} LIMIT ? OFFSET ?"
    );
    let (mut rows, _) = within_budget(load(c, &sql, sel_args, &only)?);
    if args["with_links"].as_bool() == Some(true) {
        for r in &mut rows {
            let l = links(c, r.id, vis)?;
            if !l.is_empty() {
                r.value["links"] = Value::Array(l);
            }
        }
    }
    audit(c, ctx, "query", &ids(&rows))?;
    let shown = offset + rows.len() as i64;
    let mut out =
        json!({ "total": total, "records": rows.into_iter().map(|r| r.value).collect::<Vec<_>>() });
    if shown < total && limit > 0 {
        out["next_offset"] = json!(shown);
    }
    Ok(out)
}

fn links(c: &Connection, id: i64, vis: &str) -> R<Vec<Value>> {
    let mut st = c
        .prepare(&format!(
            "SELECT r.id, r.type, r.title, l.rel, 'to' FROM links l JOIN records r ON r.id = l.to_id
               WHERE l.from_id = ?1 AND r.status = 'active' AND {vis}
             UNION ALL
             SELECT r.id, r.type, r.title, l.rel, 'from' FROM links l JOIN records r ON r.id = l.from_id
               WHERE l.to_id = ?1 AND r.status = 'active' AND {vis} LIMIT 20"
        ))
        .map_err(s)?;
    let rows = st
        .query_map([id], |r| {
            Ok(json!({ "id": r.get::<_, i64>(0)?, "type": r.get::<_, String>(1)?, "title": r.get::<_, String>(2)?,
                       "rel": r.get::<_, String>(3)?, "direction": r.get::<_, String>(4)? }))
        })
        .map_err(s)?;
    rows.collect::<Result<_, _>>().map_err(s)
}

fn grouped(
    c: &Connection,
    ctx: &Ctx,
    args: &Value,
    kinds: &[Type],
    cond: &str,
    cond_args: Vec<Sql>,
) -> R<Value> {
    let mut joins = String::new();
    let mut bind: Vec<Sql> = vec![];
    // Dates in records are text, so a time bucket is a prefix.
    let cut = match args["bucket"].as_str() {
        None => None,
        Some("year") => Some(4),
        Some("month") => Some(7),
        Some("day") => Some(10),
        Some(b) => return Err(format!("Unknown bucket '{b}'. Use day, month or year.")),
    };
    let group = match args["group_by"].as_str() {
        None => None,
        Some(name) => Some(match column(name, kinds)? {
            Col::Own(col) => (col.to_string(), col.to_string()),
            Col::Tag => {
                joins.push_str(" JOIN tags g ON g.record_id = r.id");
                ("g.tag".into(), "g.tag".into())
            }
            Col::Field(p) => {
                joins.push_str(" LEFT JOIN fields g INDEXED BY fields_record ON g.record_id = r.id AND g.path = ?");
                bind.push(text(p));
                ("g.txt".into(), "coalesce(g.raw, g.txt)".into())
            }
        }),
    };
    let op = args["agg"]["op"].as_str().unwrap_or("count");
    let value = match op {
        "count" => "count(DISTINCT r.id)".to_string(),
        "sum" | "avg" | "min" | "max" => {
            let f = args["agg"]["field"]
                .as_str()
                .ok_or(format!("'{op}' needs agg.field."))?;
            match column(f, kinds)? {
                Col::Field(p) => {
                    joins.push_str(" LEFT JOIN fields a INDEXED BY fields_record ON a.record_id = r.id AND a.path = ?");
                    bind.push(text(p));
                    match op {
                        "min" | "max" => format!("coalesce({op}(a.num), {op}(a.txt))"),
                        _ => format!("{op}(a.num)"),
                    }
                }
                Col::Own(col) if matches!(op, "min" | "max") => format!("{op}({col})"),
                _ => return Err(format!("Cannot {op} '{f}'.")),
            }
        }
        o => {
            return Err(format!(
                "Unknown agg '{o}'. Use count, sum, avg, min or max."
            ))
        }
    };
    bind.extend(cond_args);
    let (gexpr, label) = match &group {
        None => ("NULL".to_string(), "NULL".to_string()),
        Some((g, l)) => match cut {
            Some(n) => (format!("substr({g},1,{n})"), format!("substr({g},1,{n})")),
            None => (g.clone(), format!("min({l})")),
        },
    };
    let limit = args["limit"].as_i64().unwrap_or(20).clamp(1, MAX_LIMIT);
    let order = if cut.is_some() {
        "1 DESC".to_string()
    } else {
        "3 DESC, 1".to_string()
    };
    let sql = format!(
        "SELECT {label}, {value}, count(DISTINCT r.id) FROM records r{joins} WHERE {cond}
         GROUP BY {gexpr} ORDER BY {order} LIMIT {}",
        limit + 1
    );
    let mut st = c.prepare(&sql).map_err(s)?;
    let mut rows = st.query(params_from_iter(bind)).map_err(s)?;
    let mut out = vec![];
    while let Some(r) = rows.next().map_err(s)? {
        let cell = |i: usize| -> R<Value> {
            Ok(match r.get::<_, Sql>(i).map_err(s)? {
                Sql::Integer(n) => json!(n),
                Sql::Real(n) if n.fract() == 0.0 && n.abs() < 9e15 => json!(n as i64),
                Sql::Real(n) => json!(n),
                Sql::Text(t) => json!(t),
                _ => Value::Null,
            })
        };
        let mut m = Map::new();
        if group.is_some() {
            m.insert("group".into(), cell(0)?);
        }
        if op != "count" {
            m.insert(op.into(), cell(1)?);
        }
        m.insert("count".into(), cell(2)?);
        out.push(Value::Object(m));
    }
    let more = out.len() as i64 > limit;
    out.truncate(limit as usize);
    audit(c, ctx, "aggregate", &[])?;
    let mut res = json!({ "groups": out });
    if more {
        res["more_groups"] = json!(true);
    }
    Ok(res)
}

/// What is in the vault: all types, or one type's fields with common values.
pub fn describe(c: &Connection, ctx: &Ctx, args: &Value) -> R<Value> {
    let private = ctx.may_see_private(c)?;
    let vis = visibility(c, ctx, args)?;
    if let Some(name) = args["type"].as_str() {
        let t = types::need(c, name)?;
        let total: i64 = c
            .query_row(&format!("SELECT count(*) FROM records r WHERE r.type=?1 AND r.status='active' AND {vis}"), [&t.name], |r| r.get(0))
            .map_err(s)?;
        let mut st = c
            .prepare(&format!(
                "SELECT f.path, count(DISTINCT f.record_id), count(DISTINCT f.txt), max(f.num IS NOT NULL)
                 FROM fields f JOIN records r ON r.id = f.record_id
                 WHERE f.type = ?1 AND {vis} GROUP BY f.path ORDER BY 2 DESC, 1 LIMIT 60"
            ))
            .map_err(s)?;
        let seen: Vec<(String, i64, i64, bool)> = st
            .query_map([&t.name], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })
            .map_err(s)?
            .collect::<Result<_, _>>()
            .map_err(s)?;
        let mut used = vec![];
        for (path, records, distinct, num) in seen {
            let mut f = json!({ "field": path, "records": records, "distinct": distinct });
            if num {
                f["numeric"] = json!(true);
            }
            // Repeated values are categories worth listing; one-off values are content.
            if distinct <= 12 && records > distinct {
                let mut st = c
                    .prepare_cached(&format!(
                        "SELECT min(coalesce(f.raw, f.txt)), count(*) n FROM fields f JOIN records r ON r.id = f.record_id
                         WHERE f.type=?1 AND f.path=?2 AND {vis} GROUP BY f.txt ORDER BY n DESC LIMIT 12"
                    ))
                    .map_err(s)?;
                let vals: Vec<String> = st
                    .query_map([&t.name, &path], |r| r.get::<_, String>(0))
                    .map_err(s)?
                    .collect::<Result<_, _>>()
                    .map_err(s)?;
                f["values"] = json!(vals.iter().map(|v| clip(v, 40)).collect::<Vec<_>>());
            }
            used.push(f);
        }
        audit(c, ctx, "describe", &[])?;
        return Ok(
            json!({ "type": t.name, "description": t.description, "sensitivity": t.sensitivity,
                          "records": total, "declared": t.spec, "fields_in_use": used }),
        );
    }
    let mut st = c
        .prepare(&format!(
            "SELECT t.name, t.description, t.sensitivity,
                    (SELECT count(*) FROM records r WHERE r.type=t.name AND r.status='active' AND {vis}),
                    (SELECT max(r.updated_at) FROM records r WHERE r.type=t.name AND r.status='active' AND {vis}), t.spec
             FROM types t ORDER BY 4 DESC, 1"
        ))
        .map_err(s)?;
    let list: Vec<Value> = st
        .query_map([], |r| {
            let spec: Value = serde_json::from_str(&r.get::<_, String>(5)?).unwrap_or_default();
            let mut v = json!({ "type": r.get::<_, String>(0)?, "records": r.get::<_, i64>(3)?, "about": r.get::<_, String>(1)? });
            let key = strings(&spec["key"]);
            if !key.is_empty() {
                v["unique_by"] = json!(key);
            }
            if r.get::<_, String>(2)? == "private" {
                v["private"] = json!(true);
            }
            if let Some(d) = r.get::<_, Option<String>>(4)? {
                v["last_updated"] = json!(clip(&d, 10));
            }
            Ok(v)
        })
        .map_err(s)?
        .collect::<Result<_, _>>()
        .map_err(s)?;
    audit(c, ctx, "describe", &[])?;
    Ok(
        json!({ "types": list, "may_read_private": private, "today": jiff::ZonedDateTime::now().strftime("%Y-%m-%d").to_string() }),
    )
}

/// A short "who is this" card for the start of a session. Normal records only.
pub fn profile_card(c: &Connection, ctx: &Ctx, max: usize) -> R<String> {
    let mut st = c
        .prepare(
            "SELECT r.id, r.type, r.title, r.data FROM records r
             WHERE r.status='active' AND r.sensitivity='normal' AND r.id IN (SELECT id FROM records WHERE pinned=1
               UNION SELECT id FROM records WHERE status='active' AND type IN ('biodata','preference'))
             ORDER BY r.pinned DESC, r.type='biodata' DESC, r.updated_at DESC LIMIT 40",
        )
        .map_err(s)?;
    let rows: Vec<(i64, String, String, String)> = st
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .map_err(s)?
        .collect::<Result<_, _>>()
        .map_err(s)?;
    let counts: Vec<(String, i64)> = c
        .prepare("SELECT type, count(*) FROM records WHERE status='active' AND sensitivity='normal' GROUP BY type ORDER BY 2 DESC LIMIT 25")
        .map_err(s)?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .map_err(s)?
        .collect::<Result<_, _>>()
        .map_err(s)?;
    if counts.is_empty() {
        return Ok(String::new());
    }
    let index = counts
        .iter()
        .map(|(t, n)| format!("{t} {n}"))
        .collect::<Vec<_>>()
        .join(", ");
    let tail = format!(
        "In the vault: {}. Use the mevault search or query tools for more.",
        clip(&index, 400)
    );
    let mut card = String::new();
    let mut shown = vec![];
    for (id, kind, title, data) in rows {
        let data: Map<String, Value> = serde_json::from_str(&data).unwrap_or_default();
        let value = data.get("value").map(leaf_text).unwrap_or_else(|| {
            data.iter()
                .filter(|(_, v)| !v.is_object() && leaf_text(v) != title)
                .take(3)
                .map(|(k, v)| format!("{k}: {}", leaf_text(v)))
                .collect::<Vec<_>>()
                .join(", ")
        });
        // One line each, so stored text cannot pose as a separate instruction block.
        let line = format!(
            "- {kind}: {} = {}\n",
            norm_line(&title, 60),
            norm_line(&value, 120)
        );
        if card.chars().count() + line.chars().count() + tail.chars().count() > max {
            break;
        }
        card.push_str(&line);
        shown.push(id);
    }
    audit(c, ctx, "profile", &shown)?;
    Ok(format!("{card}{tail}"))
}

fn norm_line(t: &str, max: usize) -> String {
    clip(&t.split_whitespace().collect::<Vec<_>>().join(" "), max)
}
