//! Refuse to store secrets: passwords, keys, card numbers, government IDs.
//! These belong in a password manager. This catches accidents, not intent.

use std::sync::OnceLock;

use regex_lite::Regex;
use serde_json::Value;

use crate::util::{leaf_text, leaves, snake};

const SECRET_FIELDS: &[&str] = &[
    "password",
    "passwd",
    "passcode",
    "passphrase",
    "pin",
    "otp",
    "cvv",
    "cvc",
    "secret",
    "client_secret",
    "api_key",
    "apikey",
    "access_key",
    "secret_key",
    "private_key",
    "token",
    "access_token",
    "refresh_token",
    "auth_token",
    "bearer_token",
    "seed_phrase",
    "recovery_phrase",
    "mnemonic",
    "card_number",
    "account_number",
    "bank_account",
    "aadhaar",
    "aadhar",
    "aadhaar_number",
    "pan",
    "pan_number",
    "pan_card",
    "passport_number",
    "passport_no",
    "ssn",
    "social_security_number",
    "upi_pin",
    "licence_number",
    "license_number",
    "voter_id",
];

/// Names that mean "secret" at the end of a longer name: "db_password".
const SECRET_ENDINGS: &[&str] = &[
    "password",
    "passwd",
    "passcode",
    "passphrase",
    "api_key",
    "access_key",
    "secret_key",
    "private_key",
    "client_secret",
    "token",
    "cvv",
    "otp",
    "atm_pin",
    "upi_pin",
    "card_number",
    "account_number",
    "aadhaar_number",
    "aadhar_number",
    "pan_number",
    "passport_number",
    "seed_phrase",
    "recovery_phrase",
];

fn secret_name(n: &str) -> bool {
    SECRET_FIELDS.contains(&n)
        || SECRET_ENDINGS
            .iter()
            .any(|e| n.strip_suffix(e).is_some_and(|rest| rest.ends_with('_')))
}

/// A short label used as a value, like topic: "wifi password".
fn secret_label(value: &str) -> bool {
    value.len() <= 40
        && !value.contains(['.', '?'])
        && SECRET_ENDINGS.iter().any(|e| {
            let n = snake(value);
            n == *e || n.strip_suffix(e).is_some_and(|rest| rest.ends_with('_'))
        })
}

fn patterns() -> &'static [(&'static str, Regex)] {
    static P: OnceLock<Vec<(&'static str, Regex)>> = OnceLock::new();
    P.get_or_init(|| {
        [
            ("a private key", r"-----BEGIN [A-Z ]*PRIVATE KEY-----"),
            ("an API key", r"\b(sk|pk|rk)[-_](live|test|proj|ant|or)[-_A-Za-z0-9]{12,}"),
            ("an API key", r"\bsk-[A-Za-z0-9]{20,}"),
            ("a GitHub token", r"\b(gh[pousr]_[A-Za-z0-9]{30,}|github_pat_[A-Za-z0-9_]{30,})"),
            ("an AWS key", r"\b(AKIA|ASIA)[A-Z0-9]{16}\b"),
            ("a Google API key", r"\bAIza[A-Za-z0-9_-]{35}"),
            ("a Slack token", r"\bxox[abeoprs]-[A-Za-z0-9-]{10,}"),
            ("a signed token", r"\beyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}"),
            ("a password", r"(?i)\b(password|passwd|passcode|pass ?phrase|upi pin|atm pin|cvv|otp)\s*(is|:|=)\s*\S+"),
            ("a login inside a URL", r"[a-z][a-z0-9+.-]*://[^/\s:@]+:[^/\s@]+@"),
            ("a PAN number", r"\b[A-Z]{3}[ABCFGHLJPT][A-Z][0-9]{4}[A-Z]\b"),
            ("a passport number", r"(?i)\bpassport\b[^0-9\n]{0,24}\b[A-Z][0-9]{7}\b"),
            ("a US social security number", r"\b[0-9]{3}-[0-9]{2}-[0-9]{4}\b"),
        ]
        .into_iter()
        .map(|(n, p)| (n, Regex::new(p).expect("valid pattern")))
        .collect()
    })
}

fn luhn(d: &[u8]) -> bool {
    let sum: u32 = d
        .iter()
        .rev()
        .enumerate()
        .map(|(i, &x)| {
            let x = x as u32;
            if i % 2 == 1 {
                if x * 2 > 9 {
                    x * 2 - 9
                } else {
                    x * 2
                }
            } else {
                x
            }
        })
        .sum();
    sum.is_multiple_of(10)
}

/// Aadhaar's check digit (Verhoeff).
fn verhoeff(d: &[u8]) -> bool {
    const D: [[u8; 10]; 10] = [
        [0, 1, 2, 3, 4, 5, 6, 7, 8, 9],
        [1, 2, 3, 4, 0, 6, 7, 8, 9, 5],
        [2, 3, 4, 0, 1, 7, 8, 9, 5, 6],
        [3, 4, 0, 1, 2, 8, 9, 5, 6, 7],
        [4, 0, 1, 2, 3, 9, 5, 6, 7, 8],
        [5, 9, 8, 7, 6, 0, 4, 3, 2, 1],
        [6, 5, 9, 8, 7, 1, 0, 4, 3, 2],
        [7, 6, 5, 9, 8, 2, 1, 0, 4, 3],
        [8, 7, 6, 5, 9, 3, 2, 1, 0, 4],
        [9, 8, 7, 6, 5, 4, 3, 2, 1, 0],
    ];
    const P: [[u8; 10]; 8] = [
        [0, 1, 2, 3, 4, 5, 6, 7, 8, 9],
        [1, 5, 7, 6, 2, 8, 3, 0, 9, 4],
        [5, 8, 0, 3, 7, 9, 6, 1, 4, 2],
        [8, 9, 1, 6, 0, 4, 3, 5, 2, 7],
        [9, 4, 5, 3, 1, 2, 6, 8, 7, 0],
        [4, 2, 8, 6, 5, 7, 3, 9, 0, 1],
        [2, 7, 9, 3, 8, 0, 6, 4, 1, 5],
        [7, 0, 4, 6, 9, 1, 3, 2, 5, 8],
    ];
    d.iter().rev().enumerate().fold(0u8, |c, (i, &x)| {
        D[c as usize][P[i % 8][x as usize] as usize]
    }) == 0
}

fn numbers(text: &str) -> Option<&'static str> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"\+?[0-9](?:[ -]?[0-9]){11,18}").expect("valid"));
    for m in re.find_iter(text) {
        let t = m.as_str();
        if t.starts_with('+') {
            continue; // an international phone number
        }
        let d: Vec<u8> = t
            .bytes()
            .filter(u8::is_ascii_digit)
            .map(|b| b - b'0')
            .collect();
        if (13..=19).contains(&d.len()) && (2..=6).contains(&d[0]) && luhn(&d) {
            return Some("a card number");
        }
        let phone = d.len() == 12 && d[0] == 9 && d[1] == 1 && d[2] >= 6 && !t.contains([' ', '-']);
        if d.len() == 12 && d[0] >= 2 && !phone && verhoeff(&d) {
            return Some("an Aadhaar number");
        }
    }
    None
}

pub fn in_text(text: &str) -> Option<&'static str> {
    patterns()
        .iter()
        .find(|(_, re)| re.is_match(text))
        .map(|(n, _)| *n)
        .or_else(|| numbers(text))
}

/// Name the kind of secret found anywhere in a save request, if any.
/// The value itself is never included in the message.
pub fn check(v: &Value) -> Result<(), String> {
    let mut found: Option<String> = None;
    leaves(v, "", &mut |path, leaf| {
        if found.is_some() || leaf.is_null() {
            return;
        }
        let last = snake(path.rsplit('.').next().unwrap_or(path));
        let value = leaf_text(leaf);
        if secret_name(&last) && !value.is_empty() && !leaf.is_boolean() {
            found = Some(format!("the field '{last}'"));
        } else if matches!(
            last.as_str(),
            "topic" | "title" | "name" | "item" | "key_text"
        ) && secret_label(&value)
        {
            found = Some(format!(
                "a record labelled '{}'",
                crate::util::clip(&value, 40)
            ));
        } else if let Some(kind) = in_text(&value) {
            found = Some(format!("what looks like {kind}"));
        }
    });
    // Field names can carry secrets too.
    let mut names = String::new();
    leaves(v, "", &mut |p, _| {
        names.push_str(p);
        names.push('\n');
    });
    if found.is_none() {
        found = names
            .lines()
            .find_map(in_text)
            .map(|k| format!("what looks like {k} in a field name"));
    }
    match found {
        None => Ok(()),
        Some(what) => Err(format!(
            "Not saved: this contains {what}. The vault does not hold passwords, keys, card numbers or ID numbers. Leave it out, and suggest a password manager."
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn catches_secrets() {
        for bad in [
            json!({"password":"x"}),
            json!({"a":{"api_key":"abc"}}),
            json!({"note":"my password is hunter2"}),
            json!({"n":"4111 1111 1111 1111"}),
            json!({"n":"AKIAIOSFODNN7EXAMPLE"}),
            json!({"n":"ABCPE1234F"}),
            json!({"n":"postgres://u:pw@host/db"}),
            json!({"n":["-----BEGIN RSA PRIVATE KEY-----"]}),
            json!({"n": 4111111111111111i64}),
            json!({"topic":"wifi password","value":"x"}),
            json!({"db_password":"x"}),
            json!({"title":"GitHub token"}),
            json!({"n":"my passport number is A1234567"}),
        ] {
            assert!(check(&bad).is_err(), "{bad}");
        }
        // A generated number with a valid Verhoeff digit.
        let base = [2u8, 3, 4, 5, 6, 7, 8, 9, 0, 1, 2];
        let full = (0..10)
            .map(|c| {
                let mut v = base.to_vec();
                v.push(c);
                v
            })
            .find(|v| verhoeff(v))
            .unwrap();
        let text: String = full.iter().map(|d| (b'0' + d) as char).collect();
        assert!(check(&json!({ "n": text })).is_err());
    }

    #[test]
    fn allows_ordinary_facts() {
        for ok in [
            json!({"phone":"+91 98765 43210"}),
            json!({"phone":"919876543210"}),
            json!({"at": 1764600000000i64}),
            json!({"salary": 2400000}),
            json!({"note":"I use a password manager"}),
            json!({"topic":"password manager","value":"1Password"}),
            json!({"date":"2026-12-01"}),
            json!({"url":"https://jobs.example.com/apply?id=1234567"}),
            json!({"note":"I pin my tabs and like token ring history"}),
        ] {
            assert!(check(&ok).is_ok(), "{ok}");
        }
    }
}
