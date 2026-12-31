//! Record types. A type is a hint, not a cage: it names the usual fields, their
//! aliases and what makes a record unique. Extra fields are always allowed.

use std::sync::OnceLock;

use regex_lite::Regex;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Map, Value};

use crate::util::{distance, now, snake};
use crate::{s, R};

#[derive(Clone, Debug)]
pub struct Type {
    pub name: String,
    pub description: String,
    pub sensitivity: String,
    /// {aliases:[..], key:[fields], title:field, fields:{name:{type,values,aliases}}}
    pub spec: Value,
}

impl Type {
    pub fn key_fields(&self) -> Vec<String> {
        strings(&self.spec["key"])
    }
    pub fn aliases(&self) -> Vec<String> {
        strings(&self.spec["aliases"])
    }
    pub fn fields(&self) -> Option<&Map<String, Value>> {
        self.spec["fields"].as_object()
    }
    /// The canonical name for a field, following aliases.
    pub fn canonical(&self, field: &str) -> String {
        let f = field.split('.').map(snake).collect::<Vec<_>>().join(".");
        if let Some(fields) = self.fields() {
            if !fields.contains_key(&f) {
                for (name, spec) in fields {
                    if strings(&spec["aliases"]).contains(&f) {
                        return name.clone();
                    }
                }
            }
        }
        f
    }

    /// Canonicalise names and check the values of declared fields.
    pub fn apply(&self, data: &Map<String, Value>) -> R<Map<String, Value>> {
        let mut out = Map::new();
        for (k, v) in data {
            let name = self.canonical(k);
            if name.is_empty() {
                return Err("A field has an empty name.".into());
            }
            if name != *k && data.contains_key(&name) {
                return Err(format!(
                    "'{k}' is another name for '{name}'; send only '{name}'."
                ));
            }
            let v = match self.fields().and_then(|f| f.get(&name)) {
                Some(spec) => coerce(&name, v, spec)?,
                None => v.clone(),
            };
            out.insert(name, v);
        }
        Ok(out)
    }
}

pub fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

/// YYYY-MM-DD, YYYY-MM, YYYY, or an RFC 3339 timestamp with its offset.
pub fn valid_date(t: &str) -> bool {
    static SHAPE: OnceLock<Regex> = OnceLock::new();
    let shape = SHAPE.get_or_init(|| {
        Regex::new(
            r"^[0-9]{4}(-[0-9]{2}(-[0-9]{2}([Tt ][0-9]{2}:[0-9]{2}:[0-9]{2}(\.[0-9]{1,9})?([Zz]|[+-][0-9]{2}:[0-9]{2}))?)?)?$",
        )
        .expect("valid pattern")
    });
    // The shape is plain ASCII, so the length alone tells the forms apart.
    shape.is_match(t)
        && match t.len() {
            4 => true,
            7 => format!("{t}-01").parse::<jiff::civil::Date>().is_ok(),
            10 => t.parse::<jiff::civil::Date>().is_ok(),
            _ => t.parse::<jiff::Timestamp>().is_ok(),
        }
}

fn coerce(name: &str, v: &Value, spec: &Value) -> R<Value> {
    if v.is_null() {
        return Ok(Value::Null); // null removes the field
    }
    if let Some(a) = v.as_array() {
        return a
            .iter()
            .map(|x| coerce(name, x, spec))
            .collect::<R<Vec<_>>>()
            .map(Value::Array);
    }
    match spec["type"].as_str().unwrap_or("text") {
        "number" => match v {
            Value::Number(_) => Ok(v.clone()),
            Value::String(t) => {
                let clean: String = t
                    .chars()
                    .filter(|c| !matches!(c, ',' | '_' | ' '))
                    .collect();
                clean
                    .parse::<f64>()
                    .ok()
                    .and_then(|n| {
                        if n.fract() == 0.0 && n.abs() < 9e15 {
                            Some(json!(n as i64))
                        } else {
                            serde_json::Number::from_f64(n).map(Value::Number)
                        }
                    })
                    .ok_or(format!("'{name}' should be a number, got '{t}'."))
            }
            _ => Err(format!("'{name}' should be a number.")),
        },
        "date" => match v.as_str() {
            Some(t) if valid_date(t.trim()) => Ok(json!(t.trim())),
            _ => Err(format!(
                "'{name}' should be a date: YYYY-MM-DD, YYYY-MM or YYYY."
            )),
        },
        "bool" => match v {
            Value::Bool(_) => Ok(v.clone()),
            Value::String(t) if matches!(t.to_lowercase().as_str(), "true" | "yes") => {
                Ok(json!(true))
            }
            Value::String(t) if matches!(t.to_lowercase().as_str(), "false" | "no") => {
                Ok(json!(false))
            }
            _ => Err(format!("'{name}' should be true or false.")),
        },
        "enum" => {
            let allowed = strings(&spec["values"]);
            let got = snake(v.as_str().unwrap_or(""));
            allowed
                .iter()
                .find(|a| snake(a) == got)
                .map(|a| json!(a))
                .ok_or(format!(
                    "'{name}' should be one of: {}.",
                    allowed.join(", ")
                ))
        }
        _ => Ok(v.clone()),
    }
}

fn read(r: &rusqlite::Row<'_>) -> rusqlite::Result<Type> {
    let spec: String = r.get(3)?;
    Ok(Type {
        name: r.get(0)?,
        description: r.get(1)?,
        sensitivity: r.get(2)?,
        spec: serde_json::from_str(&spec).unwrap_or(json!({})),
    })
}

pub fn all(c: &Connection) -> R<Vec<Type>> {
    let mut st = c
        .prepare_cached("SELECT name, description, sensitivity, spec FROM types ORDER BY name")
        .map_err(s)?;
    let rows = st.query_map([], read).map_err(s)?;
    rows.collect::<Result<_, _>>().map_err(s)
}

/// Find a type by name or alias.
pub fn find(c: &Connection, name: &str) -> R<Option<Type>> {
    let name = snake(name);
    let direct = c
        .prepare_cached("SELECT name, description, sensitivity, spec FROM types WHERE name = ?1")
        .map_err(s)?
        .query_row([&name], read)
        .optional()
        .map_err(s)?;
    if direct.is_some() {
        return Ok(direct);
    }
    Ok(all(c)?.into_iter().find(|t| t.aliases().contains(&name)))
}

pub fn need(c: &Connection, name: &str) -> R<Type> {
    find(c, name)?.ok_or_else(|| {
        let hint = similar(c, &snake(name))
            .map(|n| format!(" Did you mean '{n}'?"))
            .unwrap_or_default();
        format!(
            "There is no type '{}'.{hint} Call describe to see all types.",
            snake(name)
        )
    })
}

fn similar(c: &Connection, name: &str) -> Option<String> {
    let types = all(c).ok()?;
    let close = |n: &str| {
        distance(n, name) <= if name.len() > 6 { 2 } else { 1 }
            || format!("{n}s") == name
            || format!("{name}s") == n
    };
    types
        .iter()
        .find(|t| close(&t.name) || t.aliases().iter().any(|a| close(a)))
        .map(|t| t.name.clone())
}

/// For saving: an unknown type is created on the spot unless it looks like a typo.
pub fn find_or_create(c: &Connection, name: &str, client: &str) -> R<Type> {
    if let Some(t) = find(c, name)? {
        return Ok(t);
    }
    let n = snake(name);
    if n.is_empty() || n.len() > 40 {
        return Err("A type name should be 1 to 40 characters, like 'job_application'.".into());
    }
    if let Some(near) = similar(c, &n) {
        return Err(format!(
            "There is no type '{n}', but '{near}' exists. Use '{near}', or call define_type to make '{n}' separately."
        ));
    }
    define(c, &json!({ "name": n }), client)
}

/// Create a type, or add fields, aliases and a description to an existing one.
pub fn define(c: &Connection, def: &Value, client: &str) -> R<Type> {
    let name = snake(def["name"].as_str().unwrap_or(""));
    if name.is_empty() || name.len() > 40 {
        return Err("A type needs a name of 1 to 40 characters.".into());
    }
    let existing = find(c, &name)?;
    let name = existing.as_ref().map_or(name, |t| t.name.clone());
    let mut spec = existing
        .as_ref()
        .and_then(|t| t.spec.as_object().cloned())
        .unwrap_or_default();

    let mut aliases = strings(spec.get("aliases").unwrap_or(&Value::Null));
    for a in strings(&def["aliases"]).iter().map(|a| snake(a)) {
        if let Some(other) = find(c, &a)? {
            if other.name != name {
                return Err(format!("'{a}' already names the type '{}'.", other.name));
            }
        }
        if !aliases.contains(&a) && a != name && !a.is_empty() {
            aliases.push(a);
        }
    }
    if !aliases.is_empty() {
        spec.insert("aliases".into(), json!(aliases));
    }

    if let Some(new) = def["fields"].as_object() {
        let mut fields = spec
            .get("fields")
            .and_then(|f| f.as_object().cloned())
            .unwrap_or_default();
        for (f, fs) in new {
            let fs = match fs {
                Value::String(t) => json!({ "type": t }),
                Value::Object(_) => fs.clone(),
                _ => return Err(format!("Field '{f}' should be a type name or an object.")),
            };
            let kind = fs["type"].as_str().unwrap_or("text");
            if !matches!(kind, "text" | "number" | "date" | "bool" | "enum") {
                return Err(format!(
                    "Field '{f}' has unknown type '{kind}'. Use text, number, date, bool or enum."
                ));
            }
            if kind == "enum" && strings(&fs["values"]).is_empty() {
                return Err(format!("Enum field '{f}' needs values."));
            }
            let mut clean = Map::from_iter([("type".to_string(), json!(kind))]);
            if kind == "enum" {
                clean.insert("values".into(), json!(strings(&fs["values"])));
            }
            let al: Vec<String> = strings(&fs["aliases"]).iter().map(|a| snake(a)).collect();
            if !al.is_empty() {
                clean.insert("aliases".into(), json!(al));
            }
            fields.insert(snake(f), Value::Object(clean));
        }
        if fields.len() > 100 {
            return Err("A type can declare at most 100 fields.".into());
        }
        spec.insert("fields".into(), Value::Object(fields));
    }

    if def["key"].is_array() {
        let key: Vec<String> = strings(&def["key"]).iter().map(|k| snake(k)).collect();
        let changed = existing.as_ref().is_some_and(|t| t.key_fields() != key);
        if changed {
            let n: i64 = c
                .query_row(
                    "SELECT count(*) FROM records WHERE type = ?1",
                    [&name],
                    |r| r.get(0),
                )
                .map_err(s)?;
            if n > 0 {
                return Err(format!(
                    "'{name}' already has records, so its key fields cannot change."
                ));
            }
        }
        spec.insert("key".into(), json!(key));
    }
    if let Some(t) = def["title"].as_str() {
        spec.insert("title".into(), json!(snake(t)));
    }

    let old = existing
        .as_ref()
        .map_or("normal", |t| t.sensitivity.as_str());
    let asked = def["sensitivity"].as_str().unwrap_or(old);
    if !matches!(asked, "normal" | "private") {
        return Err("A type's sensitivity is normal or private.".into());
    }
    // A type can become more private this way, never less.
    let sens = if old == "private" { "private" } else { asked };
    let desc = def["description"]
        .as_str()
        .map(|d| crate::util::clip(d, 300))
        .or_else(|| existing.as_ref().map(|t| t.description.clone()))
        .unwrap_or_default();
    c.execute(
        "INSERT INTO types(name, description, spec, sensitivity, created_by, created_at)
         VALUES (?1,?2,?3,?4,?5,?6)
         ON CONFLICT(name) DO UPDATE SET description = ?2, spec = ?3, sensitivity = ?4",
        params![
            name,
            desc,
            Value::Object(spec).to_string(),
            sens,
            client,
            now()
        ],
    )
    .map_err(s)?;
    need(c, &name)
}

pub fn seed(c: &Connection) -> R<()> {
    let d = || json!("date");
    let e = |v: &[&str]| json!({"type": "enum", "values": v});
    for t in [
        json!({"name":"biodata","description":"Core facts about the user, one per topic: full name, birthday, city, role.","aliases":["bio","about_me","profile","personal_info"],"key":["topic"],"title":"topic","fields":{"topic":"text","value":"text"}}),
        json!({"name":"preference","description":"How the user wants things done: tools, style, communication, food, travel.","aliases":["pref","setting"],"key":["topic"],"title":"topic","fields":{"topic":"text","value":"text","area":"text","strength":e(&["must","strong","mild"])}}),
        json!({"name":"like","description":"Things the user likes or dislikes: music, food, brands, places, films.","aliases":["liked_thing","favorite","favourite","dislike"],"key":["item"],"title":"item","fields":{"item":"text","category":"text","sentiment":e(&["love","like","neutral","dislike","hate"])}}),
        json!({"name":"job_application","description":"A job the user applied to, and where it stands.","aliases":["job","application","applied_job"],"key":["company","role"],"fields":{
            "company":{"type":"text","aliases":["employer","firm","organization","organisation"]},
            "role":{"type":"text","aliases":["position","job_title"]},
            "status":e(&["saved","applied","screening","interview","offer","accepted","rejected","withdrawn","ghosted"]),
            "applied_on":{"type":"date","aliases":["date_applied","applied_date","applied_at"]},
            "next_step":"text","next_date":d(),"location":"text","remote":"bool",
            "salary_min":"number","salary_max":"number","currency":"text","source":"text",
            "url":{"type":"text","aliases":["link","job_url"]},"contact":"text"}}),
        json!({"name":"experience","description":"Work history: one per job held.","aliases":["work_experience","employment"],"key":["company","role"],"fields":{"company":{"type":"text","aliases":["employer"]},"role":{"type":"text","aliases":["position"]},"start":d(),"end":d(),"current":"bool"}}),
        json!({"name":"education","description":"Degrees, courses and certifications.","aliases":["degree","certification","course"],"key":["institution","program"],"fields":{"institution":{"type":"text","aliases":["school","college","university"]},"program":{"type":"text","aliases":["degree","course"]},"start":d(),"end":d(),"grade":"text"}}),
        json!({"name":"skill","description":"Skills and how strong they are.","aliases":["ability"],"key":["name"],"title":"name","fields":{"name":"text","level":e(&["learning","working","strong","expert"]),"years":"number"}}),
        json!({"name":"project","description":"Things the user is building or has built.","key":["name"],"title":"name","fields":{"name":"text","status":e(&["idea","active","paused","shipped","dropped"]),"path":"text","url":"text"}}),
        json!({"name":"person","description":"People the user knows. Use 'family' for family.","aliases":["contact","friend","colleague"],"key":["name"],"title":"name","fields":{"name":"text","relation":"text","company":"text","birthday":d(),"email":"text","phone":"text"}}),
        json!({"name":"family","description":"Family members and family facts.","aliases":["family_member","relative"],"sensitivity":"private","key":["name"],"title":"name","fields":{"name":"text","relation":"text","birthday":d()}}),
        json!({"name":"health","description":"Health facts, medication, measurements.","aliases":["medical"],"sensitivity":"private","fields":{"topic":"text","value":"text","date":d()}}),
        json!({"name":"document","description":"Where a document is and when it expires. Never its number.","aliases":["id_document","paperwork"],"sensitivity":"private","key":["name"],"title":"name","fields":{"name":"text","kind":"text","location":"text","issued":d(),"expires":d()}}),
        json!({"name":"goal","description":"What the user wants to achieve.","aliases":["target","aim"],"key":["name"],"title":"name","fields":{"name":"text","status":e(&["active","done","paused","dropped"]),"due":d(),"area":"text"}}),
        json!({"name":"decision","description":"A choice the user made, and why.","fields":{"choice":"text","why":"text","date":d(),"area":"text"}}),
        json!({"name":"event","description":"Something that happened or will happen.","aliases":["milestone","appointment"],"fields":{"date":d(),"place":"text","kind":"text"}}),
        json!({"name":"note","description":"Anything important that fits no other type.","aliases":["memo","fact","memory"],"fields":{"text":"text","area":"text"}}),
    ] {
        define(c, &t, "mevault")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::valid_date;

    #[test]
    fn dates() {
        for yes in [
            "2024",
            "2024-02",
            "2024-02-29",
            "2024-02-29T12:34:56Z",
            "2024-02-29t12:34:56z",
            "2024-02-29 12:34:56+05:30",
            "2024-02-29T12:34:56.123-08:00",
        ] {
            assert!(valid_date(yes), "{yes}");
        }
        for no in [
            "",
            "24",
            "2024-13",
            "2023-02-29",
            "2024-2-9",
            "2024-02-30T12:34:56Z",
            "2024-02-29T25:00:00Z",
            "2024-02-29T12:34:56",
            "2024-02-29T12:34:56Z[UTC]",
            "2024-02-29T12:34:56Ztail",
            "2024-02-29T12:34:56+0\u{e9}1",
            "\u{e9}\u{e9}",
            "next week",
        ] {
            assert!(!valid_date(no), "{no}");
        }
    }
}
