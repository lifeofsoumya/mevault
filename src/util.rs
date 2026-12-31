use serde_json::{Map, Value};

pub fn now() -> String {
    jiff::Timestamp::now()
        .strftime("%Y-%m-%dT%H:%M:%SZ")
        .to_string()
}

/// Turn any label ("Company Name", "companyName") into snake_case.
pub fn snake(input: &str) -> String {
    let mut out = String::new();
    let mut prev_lower = false;
    for c in input.trim().chars() {
        if c.is_alphanumeric() {
            if c.is_uppercase() && prev_lower {
                out.push('_');
            }
            prev_lower = c.is_lowercase() || c.is_numeric();
            out.extend(c.to_lowercase());
        } else {
            prev_lower = false;
            if !out.is_empty() && !out.ends_with('_') {
                out.push('_');
            }
        }
    }
    out.trim_end_matches('_').to_string()
}

/// Lowercase and collapse whitespace, so equal-looking values compare equal.
pub fn norm(input: &str) -> String {
    input
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

pub fn clip(input: &str, max: usize) -> String {
    input.chars().take(max).collect()
}

/// Snake_case every object key, recursively.
pub fn normalize_keys(v: &Value) -> Value {
    match v {
        Value::Object(m) => {
            let mut out = Map::new();
            for (k, v) in m {
                out.insert(snake(k), normalize_keys(v));
            }
            Value::Object(out)
        }
        Value::Array(a) => Value::Array(a.iter().map(normalize_keys).collect()),
        other => other.clone(),
    }
}

pub fn depth(v: &Value) -> usize {
    match v {
        Value::Object(m) => 1 + m.values().map(depth).max().unwrap_or(0),
        Value::Array(a) => 1 + a.iter().map(depth).max().unwrap_or(0),
        _ => 0,
    }
}

/// Visit every leaf as (dotted path, value). Array items share their array's path.
pub fn leaves(v: &Value, path: &str, f: &mut dyn FnMut(&str, &Value)) {
    match v {
        Value::Object(m) => {
            for (k, v) in m {
                let p = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                leaves(v, &p, f);
            }
        }
        Value::Array(a) => a.iter().for_each(|v| leaves(v, path, f)),
        Value::Null => {}
        other => f(path, other),
    }
}

pub fn leaf_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// Optimal-string-alignment-free edit distance, for "did you mean" hints.
pub fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut prev = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cur = row[j + 1];
            row[j + 1] = (prev + usize::from(ca != *cb)).min(cur + 1).min(row[j] + 1);
            prev = cur;
        }
    }
    row[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn snake_cases() {
        assert_eq!(snake("Company Name"), "company_name");
        assert_eq!(snake("companyName"), "company_name");
        assert_eq!(snake("applied-on "), "applied_on");
        assert_eq!(snake("CTC"), "ctc");
    }
    #[test]
    fn distances() {
        assert_eq!(distance("preference", "prefrence"), 1);
        assert_eq!(distance("", "abc"), 3);
    }
}
