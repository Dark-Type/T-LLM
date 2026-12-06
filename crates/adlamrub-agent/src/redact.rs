use std::{collections::HashSet, sync::LazyLock};

use regex::{Captures, Regex};
use serde_json::Value;

const MASK: &str = "[REDACTED]";

static PRIVATE_KEY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----.*?(?:-----END [A-Z0-9 ]*PRIVATE KEY-----|$)",
    )
    .expect("private key pattern")
});
static ASSIGNMENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?ix)
        (?<label>\b(?:[a-z][a-z0-9]*[_-])*
            (?:password|passwd|passphrase|authorization|cookie|api[_\x20-]?key|local[_\x20-]?key|
            private[_\x20-]?key|signing[_\x20-]?key|client[_\x20-]?secret|secret[_\x20-]?key|
            (?:access|refresh|auth|bearer|bot|session)[_\x20-]?token|token|secret)
            \b["']?[\x20\t]*[:=][\x20\t]*)
        (?<value>\[REDACTED\]|"(?:[^"\\\r\n]|\\.)*"|'(?:[^'\\\r\n]|\\.)*'|
            (?:bearer|basic)[\x20\t]+[a-z0-9._~+/=-]+|[^\s,;}\]'"]+)
        "#,
    )
    .expect("credential assignment pattern")
});
static AUTH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(bearer|basic)([ \t]+)[a-z0-9._~+/=-]{12,}").expect("authorization pattern")
});
static URL_AUTH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"\b([a-zA-Z][a-zA-Z0-9+.-]*://)[^/?#\s:@]+:[^/?#\s@]+@"#)
        .expect("URL credentials pattern")
});
static PREFIXED_TOKEN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"\b(?:sk-[a-zA-Z0-9_-]{16,}|gh[pousr]_[a-zA-Z0-9]{24,}|github_pat_[a-zA-Z0-9_]{24,}|xox[baprs]-[a-zA-Z0-9-]{16,}|(?:AKIA|ASIA)[A-Z0-9]{16}|AIza[a-zA-Z0-9_-]{35}|[0-9]{6,16}:[a-zA-Z0-9_-]{30,}|eyJ[a-zA-Z0-9_-]{8,}\.[a-zA-Z0-9_-]{8,}\.[a-zA-Z0-9_-]{8,})",
    )
    .expect("provider credential pattern")
});

pub(crate) struct SecretMask {
    known: Vec<String>,
}

impl SecretMask {
    pub(crate) fn from_environment(gateway_key: &str) -> Self {
        let mut known = HashSet::new();
        known.insert(gateway_key.to_owned());
        for (key, value) in std::env::vars_os() {
            let (Some(key), Ok(value)) = (key.to_str(), value.into_string()) else {
                continue;
            };
            if secret_key(key) {
                known.insert(value);
            }
        }
        Self::new(known)
    }

    fn new(values: impl IntoIterator<Item = String>) -> Self {
        let mut known: Vec<_> = values
            .into_iter()
            .filter(|value| value.trim().len() >= 8)
            .collect();
        known.sort_unstable_by_key(|value| std::cmp::Reverse(value.len()));
        Self { known }
    }

    pub(crate) fn mask_json(&self, value: &mut Value) -> bool {
        match value {
            Value::String(text) => {
                // Tool results and function arguments are JSON encoded as strings.
                if text.trim_start().starts_with(['{', '['])
                    && let Ok(mut content @ (Value::Array(_) | Value::Object(_))) =
                        serde_json::from_str::<Value>(text)
                {
                    if self.mask_json(&mut content) {
                        *text = content.to_string();
                        return true;
                    }
                    return false;
                }
                if text.starts_with("data:image/") {
                    return false;
                }
                let masked = self.mask_text(text);
                if masked != *text {
                    *text = masked;
                    return true;
                }
                false
            }
            Value::Array(items) => {
                let mut changed = false;
                for item in items {
                    changed |= self.mask_json(item);
                }
                changed
            }
            Value::Object(fields) => {
                let mut changed = false;
                for (key, value) in fields {
                    if secret_key(key) && (value.is_string() || value.is_number()) {
                        if value.as_str() != Some(MASK) {
                            *value = MASK.into();
                            changed = true;
                        }
                    } else {
                        changed |= self.mask_json(value);
                    }
                }
                changed
            }
            _ => false,
        }
    }

    fn mask_text(&self, text: &str) -> String {
        let mut text = text.to_owned();
        for secret in &self.known {
            if text.contains(secret) {
                text = text.replace(secret, MASK);
            }
        }
        text = PRIVATE_KEY.replace_all(&text, MASK).into_owned();
        text = ASSIGNMENT
            .replace_all(&text, |capture: &Captures<'_>| {
                let quote = capture["value"]
                    .chars()
                    .next()
                    .filter(|c| ['"', '\''].contains(c));
                match quote {
                    Some(quote) => format!("{}{quote}{MASK}{quote}", &capture["label"]),
                    None => format!("{}{MASK}", &capture["label"]),
                }
            })
            .into_owned();
        text = URL_AUTH.replace_all(&text, "$1[REDACTED]@").into_owned();
        text = AUTH.replace_all(&text, "$1$2[REDACTED]").into_owned();
        PREFIXED_TOKEN.replace_all(&text, MASK).into_owned()
    }
}

fn secret_key(key: &str) -> bool {
    let key: String = key
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    matches!(key.as_str(), "authorization" | "cookie" | "setcookie")
        || [
            "password",
            "passwd",
            "passphrase",
            "token",
            "secret",
            "apikey",
            "gatewaykey",
            "masterkey",
            "localkey",
            "privatekey",
            "signingkey",
            "saltkey",
        ]
        .iter()
        .any(|suffix| key.ends_with(suffix))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn masks_gateway_messages_tool_results_and_embedding_inputs() {
        let mask = SecretMask::new(["example-configured-secret".into()]);
        let mut payload = json!({
            "messages": [
                {"role":"user","content":"localKey: \"syntheticBLEkey!\"; connect to postgres://demo:database-secret@localhost/demo"},
                {"role":"tool","tool_call_id":"call_7","content":"{\"access_token\":\"short-secret\",\"text\":\"the file had example-configured-secret\"}"},
                {"role":"assistant","tool_calls":[{"id":"call_8","function":{"name":"write_text","arguments":"{\"path\":\"a.txt\",\"text\":\"OPENAI_API_KEY=sk-proj-demo1234567890123456\"}"}}]},
            ],
            "input": ["public text", "Authorization: Bearer sampleauth1234567890"],
        });
        assert!(mask.mask_json(&mut payload));
        let wire = payload.to_string();
        for secret in [
            "syntheticBLEkey!",
            "database-secret",
            "short-secret",
            "example-configured-secret",
            "sk-proj-demo1234567890123456",
            "sampleauth1234567890",
        ] {
            assert!(
                !wire.contains(secret),
                "synthetic test secret was exposed: {secret}"
            );
        }
        assert_eq!(payload["messages"][1]["tool_call_id"], "call_7");
        assert_eq!(payload["messages"][2]["tool_calls"][0]["id"], "call_8");
        assert_eq!(payload["input"][0], "public text");
        let args: Value = serde_json::from_str(
            payload["messages"][2]["tool_calls"][0]["function"]["arguments"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(args["path"], "a.txt");
        assert_eq!(args["text"], "OPENAI_API_KEY=[REDACTED]");
    }

    #[test]
    fn masks_pem_even_without_a_footer_and_preserves_ordinary_text() {
        let mask = SecretMask::new([]);
        assert_eq!(
            mask.mask_text("key:\n-----BEGIN OPENSSH PRIVATE KEY-----\nsecret body"),
            "key:\n[REDACTED]"
        );
        assert_eq!(
            mask.mask_text("Please save greeting.rs to the Desktop."),
            "Please save greeting.rs to the Desktop."
        );
    }
}
