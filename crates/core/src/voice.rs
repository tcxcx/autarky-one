use serde::{Deserialize, Deserializer, Serialize, Serializer};
use thiserror::Error;
use ts_rs::TS;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum VoiceError {
    #[error("invalid stt thread count {0}; expected 1..=8")]
    InvalidSttThreads(u8),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SttThreads(u8);

impl SttThreads {
    pub const PARAKEET_DEFAULT: Self = Self(4);

    pub fn parse(count: u8) -> Result<Self, VoiceError> {
        if (1..=8).contains(&count) {
            Ok(Self(count))
        } else {
            Err(VoiceError::InvalidSttThreads(count))
        }
    }

    pub const fn get(self) -> u8 {
        self.0
    }
}

impl Default for SttThreads {
    fn default() -> Self {
        Self::PARAKEET_DEFAULT
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum SpokenLang {
    En,
    Es,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TurnId(pub u64);

impl Serialize for TurnId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_u64(self.0)
    }
}

impl<'de> Deserialize<'de> for TurnId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        u64::deserialize(deserializer).map(TurnId)
    }
}

impl TS for TurnId {
    type WithoutGenerics = Self;

    fn name() -> String {
        "TurnId".to_string()
    }

    fn inline() -> String {
        "number".to_string()
    }

    fn inline_flattened() -> String {
        "number".to_string()
    }

    fn decl() -> String {
        "type TurnId = number;".to_string()
    }

    fn decl_concrete() -> String {
        Self::decl()
    }

    fn output_path() -> Option<&'static std::path::Path> {
        Some(std::path::Path::new("TurnId.ts"))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpeechClause {
    pub index: u16,
    pub text: String,
    pub lang: SpokenLang,
}

pub struct ClauseSplitter;

impl ClauseSplitter {
    pub const FIRST_CLAUSE_MIN_WORDS: usize = 5;
    pub const FIRST_CLAUSE_MAX_WORDS: usize = 8;

    pub fn split(text: &str, lang: SpokenLang) -> Vec<SpeechClause> {
        let words: Vec<&str> = text.split_whitespace().collect();
        if words.is_empty() {
            return Vec::new();
        }
        if words.len() <= Self::FIRST_CLAUSE_MIN_WORDS {
            return vec![SpeechClause {
                index: 0,
                text: words.join(" "),
                lang,
            }];
        }

        let upper = words.len().min(Self::FIRST_CLAUSE_MAX_WORDS);
        let mut first_end = None;
        for (idx, word) in words
            .iter()
            .enumerate()
            .take(upper)
            .skip(Self::FIRST_CLAUSE_MIN_WORDS - 1)
        {
            if ends_clause(word) {
                first_end = Some(idx + 1);
                break;
            }
        }
        let split_at = first_end.unwrap_or(upper);

        let mut clauses = Vec::new();
        clauses.push(SpeechClause {
            index: 0,
            text: words[..split_at].join(" "),
            lang,
        });

        let mut rest = &words[split_at..];
        let mut index: u16 = 1;
        while !rest.is_empty() {
            let mut take = rest.len();
            for (pos, word) in rest.iter().enumerate() {
                if ends_sentence(word) && pos + 1 >= 3 {
                    take = pos + 1;
                    break;
                }
            }
            clauses.push(SpeechClause {
                index,
                text: rest[..take].join(" "),
                lang,
            });
            rest = &rest[take..];
            index += 1;
        }

        clauses
    }
}

fn ends_clause(word: &str) -> bool {
    matches!(
        word.chars().last(),
        Some(',' | ';' | ':' | '.' | '!' | '?' | '—' | '–')
    )
}

fn ends_sentence(word: &str) -> bool {
    matches!(word.chars().last(), Some('.' | '!' | '?'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stt_threads_validates_bounds() {
        assert_eq!(SttThreads::PARAKEET_DEFAULT.get(), 4);
        assert!(SttThreads::parse(1).is_ok());
        assert!(SttThreads::parse(8).is_ok());
        assert!(SttThreads::parse(0).is_err());
        assert!(SttThreads::parse(9).is_err());
    }

    #[test]
    fn clause_splitter_keeps_first_clause_within_5_to_8_words_en_and_es() {
        let en = "All tests passed on node two, and the mesh latency stays under twelve milliseconds.";
        let en_clauses = ClauseSplitter::split(en, SpokenLang::En);
        assert!(en_clauses.len() >= 2);
        let first_en_words = en_clauses[0].text.split_whitespace().count();
        assert!((5..=8).contains(&first_en_words));
        assert_eq!(en_clauses[0].text, "All tests passed on node two,");

        let es = "Todos los servicios siguen activos en el nodo tres sin errores registrados.";
        let es_clauses = ClauseSplitter::split(es, SpokenLang::Es);
        assert!(es_clauses.len() >= 2);
        let first_es_words = es_clauses[0].text.split_whitespace().count();
        assert!((5..=8).contains(&first_es_words));
        assert_eq!(es_clauses[0].lang, SpokenLang::Es);

        let short = ClauseSplitter::split("Node two is online.", SpokenLang::En);
        assert_eq!(short.len(), 1);
        assert_eq!(short[0].text, "Node two is online.");
    }
}
