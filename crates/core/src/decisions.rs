use crate::fleet::{FleetRoster, SpokeId};
use crate::secrecy::ScrubbedText;
use sha2::{Digest, Sha256};
use thiserror::Error;

#[derive(Debug, Error, Clone, PartialEq)]
pub enum DecisionError {
    #[error("invalid raw logprob {0}")]
    InvalidLogprob(f32),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompiledSystemPrefix {
    text: String,
    sha256: [u8; 32],
}

impl CompiledSystemPrefix {
    pub fn new(text: impl Into<String>) -> Self {
        let text = text.into();
        let digest = Sha256::digest(text.as_bytes());
        let mut sha256 = [0u8; 32];
        sha256.copy_from_slice(&digest);
        Self { text, sha256 }
    }

    pub fn phase1_evaristo_router() -> Self {
        Self::new(
            "Route the user utterance to a single fleet intent token: \
             T=check_tests, L=inspect_logs, F=focus_node, G=sync_git, \
             S=status_summary, H=halt_automation, A=screen_triage.",
        )
    }

    pub fn as_str(&self) -> &str {
        &self.text
    }

    pub fn sha256(&self) -> [u8; 32] {
        self.sha256
    }

    pub fn matches_bytes(&self, candidate: &str) -> bool {
        let digest = Sha256::digest(candidate.as_bytes());
        digest.as_slice() == self.sha256.as_slice()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, PartialOrd)]
pub struct RawLogprob(f32);

impl RawLogprob {
    pub fn try_new(value: f32) -> Result<Self, DecisionError> {
        if !value.is_finite() || value > 0.0 {
            return Err(DecisionError::InvalidLogprob(value));
        }
        Ok(Self(value))
    }

    pub const fn nats(self) -> f32 {
        self.0
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct TokenLogprob {
    pub token: String,
    pub logprob: RawLogprob,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActionRisk {
    ReadOnly,
    Mutating,
    Destructive,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FleetIntent {
    CheckTests,
    InspectLogs,
    FocusNode,
    SyncGit,
    StatusSummary,
    HaltAutomation,
    ScreenTriageActionable,
}

impl FleetIntent {
    pub fn from_token(token: &str) -> Option<Self> {
        match token.trim() {
            "T" | "check_tests" => Some(Self::CheckTests),
            "L" | "inspect_logs" => Some(Self::InspectLogs),
            "F" | "focus_node" => Some(Self::FocusNode),
            "G" | "sync_git" => Some(Self::SyncGit),
            "S" | "status_summary" => Some(Self::StatusSummary),
            "H" | "halt_automation" => Some(Self::HaltAutomation),
            "A" | "screen_triage" => Some(Self::ScreenTriageActionable),
            _ => None,
        }
    }

    pub fn risk(self) -> ActionRisk {
        match self {
            Self::CheckTests
            | Self::InspectLogs
            | Self::StatusSummary
            | Self::ScreenTriageActionable => ActionRisk::ReadOnly,
            Self::FocusNode | Self::SyncGit => ActionRisk::Mutating,
            Self::HaltAutomation => ActionRisk::Destructive,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum DecisionOutcome {
    Execute {
        intent: FleetIntent,
        target: Option<SpokeId>,
        top1_logprob: RawLogprob,
        margin_nats: f32,
    },
    Clarify {
        candidates: Vec<FleetIntent>,
        top1_logprob: RawLogprob,
        margin_nats: f32,
    },
    Abstain {
        top1_logprob: Option<RawLogprob>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ConfidenceGate {
    pub min_top1_logprob: f32,
    pub min_margin_read_only_nats: f32,
    pub min_margin_mutating_nats: f32,
    pub min_margin_destructive_nats: f32,
}

impl Default for ConfidenceGate {
    fn default() -> Self {
        Self {
            min_top1_logprob: -0.50,
            min_margin_read_only_nats: 0.60,
            min_margin_mutating_nats: 1.00,
            min_margin_destructive_nats: 1.60,
        }
    }
}

impl ConfidenceGate {
    pub fn min_margin_for(&self, risk: ActionRisk) -> f32 {
        match risk {
            ActionRisk::ReadOnly => self.min_margin_read_only_nats,
            ActionRisk::Mutating => self.min_margin_mutating_nats,
            ActionRisk::Destructive => self.min_margin_destructive_nats,
        }
    }

    pub fn evaluate(
        &self,
        candidates: &[TokenLogprob],
        target: Option<SpokeId>,
    ) -> DecisionOutcome {
        let mut sorted: Vec<&TokenLogprob> = candidates.iter().collect();
        sorted.sort_by(|a, b| b.logprob.nats().total_cmp(&a.logprob.nats()));

        let Some(top1) = sorted.first().copied() else {
            return DecisionOutcome::Abstain { top1_logprob: None };
        };
        let Some(intent) = FleetIntent::from_token(&top1.token) else {
            return DecisionOutcome::Abstain {
                top1_logprob: Some(top1.logprob),
            };
        };

        let runner_up = sorted
            .iter()
            .skip(1)
            .copied()
            .find(|c| FleetIntent::from_token(&c.token) != Some(intent));

        let runner_up_lp = match runner_up {
            Some(comp) => comp.logprob.nats(),
            None if top1.logprob.nats() == 0.0 => f32::NEG_INFINITY,
            None => (1.0_f64 - (top1.logprob.nats() as f64).exp())
                .max(f64::MIN_POSITIVE)
                .ln() as f32,
        };
        let margin_nats = top1.logprob.nats() - runner_up_lp;

        let mut options = vec![intent];
        if let Some(alt_intent) = runner_up.and_then(|c| FleetIntent::from_token(&c.token)) {
            options.push(alt_intent);
        }

        if top1.logprob.nats() < self.min_top1_logprob
            || margin_nats < self.min_margin_for(intent.risk())
        {
            DecisionOutcome::Clarify {
                candidates: options,
                top1_logprob: top1.logprob,
                margin_nats,
            }
        } else {
            DecisionOutcome::Execute {
                intent,
                target,
                top1_logprob: top1.logprob,
                margin_nats,
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NormalizedUtterance {
    pub canonical_text: String,
    pub resolved_targets: Vec<SpokeId>,
}

const ORDINAL_WORDS: &[(u8, &[&str])] = &[
    (1, &["1", "one", "uno", "una", "first", "primero", "primera"]),
    (2, &["2", "two", "dos", "second", "segundo", "segunda"]),
    (3, &["3", "three", "tres", "third", "tercero", "tercera"]),
    (4, &["4", "four", "cuatro", "fourth", "cuarto", "cuarta"]),
    (5, &["5", "five", "cinco", "fifth", "quinto", "quinta"]),
    (6, &["6", "six", "seis", "sixth", "sexto", "sexta"]),
    (7, &["7", "seven", "siete", "seventh", "septimo", "séptimo"]),
    (8, &["8", "eight", "ocho", "eighth", "octavo", "octava"]),
    (9, &["9", "nine", "nueve", "ninth", "noveno", "novena"]),
];

const NODE_MARKERS: &[&str] = &[
    "no",
    "no.",
    "node",
    "nodo",
    "num",
    "num.",
    "number",
    "numero",
    "número",
];

fn split_affixes(raw: &str) -> (&str, &str, &str) {
    let start = raw
        .find(|c: char| c.is_alphanumeric())
        .unwrap_or(raw.len());
    let end = raw
        .rfind(|c: char| c.is_alphanumeric())
        .map(|idx| idx + raw[idx..].chars().next().map(char::len_utf8).unwrap_or(0))
        .unwrap_or(start);
    (&raw[..start], &raw[start..end], &raw[end..])
}

fn parse_ordinal_word(core: &str) -> Option<u8> {
    let cleaned = core.to_lowercase();
    if cleaned.is_empty() {
        return None;
    }
    for (num, words) in ORDINAL_WORDS {
        if words.iter().any(|w| *w == cleaned) {
            return Some(*num);
        }
    }
    cleaned.parse::<u8>().ok().filter(|n| *n > 0)
}

fn is_node_marker(core: &str) -> bool {
    let lowered = core.to_lowercase();
    NODE_MARKERS
        .iter()
        .any(|m| *m == lowered || m.trim_end_matches('.') == lowered)
}

fn parse_compact_marker_ordinal(core: &str) -> Option<u8> {
    let lowered = core.to_lowercase();
    for marker in ["no.", "num.", "node", "nodo", "number", "numero", "número", "no", "num"] {
        if let Some(rest) = lowered.strip_prefix(marker) {
            if !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()) {
                return rest.parse::<u8>().ok().filter(|n| *n > 0);
            }
        }
    }
    None
}

fn find_node_by_ordinal(roster: &FleetRoster, ordinal: u8) -> Option<&SpokeId> {
    roster
        .nodes
        .iter()
        .find(|n| n.ordinal == Some(ordinal) && n.online)
        .or_else(|| roster.nodes.iter().find(|n| n.ordinal == Some(ordinal)))
        .map(|n| &n.id)
}

pub fn normalize_parakeet_aliases(utterance: &str, roster: &FleetRoster) -> String {
    let tokens: Vec<&str> = utterance.split_whitespace().collect();
    let mut out = Vec::with_capacity(tokens.len());
    let mut i = 0;

    while i < tokens.len() {
        let (lead, core, trail) = split_affixes(tokens[i]);
        if let Some(ordinal) = parse_compact_marker_ordinal(core) {
            if let Some(id) = find_node_by_ordinal(roster, ordinal) {
                out.push(format!("{lead}{}{trail}", id.as_str()));
                i += 1;
                continue;
            }
        }
        if i + 1 < tokens.len() && is_node_marker(core) {
            let (next_lead, next_core, next_trail) = split_affixes(tokens[i + 1]);
            if next_lead.is_empty() {
                if let Some(ordinal) = parse_ordinal_word(next_core) {
                    if let Some(id) = find_node_by_ordinal(roster, ordinal) {
                        out.push(format!("{lead}{}{next_trail}", id.as_str()));
                        i += 2;
                        continue;
                    }
                }
            }
        }
        out.push(tokens[i].to_string());
        i += 1;
    }

    out.join(" ")
}

fn contains_phrase_word_bounded(haystack: &str, needle: &str) -> bool {
    let mut offset = 0;
    while let Some(rel) = haystack[offset..].find(needle) {
        let start = offset + rel;
        let end = start + needle.len();
        let left_ok = haystack[..start]
            .chars()
            .next_back()
            .map(|c| !c.is_alphanumeric() && c != '_')
            .unwrap_or(true);
        let right_ok = haystack[end..]
            .chars()
            .next()
            .map(|c| !c.is_alphanumeric() && c != '_')
            .unwrap_or(true);
        if left_ok && right_ok {
            return true;
        }
        offset = start + haystack[start..].chars().next().map(char::len_utf8).unwrap_or(1);
    }
    false
}

pub fn resolve_spoken_node(transcript: &ScrubbedText, roster: &FleetRoster) -> NormalizedUtterance {
    let canonical_text = normalize_parakeet_aliases(transcript.as_str(), roster);
    let lowered = canonical_text.to_lowercase();
    let mut resolved_targets = Vec::new();

    for node in &roster.nodes {
        let id_lower = node.id.as_str().to_lowercase();
        let name_lower = node.display_name.to_lowercase();
        let alias_match = node
            .aliases
            .iter()
            .any(|a| !a.is_empty() && contains_phrase_word_bounded(&lowered, &a.to_lowercase()));
        if contains_phrase_word_bounded(&lowered, &id_lower)
            || (!name_lower.is_empty() && contains_phrase_word_bounded(&lowered, &name_lower))
            || alias_match
        {
            resolved_targets.push(node.id.clone());
        }
    }

    NormalizedUtterance {
        canonical_text,
        resolved_targets,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::TopologyNode;

    fn sample_roster() -> FleetRoster {
        FleetRoster {
            generation: 1,
            nodes: vec![
                TopologyNode {
                    id: SpokeId::parse("node1-mac").expect("id"),
                    display_name: "Node 1 Mac".to_string(),
                    ordinal: Some(1),
                    aliases: vec!["brain".to_string()],
                    dual_boot_pair: None,
                    online: true,
                },
                TopologyNode {
                    id: SpokeId::parse("node2-mac").expect("id"),
                    display_name: "Node 2 Mac".to_string(),
                    ordinal: Some(2),
                    aliases: vec!["hub".to_string()],
                    dual_boot_pair: None,
                    online: true,
                },
                TopologyNode {
                    id: SpokeId::parse("node3-win").expect("id"),
                    display_name: "Node 3 Win".to_string(),
                    ordinal: Some(3),
                    aliases: vec!["windows".to_string()],
                    dual_boot_pair: Some(SpokeId::parse("node3-omarchy").expect("id")),
                    online: false,
                },
                TopologyNode {
                    id: SpokeId::parse("node3-omarchy").expect("id"),
                    display_name: "Node 3 Omarchy".to_string(),
                    ordinal: Some(3),
                    aliases: vec!["compute".to_string()],
                    dual_boot_pair: Some(SpokeId::parse("node3-win").expect("id")),
                    online: true,
                },
            ],
        }
    }

    #[test]
    fn compiled_prefix_digest_verifies_byte_identity() {
        let prefix = CompiledSystemPrefix::phase1_evaristo_router();
        assert!(prefix.matches_bytes(prefix.as_str()));
        assert!(!prefix.matches_bytes(&format!("{} ", prefix.as_str())));
    }

    #[test]
    fn confidence_gate_picks_true_top1_and_guards_unrecognized_and_single_candidates() {
        let gate = ConfidenceGate::default();

        let unsorted = [
            TokenLogprob {
                token: "L".to_string(),
                logprob: RawLogprob::try_new(-0.95).expect("lp"),
            },
            TokenLogprob {
                token: "T".to_string(),
                logprob: RawLogprob::try_new(-0.20).expect("lp"),
            },
        ];
        assert!(matches!(
            gate.evaluate(&unsorted, None),
            DecisionOutcome::Execute {
                intent: FleetIntent::CheckTests,
                ..
            }
        ));

        let vs_unknown = [
            TokenLogprob {
                token: "H".to_string(),
                logprob: RawLogprob::try_new(-0.45).expect("lp"),
            },
            TokenLogprob {
                token: "UNKNOWN_TOK".to_string(),
                logprob: RawLogprob::try_new(-0.46).expect("lp"),
            },
        ];
        assert!(matches!(
            gate.evaluate(&vs_unknown, None),
            DecisionOutcome::Clarify { .. }
        ));

        let single_destructive = [TokenLogprob {
            token: "H".to_string(),
            logprob: RawLogprob::try_new(-0.49).expect("lp"),
        }];
        let outcome = gate.evaluate(&single_destructive, None);
        assert!(matches!(outcome, DecisionOutcome::Clarify { .. }));
        if let DecisionOutcome::Clarify { margin_nats, .. } = outcome {
            assert!(margin_nats.is_finite());
        }
    }

    #[test]
    fn raw_logprob_rejects_positive_and_non_finite() {
        assert!(RawLogprob::try_new(0.0).is_ok());
        assert!(RawLogprob::try_new(-0.5).is_ok());
        assert!(RawLogprob::try_new(0.01).is_err());
        assert!(RawLogprob::try_new(f32::NAN).is_err());
        assert!(RawLogprob::try_new(f32::NEG_INFINITY).is_err());
    }

    #[test]
    fn normalizes_parakeet_aliases_prefers_online_and_uses_word_boundaries() {
        let roster = sample_roster();
        assert_eq!(
            normalize_parakeet_aliases("check No 2 logs", &roster),
            "check node2-mac logs"
        );
        assert_eq!(
            normalize_parakeet_aliases("check No.2 and (node 2)", &roster),
            "check node2-mac and (node2-mac)"
        );
        assert_eq!(
            normalize_parakeet_aliases("ping node2", &roster),
            "ping node2-mac"
        );
        assert_eq!(
            normalize_parakeet_aliases("revisa el nodo dos,", &roster),
            "revisa el node2-mac,"
        );
        assert_eq!(
            normalize_parakeet_aliases("abre número tres", &roster),
            "abre node3-omarchy"
        );

        let gh = resolve_spoken_node(&ScrubbedText::from_static("check github status"), &roster);
        assert!(gh.resolved_targets.is_empty());

        let hub = resolve_spoken_node(&ScrubbedText::from_static("check the hub status"), &roster);
        assert_eq!(hub.resolved_targets, vec![SpokeId::parse("node2-mac").expect("id")]);
    }
}
