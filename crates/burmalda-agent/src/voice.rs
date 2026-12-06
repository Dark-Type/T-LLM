use std::{borrow::Cow, error::Error, net::IpAddr, time::Duration};

use axum::http::StatusCode;
use burmalda_contracts::Transcription;
use reqwest::{Client, Url, multipart};
use tokio::sync::{Semaphore, SemaphorePermit};

use crate::transport;

const ALIAS: &str = "burmalda-transcribe";
const MAX_RESULT: usize = 16 * 1024;
const MAX_TRANSCRIPT_CHARS: usize = 4000;
type Failure = (StatusCode, &'static str, &'static str);
const UNAVAILABLE: Failure = (
    StatusCode::BAD_GATEWAY,
    "transcription_unavailable",
    "The local speech model did not return a transcript.",
);

pub struct VoiceGateway {
    http: Client,
    endpoint: Url,
    key: String,
    slots: Semaphore,
}

impl VoiceGateway {
    pub fn new(base: &str, key: String) -> Result<Self, Box<dyn Error + Send + Sync>> {
        let mut endpoint = transport::endpoint(base)?;
        let host = endpoint.host_str().unwrap_or_default();
        let local = matches!(host, "localhost" | "litellm")
            || host
                .trim_matches(['[', ']'])
                .parse::<IpAddr>()
                .is_ok_and(|ip| ip.is_loopback());
        if !local || endpoint.query().is_some() {
            return Err("Voice requires a loopback or Compose LiteLLM gateway".into());
        }
        endpoint
            .path_segments_mut()
            .map_err(|_| "Invalid gateway URL")?
            .pop_if_empty()
            .push("audio")
            .push("transcriptions");
        Ok(Self {
            http: transport::client()?,
            endpoint,
            key,
            slots: Semaphore::new(1),
        })
    }

    pub fn admit(&self) -> Option<SemaphorePermit<'_>> {
        self.slots.try_acquire().ok()
    }

    pub async fn transcribe(&self, wav: Vec<u8>) -> Result<Transcription, Failure> {
        if !is_pcm_wav(&wav) {
            return Err((
                StatusCode::BAD_REQUEST,
                "invalid_audio",
                "Use a 16 kHz mono, 16-bit PCM WAV recording between 0.1 and 30 seconds.",
            ));
        }
        let file = multipart::Part::bytes(wav)
            .file_name("recording.wav")
            .mime_str("audio/wav")
            .map_err(|_| UNAVAILABLE)?;
        let form = multipart::Form::new()
            .text("model", ALIAS)
            .part("file", file);
        let response = self
            .http
            .post(self.endpoint.clone())
            .bearer_auth(&self.key)
            .multipart(form)
            .timeout(Duration::from_secs(24))
            .send()
            .await
            .map_err(|_| UNAVAILABLE)?
            .error_for_status()
            .map_err(|_| UNAVAILABLE)?;
        let body = transport::body_bytes(response, MAX_RESULT)
            .await
            .map_err(|_| UNAVAILABLE)?;
        let result: Transcription = serde_json::from_slice(&body).map_err(|_| UNAVAILABLE)?;
        Ok(Transcription {
            text: normalize_transcript(&result.text),
        })
    }
}

fn normalize_transcript(text: &str) -> String {
    // Keep whitespace controls as delimiters when removing other controls.
    let text: String = text
        .chars()
        .filter(|c| !c.is_control() || c.is_whitespace())
        .collect();
    text.lines()
        .map(|line| {
            let mut after_verb = false;
            line.split_whitespace()
                .map(|word| {
                    let text = if after_verb {
                        Cow::Borrowed(word)
                    } else {
                        repair_command_word(word)
                    };
                    after_verb = command_verb(word);
                    text
                })
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .chars()
        .take(MAX_TRANSCRIPT_CHARS)
        .collect()
}

fn repair_command_word(word: &str) -> Cow<'_, str> {
    let phrase = word.trim_matches(|c: char| matches!(c, '.' | ',' | '!' | '?' | ';' | ':'));
    if phrase.is_empty()
        || phrase.eq_ignore_ascii_case("OpenAI")
        || !phrase.chars().all(|c| c.is_ascii_alphabetic())
    {
        return Cow::Borrowed(word);
    }
    let start = word
        .find(phrase)
        .expect("trimmed phrase occurs in the original word");
    let end = start + phrase.len();
    if let Some((prefix, device)) = unseparated_device_command(phrase) {
        return Cow::Owned(format!(
            "{}{prefix} {device}{}",
            &word[..start],
            &word[end..]
        ));
    }
    let mut remaining = phrase;
    let mut parts = Vec::new();
    while let Some((first, rest)) = split_capitalized_word(remaining) {
        let known = command_verb(first)
            || first.eq_ignore_ascii_case("please")
            || (!parts.is_empty()
                && ["on", "off", "the", "my", "a", "up", "down"]
                    .iter()
                    .any(|prefix| first.eq_ignore_ascii_case(prefix)));
        if !known {
            break;
        }
        parts.push(first);
        remaining = rest;
    }
    if parts.is_empty() {
        return Cow::Borrowed(word);
    }
    // Keep a potentially named target, such as CubeTouch or DeskButton, whole.
    let (name, suffix) = ["Once", "Now", "Please"]
        .iter()
        .find_map(|suffix| {
            remaining
                .strip_suffix(suffix)
                .filter(|name| !name.is_empty())
                .map(|name| (name, Some(*suffix)))
        })
        .unwrap_or((remaining, None));
    parts.push(name);
    parts.extend(suffix);
    Cow::Owned(format!(
        "{}{}{}",
        &word[..start],
        parts.join(" "),
        &word[end..]
    ))
}

fn split_capitalized_word(word: &str) -> Option<(&str, &str)> {
    let boundary = word
        .as_bytes()
        .windows(2)
        .position(|pair| pair[0].is_ascii_lowercase() && pair[1].is_ascii_uppercase())?;
    Some(word.split_at(boundary + 1))
}

fn unseparated_device_command(word: &str) -> Option<(&str, &'static str)> {
    // Whisper can also fuse an entire short command in lowercase.
    ["CubeTouch", "Fingerbot"].into_iter().find_map(|device| {
        let start = word.len().checked_sub(device.len())?;
        let (prefix, suffix) = word.split_at(start);
        (suffix.eq_ignore_ascii_case(device) && command_verb(prefix)).then_some((prefix, device))
    })
}

fn command_verb(word: &str) -> bool {
    matches!(
        word.to_ascii_lowercase().as_str(),
        "activate"
            | "deactivate"
            | "press"
            | "turn"
            | "switch"
            | "toggle"
            | "lock"
            | "unlock"
            | "open"
            | "close"
            | "start"
            | "stop"
            | "list"
            | "show"
            | "read"
            | "run"
            | "set"
            | "find"
            | "check"
            | "remind"
            | "enable"
            | "disable"
    )
}

fn is_pcm_wav(wav: &[u8]) -> bool {
    if !(3244..=burmalda_contracts::MAX_VOICE_WAV_BYTES).contains(&wav.len())
        || !wav.len().is_multiple_of(2)
    {
        return false;
    }
    let data_len = (wav.len() - 44) as u32;
    &wav[..4] == b"RIFF"
        && wav[4..8] == (36 + data_len).to_le_bytes()
        && &wav[8..40] == b"WAVEfmt \x10\0\0\0\x01\0\x01\0\x80\x3e\0\0\0\x7d\0\0\x02\0\x10\0data"
        && wav[40..44] == data_len.to_le_bytes()
}

#[cfg(test)]
mod tests {
    use super::normalize_transcript;

    #[test]
    fn repairs_fused_voice_commands_and_preserves_device_names() {
        for (source, expected) in [
            ("ActivateCubeTouch", "Activate CubeTouch"),
            ("activatecubetouch", "activate CubeTouch"),
            (
                "ActivateCubeTouch then PressFingerbotOnce.",
                "Activate CubeTouch then Press Fingerbot Once.",
            ),
            ("PleaseTurnOnTheLights!", "Please Turn On The Lights!"),
            ("PressDeskButton", "Press DeskButton"),
            ("Press StopWatch.", "Press StopWatch."),
            (
                "OpenAI can use GitHub and CubeTouch.",
                "OpenAI can use GitHub and CubeTouch.",
            ),
            (
                "Read ./ActivateCubeTouch.txt.",
                "Read ./ActivateCubeTouch.txt.",
            ),
        ] {
            assert_eq!(normalize_transcript(source), expected);
        }
    }

    #[test]
    fn preserves_word_boundaries_across_whitespace_and_strips_controls() {
        assert_eq!(
            normalize_transcript("  Activate\tCubeTouch\r\nnow.\0  "),
            "Activate CubeTouch\nnow."
        );
        assert_eq!(
            normalize_transcript(&"🗣".repeat(4100)).chars().count(),
            4000
        );
    }
}
