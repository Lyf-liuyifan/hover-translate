use std::collections::HashMap;
use std::io::Read;
use std::sync::OnceLock;

use flate2::read::GzDecoder;

use crate::types::DictResult;

/// Compact ECDICT subset. See `scripts/build_ecdict.py` and `assets/ECDICT-LICENSE.txt`.
enum Entry {
    Word {
        ipa: String,
        pos: Vec<String>,
        senses: Vec<String>,
    },
    Redirect(String),
}

static DICT: OnceLock<HashMap<String, Entry>> = OnceLock::new();

pub fn lookup(surface: &str) -> Option<DictResult> {
    resolve(DICT.get_or_init(load), surface)
}

fn load() -> HashMap<String, Entry> {
    let bytes = include_bytes!("../assets/ecdict.tsv.gz");
    let mut decoder = GzDecoder::new(&bytes[..]);
    let mut text = String::new();
    if decoder.read_to_string(&mut text).is_err() {
        eprintln!("本地词典解压失败");
        return HashMap::new();
    }
    parse(&text)
}

fn parse(text: &str) -> HashMap<String, Entry> {
    let mut map = HashMap::new();
    for line in text.lines() {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.splitn(4, '\t');
        let Some(word) = parts.next() else {
            continue;
        };
        let key = word.trim().to_lowercase();
        if key.is_empty() {
            continue;
        }
        let second = parts.next().unwrap_or("");
        if let Some(lemma) = second.strip_prefix('@') {
            let lemma = lemma.trim().to_lowercase();
            if !lemma.is_empty() && lemma != key {
                map.insert(key, Entry::Redirect(lemma));
            }
            continue;
        }
        let pos = parts
            .next()
            .unwrap_or("")
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        let senses = parts
            .next()
            .unwrap_or("")
            .split('\u{1f}')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect::<Vec<_>>();
        if senses.is_empty() {
            continue;
        }
        map.insert(
            key,
            Entry::Word {
                ipa: second.trim().to_string(),
                pos,
                senses,
            },
        );
    }
    map
}

fn resolve(map: &HashMap<String, Entry>, surface: &str) -> Option<DictResult> {
    let mut current = surface.trim().to_lowercase();
    if current.is_empty() {
        return None;
    }
    for _ in 0..2 {
        match map.get(&current) {
            Some(Entry::Redirect(next)) => {
                if next == &current {
                    return None;
                }
                current = next.clone();
            }
            Some(Entry::Word { ipa, pos, senses }) => {
                return Some(DictResult {
                    word: surface.trim().to_string(),
                    ipa: if ipa.is_empty() {
                        None
                    } else {
                        Some(ipa.clone())
                    },
                    pos: if pos.is_empty() {
                        None
                    } else {
                        Some(pos.clone())
                    },
                    senses: senses.clone(),
                    example: None,
                });
            }
            None => return None,
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_headword_and_inflection() {
        let map = parse("run\trʌn\tn.,v.\t跑；奔跑\u{1f}经营\nrunning\t@run\n");
        let hit = resolve(&map, "Running").unwrap();
        assert_eq!(hit.word, "Running");
        assert_eq!(hit.ipa.as_deref(), Some("rʌn"));
        assert_eq!(hit.senses[0], "跑；奔跑");
        assert_eq!(hit.pos.unwrap(), vec!["n.", "v."]);
    }

    #[test]
    fn bundled_dictionary_covers_common_words() {
        let the = lookup("the").expect("the");
        assert!(!the.senses.is_empty());
        let running = lookup("running").expect("running");
        assert!(!running.senses.is_empty());
        assert!(lookup("zzzzqqqnotaword").is_none());
    }
}
