use futures_util::StreamExt;
use serde_json::{json, Value};

use crate::types::{AppSettings, DictResult};

const DICT_SYSTEM: &str = r#"You are a concise English-Chinese dictionary.
Reply with JSON only, no markdown, no extra text:
{"word":"example","ipa":"ɪɡˈzɑːmpl","pos":["n."],"senses":["例子；榜样","范例"],"example":"This is an example. / 这是一个例子。"}
Rules:
- senses: 1 to 3 short Simplified Chinese glosses
- pos: short labels such as n. v. adj. adv.
- example: one English sentence plus Chinese, separated by " / "
- If the input is already Chinese, explain it in Chinese and give an English equivalent in example."#;

const TRANSLATE_SYSTEM: &str = "Translate the user's text into natural Simplified Chinese. Output only the translation. Do not add quotes, notes, or explanations.";

fn completions_url(base: &str) -> String {
    let b = base.trim().trim_end_matches('/');
    if b.ends_with("/chat/completions") {
        b.to_string()
    } else if b.ends_with("/v1") {
        format!("{b}/chat/completions")
    } else {
        format!("{b}/v1/chat/completions")
    }
}

async fn post_chat(
    settings: &AppSettings,
    system: &str,
    user: &str,
    stream: bool,
) -> Result<reqwest::Response, String> {
    if settings.api_key.trim().is_empty() {
        return Err("unconfigured".into());
    }
    let client = reqwest::Client::new();
    let url = completions_url(&settings.api_base_url);
    let body = json!({
        "model": settings.model,
        "stream": stream,
        "temperature": 0.2,
        "messages": [
            {"role": "system", "content": system},
            {"role": "user", "content": user}
        ]
    });
    client
        .post(url)
        .bearer_auth(settings.api_key.trim())
        .header("Content-Type", "application/json")
        .json(&body)
        .send()
        .await
        .map_err(|e| e.to_string())
}

pub async fn lookup_word(settings: &AppSettings, word: &str) -> Result<DictResult, String> {
    let resp = post_chat(settings, DICT_SYSTEM, word, false).await?;
    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(format!("接口错误 {status}: {body}"));
    }
    let value: Value = resp.json().await.map_err(|e| e.to_string())?;
    let content = value["choices"][0]["message"]["content"]
        .as_str()
        .ok_or("模型没有返回内容")?
        .to_string();
    parse_dict(&content).ok_or_else(|| "无法解析词典结果".into())
}

pub async fn translate_text(settings: &AppSettings, text: &str) -> Result<String, String> {
    let resp = post_chat(settings, TRANSLATE_SYSTEM, text, false).await?;
    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(format!("接口错误 {status}: {body}"));
    }
    let value: Value = resp.json().await.map_err(|e| e.to_string())?;
    value["choices"][0]["message"]["content"]
        .as_str()
        .map(|s| s.trim().to_string())
        .ok_or_else(|| "模型没有返回内容".into())
}

pub async fn stream_translation<F>(
    settings: &AppSettings,
    text: &str,
    mut on_delta: F,
) -> Result<String, String>
where
    F: FnMut(&str),
{
    let resp = post_chat(settings, TRANSLATE_SYSTEM, text, true).await?;
    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(format!("接口错误 {status}: {body}"));
    }
    let mut stream = resp.bytes_stream();
    let mut acc = String::new();
    let mut buffer = String::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| e.to_string())?;
        buffer.push_str(&String::from_utf8_lossy(&chunk));
        while let Some(idx) = buffer.find('\n') {
            let line = buffer[..idx].trim().to_string();
            buffer = buffer[idx + 1..].to_string();
            if let Some(data) = line.strip_prefix("data:") {
                let data = data.trim();
                if data == "[DONE]" {
                    continue;
                }
                if let Ok(v) = serde_json::from_str::<Value>(data) {
                    if let Some(delta) = v["choices"][0]["delta"]["content"].as_str() {
                        acc.push_str(delta);
                        on_delta(&acc);
                    }
                }
            }
        }
    }
    if acc.trim().is_empty() {
        return Err("模型没有返回内容".into());
    }
    Ok(acc)
}

pub async fn test_connection(settings: &AppSettings) -> Result<String, String> {
    let text = translate_text(settings, "ping").await?;
    if text.is_empty() {
        Err("接口无内容".into())
    } else {
        Ok("连接成功".into())
    }
}

fn parse_dict(raw: &str) -> Option<DictResult> {
    let trimmed = raw
        .trim()
        .trim_start_matches("```json")
        .trim_start_matches("```")
        .trim_end_matches("```")
        .trim();
    if let Ok(dict) = serde_json::from_str::<DictResult>(trimmed) {
        return Some(sanitize_dict(dict));
    }
    let start = trimmed.find('{')?;
    let end = trimmed.rfind('}')?;
    serde_json::from_str::<DictResult>(&trimmed[start..=end])
        .ok()
        .map(sanitize_dict)
}

fn sanitize_dict(mut dict: DictResult) -> DictResult {
    dict.senses.retain(|s| !s.trim().is_empty());
    if dict.senses.len() > 3 {
        dict.senses.truncate(3);
    }
    dict
}
