use crate::fleet::SpokeId;
use crate::secrecy::{ScrubbedText, SecretRedactor};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use thiserror::Error;
use ts_rs::TS;

pub const MAX_SYSTEM_ONE_QUESTIONS: usize = 512;
pub const MIN_CHOICE_OPTIONS: usize = 2;
pub const MIN_SCORE_LEVELS: usize = 2;
pub const MAX_SCORE_LEVELS: usize = 10;

pub const ACTIONABLE_QUESTION: &str = "actionable";
pub const RECOMMENDED_ACTION_QUESTION: &str = "recommended_action";
pub const URGENCY_QUESTION: &str = "urgency";

#[derive(Debug, Error, Clone, PartialEq)]
pub enum ScreenError {
    #[error("systemone request must include at least one question")]
    EmptyQuestions,
    #[error("systemone request has {count} questions, exceeding max {max}")]
    TooManyQuestions { count: usize, max: usize },
    #[error("choice question {question:?} must define at least {MIN_CHOICE_OPTIONS} options, got {count}")]
    InvalidChoiceCriteria { question: String, count: usize },
    #[error("score question {question:?} must define {MIN_SCORE_LEVELS}..={MAX_SCORE_LEVELS} levels, got {count}")]
    InvalidScoreCriteria { question: String, count: usize },
    #[error("image entry {index} must be a data:image/...;base64,... URL")]
    InvalidImageDataUrl { index: usize },
    #[error("missing required answer {question:?}")]
    MissingAnswer { question: &'static str },
    #[error("unexpected answer type for {question:?}, expected {expected}")]
    UnexpectedAnswerType {
        question: &'static str,
        expected: &'static str,
    },
    #[error("invalid probability for {question:?}: {value}")]
    InvalidProbability { question: &'static str, value: f64 },
    #[error("invalid score for {question:?}: {value} (expected 0.0..={max})")]
    InvalidScore {
        question: &'static str,
        value: f64,
        max: f64,
    },
    #[error("unknown screen action {raw:?}")]
    UnknownAction { raw: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SystemOneQuestion {
    Noul {
        instructions: String,
    },
    Choice {
        instructions: String,
        criteria: BTreeMap<String, String>,
    },
    Score {
        instructions: String,
        criteria: Vec<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemOneRequest {
    pub state: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<String>,
    pub questions: BTreeMap<String, SystemOneQuestion>,
}

impl SystemOneRequest {
    pub fn validate(&self) -> Result<(), ScreenError> {
        if self.questions.is_empty() {
            return Err(ScreenError::EmptyQuestions);
        }
        if self.questions.len() > MAX_SYSTEM_ONE_QUESTIONS {
            return Err(ScreenError::TooManyQuestions {
                count: self.questions.len(),
                max: MAX_SYSTEM_ONE_QUESTIONS,
            });
        }
        for (name, question) in &self.questions {
            match question {
                SystemOneQuestion::Noul { .. } => {}
                SystemOneQuestion::Choice { criteria, .. } => {
                    if criteria.len() < MIN_CHOICE_OPTIONS {
                        return Err(ScreenError::InvalidChoiceCriteria {
                            question: name.clone(),
                            count: criteria.len(),
                        });
                    }
                }
                SystemOneQuestion::Score { criteria, .. } => {
                    if !(MIN_SCORE_LEVELS..=MAX_SCORE_LEVELS).contains(&criteria.len()) {
                        return Err(ScreenError::InvalidScoreCriteria {
                            question: name.clone(),
                            count: criteria.len(),
                        });
                    }
                }
            }
        }
        for (index, url) in self.images.iter().enumerate() {
            if !is_valid_image_data_url(url) {
                return Err(ScreenError::InvalidImageDataUrl { index });
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemOneUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SystemOneAnswer {
    Noul {
        noul: f64,
    },
    Choice {
        choice: String,
        probabilities: BTreeMap<String, f64>,
        confidence: f64,
    },
    Score {
        score: f64,
        legend: BTreeMap<String, String>,
        probabilities: BTreeMap<String, f64>,
        confidence: f64,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SystemOneResponse {
    pub model: String,
    pub answers: BTreeMap<String, SystemOneAnswer>,
    pub usage: SystemOneUsage,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ScreenAction {
    NoAction,
    NotifyWarning,
    NotifyError,
    PromptUser,
    AlertHalted,
}

impl ScreenAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NoAction => "no_action",
            Self::NotifyWarning => "notify_warning",
            Self::NotifyError => "notify_error",
            Self::PromptUser => "prompt_user",
            Self::AlertHalted => "alert_halted",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, ScreenError> {
        match raw {
            "no_action" => Ok(Self::NoAction),
            "notify_warning" => Ok(Self::NotifyWarning),
            "notify_error" => Ok(Self::NotifyError),
            "prompt_user" => Ok(Self::PromptUser),
            "alert_halted" => Ok(Self::AlertHalted),
            other => Err(ScreenError::UnknownAction {
                raw: other.to_string(),
            }),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct ScreenTriageView {
    pub spoke_id: Option<SpokeId>,
    pub actionable: bool,
    pub actionable_prob: f32,
    pub recommended_action: ScreenAction,
    pub urgency_score: f32,
    pub app_name: ScrubbedText,
    pub summary_label: ScrubbedText,
    #[ts(type = "number")]
    pub captured_at_ms: u64,
    pub latency_ms: u32,
    pub blocked_by_privacy: bool,
}

impl ScreenTriageView {
    pub fn with_spoke_id(mut self, spoke_id: Option<SpokeId>) -> Self {
        self.spoke_id = spoke_id;
        self
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct ScreenWatcherStatus {
    pub enabled: bool,
    pub backend: String,
    #[ts(type = "number")]
    pub blocked_count: u64,
    pub last_verdict: Option<ScreenTriageView>,
    pub last_error: Option<ScrubbedText>,
}

impl Default for ScreenWatcherStatus {
    fn default() -> Self {
        Self {
            enabled: false,
            backend: "clef-flash".to_string(),
            blocked_count: 0,
            last_verdict: None,
            last_error: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum McuStatusTone {
    Ok,
    Warn,
    Bad,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct McuPortView {
    pub port: String,
    pub label: String,
    pub last_status: Option<String>,
    pub last_status_tone: Option<McuStatusTone>,
    pub last_telemetry: Option<ScrubbedText>,
}

pub fn build_screen_triage_request(
    state_summary: &str,
    jpeg_data_url: &str,
) -> Result<SystemOneRequest, ScreenError> {
    let mut choice_criteria = BTreeMap::new();
    choice_criteria.insert(
        ScreenAction::NoAction.as_str().to_string(),
        "Normal working state requiring no interruption.".to_string(),
    );
    choice_criteria.insert(
        ScreenAction::NotifyWarning.as_str().to_string(),
        "Non-fatal warning such as low disk space or degraded connectivity.".to_string(),
    );
    choice_criteria.insert(
        ScreenAction::NotifyError.as_str().to_string(),
        "Build, test, runtime, or command failure requiring review.".to_string(),
    );
    choice_criteria.insert(
        ScreenAction::PromptUser.as_str().to_string(),
        "Interactive confirmation, modal dialog, or permission prompt waiting on the user."
            .to_string(),
    );
    choice_criteria.insert(
        ScreenAction::AlertHalted.as_str().to_string(),
        "Kill switch engaged or automation halted.".to_string(),
    );

    let mut questions = BTreeMap::new();
    questions.insert(
        ACTIONABLE_QUESTION.to_string(),
        SystemOneQuestion::Noul {
            instructions: "Determine whether the screen shows an actionable prompt, warning, error, or halted automation."
                .to_string(),
        },
    );
    questions.insert(
        RECOMMENDED_ACTION_QUESTION.to_string(),
        SystemOneQuestion::Choice {
            instructions: "Select the single best operator notification action for the screen."
                .to_string(),
            criteria: choice_criteria,
        },
    );
    questions.insert(
        URGENCY_QUESTION.to_string(),
        SystemOneQuestion::Score {
            instructions: "Rate how urgently the operator should inspect this screen."
                .to_string(),
            criteria: vec![
                "Calm or idle, no attention needed.".to_string(),
                "Low urgency informational update.".to_string(),
                "Moderate warning worth checking soon.".to_string(),
                "High urgency failure or blocking prompt.".to_string(),
                "Critical halt or immediate intervention required.".to_string(),
            ],
        },
    );

    let request = SystemOneRequest {
        state: state_summary.to_string(),
        images: vec![jpeg_data_url.to_string()],
        questions,
    };
    request.validate()?;
    Ok(request)
}

pub fn parse_screen_triage_response(
    response: &SystemOneResponse,
    app_name: &str,
    captured_at_ms: u64,
    latency_ms: u32,
    redactor: &SecretRedactor,
) -> Result<ScreenTriageView, ScreenError> {
    let actionable_prob = match response.answers.get(ACTIONABLE_QUESTION) {
        Some(SystemOneAnswer::Noul { noul }) => {
            validate_unit_interval(ACTIONABLE_QUESTION, *noul)?
        }
        Some(_) => {
            return Err(ScreenError::UnexpectedAnswerType {
                question: ACTIONABLE_QUESTION,
                expected: "noul",
            });
        }
        None => {
            return Err(ScreenError::MissingAnswer {
                question: ACTIONABLE_QUESTION,
            });
        }
    };

    let recommended_action = match response.answers.get(RECOMMENDED_ACTION_QUESTION) {
        Some(SystemOneAnswer::Choice {
            choice,
            probabilities,
            confidence,
        }) => {
            validate_unit_interval(RECOMMENDED_ACTION_QUESTION, *confidence)?;
            for prob in probabilities.values() {
                validate_unit_interval(RECOMMENDED_ACTION_QUESTION, *prob)?;
            }
            ScreenAction::parse(choice)?
        }
        Some(_) => {
            return Err(ScreenError::UnexpectedAnswerType {
                question: RECOMMENDED_ACTION_QUESTION,
                expected: "choice",
            });
        }
        None => {
            return Err(ScreenError::MissingAnswer {
                question: RECOMMENDED_ACTION_QUESTION,
            });
        }
    };

    let urgency_score = match response.answers.get(URGENCY_QUESTION) {
        Some(SystemOneAnswer::Score {
            score,
            legend,
            probabilities,
            confidence,
        }) => {
            validate_unit_interval(URGENCY_QUESTION, *confidence)?;
            for prob in probabilities.values() {
                validate_unit_interval(URGENCY_QUESTION, *prob)?;
            }
            let max_score = if legend.is_empty() {
                4.0
            } else {
                legend.len().saturating_sub(1) as f64
            };
            if !score.is_finite() || *score < 0.0 || *score > max_score {
                return Err(ScreenError::InvalidScore {
                    question: URGENCY_QUESTION,
                    value: *score,
                    max: max_score,
                });
            }
            *score
        }
        Some(_) => {
            return Err(ScreenError::UnexpectedAnswerType {
                question: URGENCY_QUESTION,
                expected: "score",
            });
        }
        None => {
            return Err(ScreenError::MissingAnswer {
                question: URGENCY_QUESTION,
            });
        }
    };

    let scrubbed_app = redactor.scrub(app_name);
    let summary_label = if scrubbed_app.as_str().trim().is_empty() {
        redactor.scrub(&format!(
            "{} (urgency {:.1})",
            recommended_action.as_str(),
            urgency_score
        ))
    } else {
        redactor.scrub(&format!(
            "{}: {} (urgency {:.1})",
            scrubbed_app.as_str(),
            recommended_action.as_str(),
            urgency_score
        ))
    };

    Ok(ScreenTriageView {
        spoke_id: None,
        actionable: actionable_prob >= 0.5,
        actionable_prob: actionable_prob as f32,
        recommended_action,
        urgency_score: urgency_score as f32,
        app_name: scrubbed_app,
        summary_label,
        captured_at_ms,
        latency_ms,
        blocked_by_privacy: false,
    })
}

pub fn blocked_privacy_verdict(
    app_name: &str,
    captured_at_ms: u64,
    redactor: &SecretRedactor,
) -> ScreenTriageView {
    let scrubbed_app = redactor.scrub(app_name);
    let summary_label = if scrubbed_app.as_str().trim().is_empty() {
        redactor.scrub("blocked by privacy guard")
    } else {
        redactor.scrub(&format!(
            "{}: blocked by privacy guard",
            scrubbed_app.as_str()
        ))
    };

    ScreenTriageView {
        spoke_id: None,
        actionable: false,
        actionable_prob: 0.0,
        recommended_action: ScreenAction::NoAction,
        urgency_score: 0.0,
        app_name: scrubbed_app,
        summary_label,
        captured_at_ms,
        latency_ms: 0,
        blocked_by_privacy: true,
    }
}

fn is_valid_image_data_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("data:image/") else {
        return false;
    };
    let Some((subtype, payload)) = rest.split_once(";base64,") else {
        return false;
    };
    !subtype.is_empty()
        && !subtype.chars().any(char::is_whitespace)
        && !payload.trim().is_empty()
}

fn validate_unit_interval(question: &'static str, value: f64) -> Result<f64, ScreenError> {
    if !value.is_finite() || !(0.0..=1.0).contains(&value) {
        return Err(ScreenError::InvalidProbability { question, value });
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secrecy::SealedSecret;

    #[test]
    fn deserializes_p2_0_multimodal_response_with_object_legend_and_zero_confidence() {
        let raw = r#"{
            "model": "clef-flash-9b",
            "answers": {
                "actionable": {
                    "type": "noul",
                    "noul": 0.91
                },
                "recommended_action": {
                    "type": "choice",
                    "choice": "notify_warning",
                    "probabilities": {
                        "no_action": 0.02,
                        "notify_warning": 0.87,
                        "notify_error": 0.07,
                        "prompt_user": 0.03,
                        "alert_halted": 0.01
                    },
                    "confidence": 0.87
                },
                "urgency": {
                    "type": "score",
                    "score": 2.4,
                    "legend": {
                        "0": "Calm",
                        "1": "Low",
                        "2": "Moderate",
                        "3": "High",
                        "4": "Critical"
                    },
                    "probabilities": {
                        "0": 0.05,
                        "1": 0.15,
                        "2": 0.35,
                        "3": 0.25,
                        "4": 0.20
                    },
                    "confidence": 0.0
                }
            },
            "usage": {
                "input_tokens": 512,
                "output_tokens": 0
            }
        }"#;

        let parsed: SystemOneResponse = serde_json::from_str(raw).expect("parse response");
        assert_eq!(parsed.model, "clef-flash-9b");
        assert_eq!(parsed.usage.input_tokens, 512);
        assert_eq!(parsed.usage.output_tokens, 0);

        let redactor = SecretRedactor::with_default_blocklist();
        let view = parse_screen_triage_response(&parsed, "Terminal", 1_700_000_000_000, 148, &redactor)
            .expect("valid triage view");

        assert!(view.actionable);
        assert!((view.actionable_prob - 0.91_f32).abs() < 1e-5);
        assert_eq!(view.recommended_action, ScreenAction::NotifyWarning);
        assert!((view.urgency_score - 2.4_f32).abs() < 1e-5);
        assert_eq!(view.app_name.as_str(), "Terminal");
        assert_eq!(view.captured_at_ms, 1_700_000_000_000);
        assert_eq!(view.latency_ms, 148);
        assert!(!view.blocked_by_privacy);
    }

    #[test]
    fn build_screen_triage_request_serializes_images_array_and_rejects_bad_urls() {
        let req = build_screen_triage_request("disk warning on studio-mac", "data:image/jpeg;base64,/9j/4AAQ")
            .expect("valid request");
        let value = serde_json::to_value(&req).expect("serialize request");
        assert!(value.get("images").is_some());
        assert!(value.get("image").is_none());
        assert_eq!(value["images"][0], "data:image/jpeg;base64,/9j/4AAQ");
        assert_eq!(value["questions"].as_object().expect("questions map").len(), 3);

        assert!(matches!(
            build_screen_triage_request("state", "https://example.com/a.jpg"),
            Err(ScreenError::InvalidImageDataUrl { index: 0 })
        ));
        assert!(matches!(
            build_screen_triage_request("state", "data:text/plain;base64,SGVsbG8="),
            Err(ScreenError::InvalidImageDataUrl { index: 0 })
        ));
        assert!(matches!(
            build_screen_triage_request("state", "data:image/jpeg;base64,   "),
            Err(ScreenError::InvalidImageDataUrl { index: 0 })
        ));
        assert!(matches!(
            build_screen_triage_request("state", "data:image/;base64,AAAA"),
            Err(ScreenError::InvalidImageDataUrl { index: 0 })
        ));
    }

    #[test]
    fn request_validate_enforces_question_and_criteria_bounds() {
        let empty = SystemOneRequest {
            state: "idle".to_string(),
            images: Vec::new(),
            questions: BTreeMap::new(),
        };
        assert_eq!(empty.validate(), Err(ScreenError::EmptyQuestions));
        let empty_json = serde_json::to_value(&empty).expect("serialize empty");
        assert!(empty_json.get("images").is_none());

        let mut too_many = BTreeMap::new();
        for idx in 0..=MAX_SYSTEM_ONE_QUESTIONS {
            too_many.insert(
                format!("q{idx}"),
                SystemOneQuestion::Noul {
                    instructions: "ok".to_string(),
                },
            );
        }
        assert!(matches!(
            SystemOneRequest {
                state: "s".to_string(),
                images: Vec::new(),
                questions: too_many,
            }
            .validate(),
            Err(ScreenError::TooManyQuestions { .. })
        ));

        let mut single_choice = BTreeMap::new();
        single_choice.insert("only_one".to_string(), "one".to_string());
        let mut questions = BTreeMap::new();
        questions.insert(
            "c".to_string(),
            SystemOneQuestion::Choice {
                instructions: "pick".to_string(),
                criteria: single_choice,
            },
        );
        assert!(matches!(
            SystemOneRequest {
                state: "s".to_string(),
                images: Vec::new(),
                questions,
            }
            .validate(),
            Err(ScreenError::InvalidChoiceCriteria { count: 1, .. })
        ));

        let mut score_questions = BTreeMap::new();
        score_questions.insert(
            "s".to_string(),
            SystemOneQuestion::Score {
                instructions: "rate".to_string(),
                criteria: vec!["0".to_string(); 11],
            },
        );
        assert!(matches!(
            SystemOneRequest {
                state: "s".to_string(),
                images: Vec::new(),
                questions: score_questions,
            }
            .validate(),
            Err(ScreenError::InvalidScoreCriteria { count: 11, .. })
        ));
    }

    #[test]
    fn parse_screen_triage_response_rejects_invalid_numbers_and_scrubs_secrets() {
        let redactor = SecretRedactor::with_default_blocklist();
        let secret = SealedSecret::new("tok-secret-999".to_string());
        let _reg = redactor.register_secret(&secret);

        let make_response = |noul: f64, choice_prob: f64, score: f64, score_conf: f64| {
            let mut answers = BTreeMap::new();
            answers.insert(ACTIONABLE_QUESTION.to_string(), SystemOneAnswer::Noul { noul });
            let mut choice_probs = BTreeMap::new();
            choice_probs.insert("no_action".to_string(), choice_prob);
            choice_probs.insert("notify_error".to_string(), 1.0 - choice_prob.clamp(0.0, 1.0));
            answers.insert(
                RECOMMENDED_ACTION_QUESTION.to_string(),
                SystemOneAnswer::Choice {
                    choice: "notify_error".to_string(),
                    probabilities: choice_probs,
                    confidence: 0.7,
                },
            );
            let mut legend = BTreeMap::new();
            for i in 0..5 {
                legend.insert(i.to_string(), format!("L{i}"));
            }
            let mut score_probs = BTreeMap::new();
            score_probs.insert("0".to_string(), 0.2);
            score_probs.insert("4".to_string(), 0.8);
            answers.insert(
                URGENCY_QUESTION.to_string(),
                SystemOneAnswer::Score {
                    score,
                    legend,
                    probabilities: score_probs,
                    confidence: score_conf,
                },
            );
            SystemOneResponse {
                model: "clef-flash-9b".to_string(),
                answers,
                usage: SystemOneUsage {
                    input_tokens: 10,
                    output_tokens: 0,
                },
            }
        };

        let scrubbed = parse_screen_triage_response(
            &make_response(0.49, 0.2, 1.0, 0.0),
            "app tok-secret-999 ops_leak123",
            50,
            25,
            &redactor,
        )
        .expect("valid response");
        assert!(!scrubbed.actionable);
        assert!(!scrubbed.app_name.as_str().contains("tok-secret-999"));
        assert!(!scrubbed.app_name.as_str().contains("ops_leak123"));
        assert!(!scrubbed.summary_label.as_str().contains("tok-secret-999"));
        assert!(!scrubbed.summary_label.as_str().contains("ops_leak123"));

        assert!(matches!(
            parse_screen_triage_response(&make_response(f64::NAN, 0.2, 1.0, 0.5), "app", 0, 1, &redactor),
            Err(ScreenError::InvalidProbability { question: ACTIONABLE_QUESTION, .. })
        ));
        assert!(matches!(
            parse_screen_triage_response(&make_response(f64::INFINITY, 0.2, 1.0, 0.5), "app", 0, 1, &redactor),
            Err(ScreenError::InvalidProbability { question: ACTIONABLE_QUESTION, .. })
        ));
        assert!(matches!(
            parse_screen_triage_response(&make_response(0.5, 1.2, 1.0, 0.5), "app", 0, 1, &redactor),
            Err(ScreenError::InvalidProbability { question: RECOMMENDED_ACTION_QUESTION, .. })
        ));
        assert!(matches!(
            parse_screen_triage_response(&make_response(0.5, 0.2, 4.1, 0.5), "app", 0, 1, &redactor),
            Err(ScreenError::InvalidScore { question: URGENCY_QUESTION, .. })
        ));
        assert!(matches!(
            parse_screen_triage_response(&make_response(0.5, 0.2, -0.1, 0.5), "app", 0, 1, &redactor),
            Err(ScreenError::InvalidScore { question: URGENCY_QUESTION, .. })
        ));
        assert!(matches!(
            parse_screen_triage_response(&make_response(0.5, 0.2, 1.0, f64::NAN), "app", 0, 1, &redactor),
            Err(ScreenError::InvalidProbability { question: URGENCY_QUESTION, .. })
        ));
    }

    #[test]
    fn blocked_privacy_verdict_sets_flag_and_scrubs_app_name() {
        let redactor = SecretRedactor::with_default_blocklist();
        let secret = SealedSecret::new("vault-pw-123".to_string());
        let _reg = redactor.register_secret(&secret);

        let verdict = blocked_privacy_verdict("1Password vault-pw-123", 999, &redactor);
        assert!(verdict.blocked_by_privacy);
        assert!(!verdict.actionable);
        assert_eq!(verdict.recommended_action, ScreenAction::NoAction);
        assert_eq!(verdict.captured_at_ms, 999);
        assert_eq!(verdict.latency_ms, 0);
        assert!(!verdict.app_name.as_str().contains("vault-pw-123"));
        assert!(!verdict.summary_label.as_str().contains("vault-pw-123"));
    }
}
