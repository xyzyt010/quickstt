//! Local OS & browser action executors for the AI voice assistant.

pub mod brightness;
pub mod media;
pub mod volume;

/// A candidate track/video returned when searching media or offering choices.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct MediaCandidate {
    pub title: String,
    pub url: String,
    pub subtitle: String,
    pub platform: String,
}

/// Result of executing an assistant action, including user-facing spoken copy
/// and optional interactive candidates.
#[derive(Debug, Clone)]
pub struct ActionOutcome {
    pub spoken_reply: String,
    pub status_text: String,
    pub options: Vec<MediaCandidate>,
    pub device_unreachable: bool,
}

impl ActionOutcome {
    pub fn ok(spoken: impl Into<String>) -> Self {
        let s = spoken.into();
        Self {
            spoken_reply: s.clone(),
            status_text: s,
            options: Vec::new(),
            device_unreachable: false,
        }
    }

    pub fn with_options(spoken: impl Into<String>, options: Vec<MediaCandidate>) -> Self {
        let s = spoken.into();
        Self {
            spoken_reply: s.clone(),
            status_text: s,
            options,
            device_unreachable: false,
        }
    }

    pub fn unreachable(spoken: impl Into<String>) -> Self {
        let s = spoken.into();
        Self {
            spoken_reply: s.clone(),
            status_text: s,
            options: Vec::new(),
            device_unreachable: true,
        }
    }
}
