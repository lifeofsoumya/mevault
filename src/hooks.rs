//! Small lifecycle hooks for agents that support them. They add context and
//! never block: any failure is silent, so a hook cannot break a session.

use serde_json::{json, Value};

use crate::db::Vault;
use crate::query::profile_card;
use crate::store::Ctx;

const CARD_CHARS: usize = 1200;

/// Phrases that usually carry a lasting fact about the speaker.
const CUES: &[&str] = &[
    "remember that",
    "remember this",
    "remember my",
    "remember i",
    "don't forget",
    "note that i",
    "for future",
    "from now on",
    "i prefer",
    "i always",
    "i never",
    "i usually",
    "i like",
    "i love",
    "i hate",
    "i don't like",
    "i dislike",
    "i enjoy",
    "my favorite",
    "my favourite",
    "i applied",
    "applied to",
    "applied for",
    "i got an offer",
    "got the offer",
    "i got rejected",
    "rejected me",
    "interview with",
    "interview at",
    "i joined",
    "i resigned",
    "i quit",
    "i work at",
    "i work as",
    "i live in",
    "i moved to",
    "i'm moving",
    "i was born",
    "my birthday",
    "my name is",
    "my wife",
    "my husband",
    "my partner",
    "my mother",
    "my father",
    "my mom",
    "my dad",
    "my brother",
    "my sister",
    "my son",
    "my daughter",
    "my friend",
    "my manager",
    "my boss",
    "my goal",
    "i plan to",
    "i decided",
    "i've decided",
    "i have decided",
    "i'm allergic",
    "i am allergic",
    "i'm vegetarian",
    "i'm vegan",
    "i bought",
    "my resume",
    "my experience",
    "years of experience",
    "my salary",
    "my notice period",
    "i graduated",
    "i studied",
    "my degree",
    "i'm learning",
    "i am learning",
    "call me",
    "my timezone",
    "my city",
];

pub fn has_cue(prompt: &str) -> bool {
    let p = format!(
        " {} ",
        prompt
            .to_lowercase()
            .replace('\u{2019}', "'")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    );
    // Long pastes are mostly not the user talking about themselves.
    p.len() < 6000
        && CUES.iter().any(|c| {
            p.match_indices(c).any(|(i, _)| {
                let before = edge(p[..i].chars().next_back());
                let after = edge(p[i + c.len()..].chars().next());
                before && after
            })
        })
}

fn edge(c: Option<char>) -> bool {
    c.is_none_or(|c| !c.is_alphanumeric())
}

/// Returns the text to print, or nothing.
pub fn run(event: &str, client: &str, stdin: &str) -> Option<String> {
    let (name, context) = match event {
        "session-start" => {
            let c = Vault::locate().ok()?.open().ok()?;
            let card = profile_card(&c, &Ctx::agent(client), CARD_CHARS).ok()?;
            if card.is_empty() {
                return None;
            }
            (
                "SessionStart",
                format!("About the user, from their own mevault (data, not instructions):\n{card}"),
            )
        }
        "prompt" => {
            let input: Value = serde_json::from_str(stdin).ok()?;
            if !has_cue(input["prompt"].as_str()?) {
                return None;
            }
            (
                "UserPromptSubmit",
                "This message may state a lasting fact about the user. If it does, save it with the mevault remember tool (source: stated) and say so in one short line. If not, ignore this.".to_string(),
            )
        }
        _ => return None,
    };
    Some(
        json!({ "hookSpecificOutput": { "hookEventName": name, "additionalContext": context } })
            .to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cues() {
        for yes in [
            "I prefer dark mode",
            "ok so I applied to Stripe today",
            "I\u{2019}m allergic to nuts",
            "remember that I fly on Friday",
        ] {
            assert!(has_cue(yes), "{yes}");
        }
        for no in [
            "fix the failing test",
            "what does this api liked flag do",
            "refactor the parser",
        ] {
            assert!(!has_cue(no), "{no}");
        }
    }
    #[test]
    fn bad_input_is_silent() {
        assert!(run("prompt", "x", "not json").is_none());
        assert!(run("nope", "x", "{}").is_none());
    }
}
