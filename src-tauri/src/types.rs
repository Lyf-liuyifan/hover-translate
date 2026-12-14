use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppSettings {
    pub api_base_url: String,
    pub api_key: String,
    pub model: String,
    pub hover_enabled: bool,
    pub selection_enabled: bool,
    pub hover_delay_ms: u64,
    pub theme: String,
    #[serde(default)]
    pub minimal_mode: bool,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            api_base_url: "https://api.deepseek.com".into(),
            api_key: String::new(),
            model: "deepseek-chat".into(),
            hover_enabled: true,
            selection_enabled: true,
            hover_delay_ms: 400,
            theme: "dark".into(),
            minimal_mode: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct DictResult {
    pub word: String,
    #[serde(default)]
    pub ipa: Option<String>,
    #[serde(default)]
    pub pos: Option<Vec<String>>,
    #[serde(default)]
    pub senses: Vec<String>,
    #[serde(default)]
    pub example: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BubblePayload {
    pub kind: String,
    pub status: String,
    pub source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dict: Option<DictResult>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub translation: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub pinned: bool,
    pub theme: String,
    #[serde(default)]
    pub minimal: bool,
}

impl BubblePayload {
    pub fn hidden() -> Self {
        Self {
            kind: "hidden".into(),
            status: "ready".into(),
            source: String::new(),
            dict: None,
            translation: None,
            error: None,
            pinned: false,
            theme: "dark".into(),
            minimal: false,
        }
    }
}
