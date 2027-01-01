use crate::fleet::{FleetRoster, SpokeId};
use crate::secrecy::ScrubbedText;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;
use ts_rs::TS;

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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum FleetIntent {
    CheckTests,
    InspectLogs,
    FocusNode,
    SyncGit,
    StatusSummary,
    HaltAutomation,
    #[serde(rename = "screen_triage")]
    ScreenTriageActionable,
}

impl FleetIntent {
    pub const ALL: &'static [Self] = &[
        Self::CheckTests,
        Self::InspectLogs,
        Self::FocusNode,
        Self::SyncGit,
        Self::StatusSummary,
        Self::HaltAutomation,
        Self::ScreenTriageActionable,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::CheckTests => "check_tests",
            Self::InspectLogs => "inspect_logs",
            Self::FocusNode => "focus_node",
            Self::SyncGit => "sync_git",
            Self::StatusSummary => "status_summary",
            Self::HaltAutomation => "halt_automation",
            Self::ScreenTriageActionable => "screen_triage",
        }
    }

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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum DecisionSource {
    LogprobModel,
    DirectAction,
    QuickRuleFallback,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum TargetMatchKind {
    ExplicitId,
    Ordinal,
    DisplayName,
    Hostname,
    Alias,
    ScopedSheet,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedNodeMention {
    pub spoke_id: SpokeId,
    pub match_kind: TargetMatchKind,
    pub matched_text: String,
    pub byte_start: usize,
    pub byte_end: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirectiveClause {
    pub clause_index: usize,
    pub canonical_text: String,
    pub targets: Vec<ResolvedNodeMention>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UtterancePlan {
    pub canonical_text: String,
    pub clauses: Vec<DirectiveClause>,
    pub all_targets: Vec<SpokeId>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ClauseDecision {
    Execute {
        intent: FleetIntent,
        targets: Vec<SpokeId>,
        clause_text: String,
        top1_logprob: Option<RawLogprob>,
        margin_nats: Option<f32>,
    },
    Clarify {
        candidates: Vec<FleetIntent>,
        targets: Vec<SpokeId>,
        clause_text: String,
        top1_logprob: Option<RawLogprob>,
        margin_nats: Option<f32>,
    },
    Abstain {
        targets: Vec<SpokeId>,
        clause_text: String,
        top1_logprob: Option<RawLogprob>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct FleetDecisionBatch {
    pub source: DecisionSource,
    pub canonical_text: String,
    pub all_targets: Vec<SpokeId>,
    pub focus_sheet: Option<SpokeId>,
    pub clauses: Vec<ClauseDecision>,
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

fn parse_compact_marker_ordinal(core: &str, raw_token: &str) -> Option<u8> {
    let trimmed = raw_token.trim_start_matches(['(', '[', '{', '"', '\'']);
    if let Some(rest) = trimmed.strip_prefix('#') {
        let digits_len = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digits_len > 0 {
            let tail = &rest[digits_len..];
            if tail.chars().all(|c| !c.is_alphanumeric()) {
                return rest[..digits_len].parse::<u8>().ok().filter(|n| *n > 0);
            }
        }
    }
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

fn normalize_with_ordinal_mentions(
    utterance: &str,
    roster: &FleetRoster,
) -> (String, Vec<ResolvedNodeMention>) {
    let tokens: Vec<&str> = utterance.split_whitespace().collect();
    let mut out = String::new();
    let mut mentions = Vec::new();
    let mut i = 0;

    while i < tokens.len() {
        if !out.is_empty() {
            out.push(' ');
        }
        let (lead, core, trail) = split_affixes(tokens[i]);
        if let Some(ordinal) = parse_compact_marker_ordinal(core, tokens[i]) {
            if let Some(id) = find_node_by_ordinal(roster, ordinal) {
                let effective_lead = if tokens[i].starts_with('#') {
                    ""
                } else {
                    lead
                };
                out.push_str(effective_lead);
                let byte_start = out.len();
                out.push_str(id.as_str());
                let byte_end = out.len();
                out.push_str(trail);
                mentions.push(ResolvedNodeMention {
                    spoke_id: id.clone(),
                    match_kind: TargetMatchKind::Ordinal,
                    matched_text: tokens[i].to_string(),
                    byte_start,
                    byte_end,
                });
                i += 1;
                continue;
            }
        }
        if i + 1 < tokens.len() && is_node_marker(core) {
            let (next_lead, next_core, next_trail) = split_affixes(tokens[i + 1]);
            if next_lead.is_empty() {
                if let Some(ordinal) = parse_ordinal_word(next_core) {
                    if let Some(id) = find_node_by_ordinal(roster, ordinal) {
                        out.push_str(lead);
                        let byte_start = out.len();
                        out.push_str(id.as_str());
                        let byte_end = out.len();
                        out.push_str(next_trail);
                        mentions.push(ResolvedNodeMention {
                            spoke_id: id.clone(),
                            match_kind: TargetMatchKind::Ordinal,
                            matched_text: format!("{} {}", tokens[i], tokens[i + 1]),
                            byte_start,
                            byte_end,
                        });
                        i += 2;
                        continue;
                    }
                }
            }
        }
        out.push_str(tokens[i]);
        i += 1;
    }

    (out, mentions)
}

pub fn normalize_parakeet_aliases(utterance: &str, roster: &FleetRoster) -> String {
    normalize_with_ordinal_mentions(utterance, roster).0
}

fn find_phrase_spans_word_bounded(haystack: &str, needle: &str) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    if needle.is_empty() {
        return spans;
    }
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
            spans.push((start, end));
        }
        offset = start + haystack[start..].chars().next().map(char::len_utf8).unwrap_or(1);
    }
    spans
}

fn contains_phrase_word_bounded(haystack: &str, needle: &str) -> bool {
    !find_phrase_spans_word_bounded(haystack, needle).is_empty()
}

fn prefer_online_partner(node_id: &SpokeId, roster: &FleetRoster) -> SpokeId {
    let Some(node) = roster.nodes.iter().find(|n| &n.id == node_id) else {
        return node_id.clone();
    };
    if node.online {
        return node.id.clone();
    }
    if let Some(partner_id) = &node.dual_boot_pair {
        if roster
            .nodes
            .iter()
            .any(|n| &n.id == partner_id && n.online)
        {
            return partner_id.clone();
        }
    }
    node.id.clone()
}

fn match_kind_rank(kind: TargetMatchKind) -> u8 {
    match kind {
        TargetMatchKind::Ordinal => 5,
        TargetMatchKind::ExplicitId => 4,
        TargetMatchKind::DisplayName => 3,
        TargetMatchKind::Hostname => 2,
        TargetMatchKind::Alias => 1,
        TargetMatchKind::ScopedSheet => 0,
    }
}

fn collect_all_mentions(
    canonical: &str,
    ordinal_mentions: Vec<ResolvedNodeMention>,
    roster: &FleetRoster,
) -> Vec<ResolvedNodeMention> {
    let mut accepted = ordinal_mentions;
    let lowered = canonical.to_lowercase();
    let lower_to_orig_end = |byte_pos: usize| -> usize {
        if canonical.is_ascii() {
            return byte_pos;
        }
        let lower_prefix_chars = lowered[..byte_pos].chars().count();
        canonical
            .char_indices()
            .nth(lower_prefix_chars)
            .map(|(idx, _)| idx)
            .unwrap_or(canonical.len())
    };

    let mut candidates: Vec<(usize, usize, u8, ResolvedNodeMention)> = Vec::new();
    for node in &roster.nodes {
        let mut patterns: Vec<(String, TargetMatchKind)> = Vec::new();
        patterns.push((node.id.as_str().to_lowercase(), TargetMatchKind::ExplicitId));
        if !node.display_name.trim().is_empty() {
            patterns.push((
                node.display_name.trim().to_lowercase(),
                TargetMatchKind::DisplayName,
            ));
        }
        patterns.push((
            format!("{}.local", node.id.as_str().to_lowercase()),
            TargetMatchKind::Hostname,
        ));
        for alias in &node.aliases {
            let trimmed = alias.trim().to_lowercase();
            if trimmed.chars().count() < 2 {
                continue;
            }
            let kind = if trimmed.ends_with(".local") {
                TargetMatchKind::Hostname
            } else {
                TargetMatchKind::Alias
            };
            patterns.push((trimmed, kind));
        }

        for (pattern, kind) in patterns {
            for (l_start, l_end) in find_phrase_spans_word_bounded(&lowered, &pattern) {
                let start = lower_to_orig_end(l_start);
                let end = lower_to_orig_end(l_end);
                let resolved_id = match kind {
                    TargetMatchKind::Alias | TargetMatchKind::Ordinal => {
                        prefer_online_partner(&node.id, roster)
                    }
                    _ => node.id.clone(),
                };
                let span_len = end.saturating_sub(start);
                candidates.push((
                    span_len,
                    usize::from(match_kind_rank(kind)),
                    if node.online { 1 } else { 0 },
                    ResolvedNodeMention {
                        spoke_id: resolved_id,
                        match_kind: kind,
                        matched_text: canonical[start..end].to_string(),
                        byte_start: start,
                        byte_end: end,
                    },
                ));
            }
        }
    }

    candidates.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| b.2.cmp(&a.2))
            .then_with(|| a.3.byte_start.cmp(&b.3.byte_start))
    });

    for (_, _, _, cand) in candidates {
        let overlaps = accepted
            .iter()
            .any(|existing| cand.byte_start < existing.byte_end && cand.byte_end > existing.byte_start);
        if !overlaps {
            accepted.push(cand);
        }
    }
    accepted.sort_by_key(|m| m.byte_start);
    accepted
}

const CLAUSE_CONJUNCTIONS: &[&str] = &[
    "and", "then", "while", "also", "y", "e", "luego", "mientras", "tambien", "también",
];

const PREDICATE_KEYWORDS: &[&str] = &[
    "run", "runs", "running", "check", "checks", "checking", "test", "tests", "pytest", "cargo",
    "bun", "inspect", "log", "logs", "journal", "error", "errors", "triage", "screen",
    "screenshot", "capture", "status", "health", "ping", "summary", "sync", "git", "pull", "push",
    "rebase", "fetch", "focus", "open", "show", "switch", "halt", "stop", "kill", "killswitch",
    "freeze", "pause", "corre", "correr", "ejecuta", "ejecutar", "revisa", "revisar", "prueba",
    "pruebas", "testear", "inspecciona", "inspeccionar", "registro", "registros", "bitacora",
    "bitácora", "triaje", "pantalla", "captura", "estado", "salud", "resumen", "sincroniza",
    "sincronizar", "enfoca", "enfocar", "abre", "abrir", "muestra", "mostrar", "cambia", "cambiar",
    "detener", "deten", "detén", "para", "alto", "apagado",
];

fn has_action_predicate(text: &str, mentions: &[ResolvedNodeMention]) -> bool {
    let mut masked = String::with_capacity(text.len());
    let mut cursor = 0;
    for m in mentions {
        if m.byte_start >= cursor && m.byte_end <= text.len() {
            masked.push_str(&text[cursor..m.byte_start]);
            masked.push(' ');
            cursor = m.byte_end;
        }
    }
    masked.push_str(&text[cursor..]);
    let lowered = masked.to_lowercase();
    lowered
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .any(|tok| !tok.is_empty() && PREDICATE_KEYWORDS.contains(&tok))
}

struct RawSegment {
    start: usize,
    end: usize,
}

fn trim_segment_bounds(text: &str, mut start: usize, mut end: usize) -> Option<RawSegment> {
    while start < end {
        let ch = text[start..end].chars().next()?;
        if ch.is_whitespace() || ch == ',' || ch == ';' {
            start += ch.len_utf8();
        } else {
            break;
        }
    }
    while end > start {
        let ch = text[start..end].chars().next_back()?;
        if ch.is_whitespace() || ch == ',' || ch == ';' {
            end -= ch.len_utf8();
        } else {
            break;
        }
    }
    if start < end {
        Some(RawSegment { start, end })
    } else {
        None
    }
}

fn split_candidate_segments(canonical: &str, mentions: &[ResolvedNodeMention]) -> Vec<RawSegment> {
    let in_mention = |pos: usize| {
        mentions
            .iter()
            .any(|m| pos >= m.byte_start && pos < m.byte_end)
    };

    let mut comma_parts = Vec::new();
    let mut seg_start = 0;
    for (idx, ch) in canonical.char_indices() {
        if (ch == ',' || ch == ';') && !in_mention(idx) {
            if let Some(seg) = trim_segment_bounds(canonical, seg_start, idx) {
                comma_parts.push(seg);
            }
            seg_start = idx + ch.len_utf8();
        }
    }
    if let Some(seg) = trim_segment_bounds(canonical, seg_start, canonical.len()) {
        comma_parts.push(seg);
    }

    let mut segments = Vec::new();
    for part in comma_parts {
        let mut cursor = part.start;
        let mut piece_start = part.start;
        while cursor < part.end {
            while cursor < part.end
                && canonical[cursor..part.end]
                    .chars()
                    .next()
                    .is_some_and(char::is_whitespace)
            {
                cursor += canonical[cursor..part.end]
                    .chars()
                    .next()
                    .map(char::len_utf8)
                    .unwrap_or(1);
            }
            let word_start = cursor;
            while cursor < part.end
                && canonical[cursor..part.end]
                    .chars()
                    .next()
                    .is_some_and(|c| !c.is_whitespace())
            {
                cursor += canonical[cursor..part.end]
                    .chars()
                    .next()
                    .map(char::len_utf8)
                    .unwrap_or(1);
            }
            let word_end = cursor;
            if word_start < word_end && !in_mention(word_start) {
                let lowered = canonical[word_start..word_end].to_lowercase();
                if CLAUSE_CONJUNCTIONS.contains(&lowered.as_str()) {
                    if let Some(seg) = trim_segment_bounds(canonical, piece_start, word_start) {
                        segments.push(seg);
                    }
                    piece_start = word_end;
                }
            }
        }
        if let Some(seg) = trim_segment_bounds(canonical, piece_start, part.end) {
            segments.push(seg);
        }
    }
    segments
}

fn slice_mentions(
    mentions: &[ResolvedNodeMention],
    start: usize,
    end: usize,
) -> Vec<ResolvedNodeMention> {
    mentions
        .iter()
        .filter(|m| m.byte_start >= start && m.byte_end <= end)
        .cloned()
        .collect()
}

pub fn plan_utterance(
    transcript: &ScrubbedText,
    roster: &FleetRoster,
    pinned_target: Option<&SpokeId>,
) -> UtterancePlan {
    let raw = transcript.as_str().trim();
    if raw.is_empty() {
        return UtterancePlan {
            canonical_text: String::new(),
            clauses: Vec::new(),
            all_targets: Vec::new(),
        };
    }

    let (canonical_text, ordinal_mentions) = normalize_with_ordinal_mentions(raw, roster);
    let all_mentions = collect_all_mentions(&canonical_text, ordinal_mentions, roster);
    let raw_segments = split_candidate_segments(&canonical_text, &all_mentions);

    let mut groups: Vec<(usize, usize, bool)> = Vec::with_capacity(raw_segments.len());
    for seg in raw_segments {
        let seg_mentions = slice_mentions(&all_mentions, seg.start, seg.end);
        let has_pred = has_action_predicate(&canonical_text[seg.start..seg.end], &seg_mentions);
        if !has_pred {
            if let Some(prev) = groups.last_mut() {
                if prev.2 {
                    prev.1 = seg.end;
                    continue;
                }
            }
        }
        groups.push((seg.start, seg.end, has_pred));
    }

    let mut merged: Vec<(usize, usize, bool)> = Vec::with_capacity(groups.len());
    let mut pending_prefix: Option<usize> = None;
    for (start, end, has_pred) in groups {
        let effective_start = pending_prefix.take().unwrap_or(start);
        if !has_pred {
            pending_prefix = Some(effective_start);
        } else {
            merged.push((effective_start, end, true));
        }
    }
    if let Some(start) = pending_prefix {
        if let Some(last) = merged.last_mut() {
            last.1 = canonical_text.len();
        } else {
            merged.push((start, canonical_text.len(), false));
        }
    }

    let mut clauses = Vec::with_capacity(merged.len());
    let mut all_targets = Vec::new();
    for (clause_index, (start, end, _)) in merged.into_iter().enumerate() {
        let Some(bounds) = trim_segment_bounds(&canonical_text, start, end) else {
            continue;
        };
        let clause_text = canonical_text[bounds.start..bounds.end].to_string();
        let mut targets: Vec<ResolvedNodeMention> = all_mentions
            .iter()
            .filter(|m| m.byte_start >= bounds.start && m.byte_end <= bounds.end)
            .map(|m| ResolvedNodeMention {
                spoke_id: m.spoke_id.clone(),
                match_kind: m.match_kind,
                matched_text: m.matched_text.clone(),
                byte_start: m.byte_start - bounds.start,
                byte_end: m.byte_end - bounds.start,
            })
            .collect();

        if targets.is_empty() {
            if let Some(pinned) = pinned_target {
                targets.push(ResolvedNodeMention {
                    spoke_id: pinned.clone(),
                    match_kind: TargetMatchKind::ScopedSheet,
                    matched_text: String::new(),
                    byte_start: 0,
                    byte_end: 0,
                });
            }
        }

        for target in &targets {
            if !all_targets.contains(&target.spoke_id) {
                all_targets.push(target.spoke_id.clone());
            }
        }

        clauses.push(DirectiveClause {
            clause_index,
            canonical_text: clause_text,
            targets,
        });
    }

    UtterancePlan {
        canonical_text,
        clauses,
        all_targets,
    }
}

const HALT_PHRASES: &[&str] = &[
    "halt",
    "kill switch",
    "killswitch",
    "emergency stop",
    "stop everything",
    "stop all",
    "detener todo",
    "deten todo",
    "detén todo",
    "apagado de emergencia",
    "para todo",
    "alto total",
];

fn matches_any_phrase(lowered: &str, phrases: &[&str]) -> bool {
    phrases
        .iter()
        .any(|phrase| contains_phrase_word_bounded(lowered, phrase))
}

fn classify_clause_quick_rule(clause_text: &str) -> Option<FleetIntent> {
    let lowered = clause_text.to_lowercase();
    if matches_any_phrase(&lowered, HALT_PHRASES) {
        return Some(FleetIntent::HaltAutomation);
    }
    if matches_any_phrase(
        &lowered,
        &[
            "triage",
            "screen",
            "screenshot",
            "triaje",
            "pantalla",
            "captura",
        ],
    ) {
        return Some(FleetIntent::ScreenTriageActionable);
    }
    if matches_any_phrase(
        &lowered,
        &[
            "test",
            "tests",
            "pytest",
            "cargo test",
            "bun test",
            "prueba",
            "pruebas",
            "testear",
        ],
    ) {
        return Some(FleetIntent::CheckTests);
    }
    if matches_any_phrase(
        &lowered,
        &[
            "log",
            "logs",
            "journal",
            "error",
            "errors",
            "registro",
            "registros",
            "bitacora",
            "bitácora",
        ],
    ) {
        return Some(FleetIntent::InspectLogs);
    }
    if matches_any_phrase(
        &lowered,
        &[
            "sync",
            "git",
            "pull",
            "push",
            "rebase",
            "fetch",
            "sincroniza",
            "sincronizar",
        ],
    ) {
        return Some(FleetIntent::SyncGit);
    }
    if matches_any_phrase(
        &lowered,
        &[
            "status", "health", "ping", "summary", "estado", "salud", "resumen",
        ],
    ) {
        return Some(FleetIntent::StatusSummary);
    }
    if matches_any_phrase(
        &lowered,
        &[
            "focus", "open", "show", "switch", "enfoca", "enfocar", "abre", "abrir", "muestra",
            "mostrar", "cambia", "cambiar",
        ],
    ) {
        return Some(FleetIntent::FocusNode);
    }
    None
}

pub fn select_sheet_focus(clauses: &[ClauseDecision], _all_targets: &[SpokeId]) -> Option<SpokeId> {
    if clauses.iter().any(|c| {
        matches!(
            c,
            ClauseDecision::Execute {
                intent: FleetIntent::HaltAutomation,
                ..
            }
        )
    }) {
        return None;
    }

    for clause in clauses {
        if let ClauseDecision::Execute {
            intent: FleetIntent::FocusNode,
            targets,
            ..
        } = clause
        {
            if let Some(first) = targets.first() {
                return Some(first.clone());
            }
        }
    }

    for clause in clauses {
        if let ClauseDecision::Execute { targets, .. } = clause {
            if let Some(first) = targets.first() {
                return Some(first.clone());
            }
        }
    }

    None
}

pub fn quick_rule_decide(plan: &UtterancePlan) -> FleetDecisionBatch {
    let mut clauses = Vec::with_capacity(plan.clauses.len());
    for clause in &plan.clauses {
        let targets: Vec<SpokeId> = {
            let mut dedup = Vec::new();
            for m in &clause.targets {
                if !dedup.contains(&m.spoke_id) {
                    dedup.push(m.spoke_id.clone());
                }
            }
            dedup
        };
        match classify_clause_quick_rule(&clause.canonical_text) {
            Some(FleetIntent::HaltAutomation) => {
                return FleetDecisionBatch {
                    source: DecisionSource::QuickRuleFallback,
                    canonical_text: plan.canonical_text.clone(),
                    all_targets: Vec::new(),
                    focus_sheet: None,
                    clauses: vec![ClauseDecision::Execute {
                        intent: FleetIntent::HaltAutomation,
                        targets: Vec::new(),
                        clause_text: plan.canonical_text.clone(),
                        top1_logprob: None,
                        margin_nats: None,
                    }],
                };
            }
            Some(intent) => clauses.push(ClauseDecision::Execute {
                intent,
                targets,
                clause_text: clause.canonical_text.clone(),
                top1_logprob: None,
                margin_nats: None,
            }),
            None => clauses.push(ClauseDecision::Abstain {
                targets,
                clause_text: clause.canonical_text.clone(),
                top1_logprob: None,
            }),
        }
    }

    let focus_sheet = select_sheet_focus(&clauses, &plan.all_targets);
    FleetDecisionBatch {
        source: DecisionSource::QuickRuleFallback,
        canonical_text: plan.canonical_text.clone(),
        all_targets: plan.all_targets.clone(),
        focus_sheet,
        clauses,
    }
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

    fn four_node_roster() -> FleetRoster {
        let mut nodes = sample_roster().nodes;
        nodes.push(TopologyNode {
            id: SpokeId::parse("node4-pi").expect("id"),
            display_name: "Node 4 Pi".to_string(),
            ordinal: Some(4),
            aliases: vec!["node4-pi.local".to_string(), "edge".to_string()],
            dual_boot_pair: None,
            online: true,
        });
        FleetRoster {
            generation: 2,
            nodes,
        }
    }

    #[test]
    fn fleet_intent_serde_matches_screen_triage_rename() {
        assert_eq!(FleetIntent::ALL.len(), 7);
        assert_eq!(
            serde_json::to_value(FleetIntent::ScreenTriageActionable).expect("ser"),
            "screen_triage"
        );
        assert_eq!(
            FleetIntent::ScreenTriageActionable.as_str(),
            "screen_triage"
        );
        let back: FleetIntent = serde_json::from_str("\"screen_triage\"").expect("de");
        assert_eq!(back, FleetIntent::ScreenTriageActionable);
    }

    #[test]
    fn plan_utterance_splits_four_node_compound_and_preserves_shared_intent() {
        let roster = four_node_roster();
        let compound = ScrubbedText::from_static(
            "node 1 check tests, node 2 inspect logs, node 3 triage screen, node 4 status",
        );
        let plan = plan_utterance(&compound, &roster, None);
        assert_eq!(plan.clauses.len(), 4);
        assert_eq!(
            plan.all_targets,
            vec![
                SpokeId::parse("node1-mac").expect("id"),
                SpokeId::parse("node2-mac").expect("id"),
                SpokeId::parse("node3-omarchy").expect("id"),
                SpokeId::parse("node4-pi").expect("id"),
            ]
        );
        let batch = quick_rule_decide(&plan);
        assert_eq!(batch.source, DecisionSource::QuickRuleFallback);
        assert_eq!(batch.clauses.len(), 4);
        assert!(matches!(
            &batch.clauses[0],
            ClauseDecision::Execute { intent: FleetIntent::CheckTests, targets, top1_logprob: None, .. }
            if targets == &vec![SpokeId::parse("node1-mac").expect("id")]
        ));
        assert!(matches!(
            &batch.clauses[1],
            ClauseDecision::Execute { intent: FleetIntent::InspectLogs, targets, .. }
            if targets == &vec![SpokeId::parse("node2-mac").expect("id")]
        ));
        assert!(matches!(
            &batch.clauses[2],
            ClauseDecision::Execute { intent: FleetIntent::ScreenTriageActionable, targets, .. }
            if targets == &vec![SpokeId::parse("node3-omarchy").expect("id")]
        ));
        assert!(matches!(
            &batch.clauses[3],
            ClauseDecision::Execute { intent: FleetIntent::StatusSummary, targets, .. }
            if targets == &vec![SpokeId::parse("node4-pi").expect("id")]
        ));
        assert_eq!(batch.focus_sheet, Some(SpokeId::parse("node1-mac").expect("id")));

        let shared = ScrubbedText::from_static("status on node 1 and node 2");
        let shared_plan = plan_utterance(&shared, &roster, None);
        assert_eq!(shared_plan.clauses.len(), 1);
        assert_eq!(
            shared_plan.all_targets,
            vec![
                SpokeId::parse("node1-mac").expect("id"),
                SpokeId::parse("node2-mac").expect("id"),
            ]
        );

        let spanish = ScrubbedText::from_static(
            "revisa los logs en nodo dos y muestra el estado en #4",
        );
        let es_plan = plan_utterance(&spanish, &roster, None);
        assert_eq!(es_plan.clauses.len(), 2);
        let es_batch = quick_rule_decide(&es_plan);
        assert!(matches!(
            &es_batch.clauses[0],
            ClauseDecision::Execute { intent: FleetIntent::InspectLogs, targets, .. }
            if targets == &vec![SpokeId::parse("node2-mac").expect("id")]
        ));
        assert!(matches!(
            &es_batch.clauses[1],
            ClauseDecision::Execute { intent: FleetIntent::StatusSummary, targets, .. }
            if targets == &vec![SpokeId::parse("node4-pi").expect("id")]
        ));
    }

    #[test]
    fn plan_utterance_attaches_pinned_sheet_only_when_clause_lacks_target() {
        let roster = four_node_roster();
        let pinned = SpokeId::parse("node2-mac").expect("id");

        let implicit = plan_utterance(&ScrubbedText::from_static("run tests"), &roster, Some(&pinned));
        assert_eq!(implicit.clauses.len(), 1);
        assert_eq!(implicit.clauses[0].targets.len(), 1);
        assert_eq!(implicit.clauses[0].targets[0].spoke_id, pinned);
        assert_eq!(
            implicit.clauses[0].targets[0].match_kind,
            TargetMatchKind::ScopedSheet
        );

        let explicit = plan_utterance(
            &ScrubbedText::from_static("run tests on node4-pi.local"),
            &roster,
            Some(&pinned),
        );
        assert_eq!(explicit.all_targets, vec![SpokeId::parse("node4-pi").expect("id")]);
        assert_eq!(
            explicit.clauses[0].targets[0].match_kind,
            TargetMatchKind::Hostname
        );
    }

    #[test]
    fn quick_rule_preempts_compound_batch_on_halt_and_handles_abstain_and_focus() {
        let roster = four_node_roster();
        let halted = plan_utterance(
            &ScrubbedText::from_static("node 1 check tests, stop everything"),
            &roster,
            None,
        );
        let halted_batch = quick_rule_decide(&halted);
        assert_eq!(halted_batch.clauses.len(), 1);
        assert_eq!(halted_batch.focus_sheet, None);
        assert!(matches!(
            &halted_batch.clauses[0],
            ClauseDecision::Execute { intent: FleetIntent::HaltAutomation, .. }
        ));

        let focus_plan = plan_utterance(
            &ScrubbedText::from_static("node 1 status, focus node 3"),
            &roster,
            None,
        );
        let focus_batch = quick_rule_decide(&focus_plan);
        assert_eq!(
            focus_batch.focus_sheet,
            Some(SpokeId::parse("node3-omarchy").expect("id"))
        );

        let empty_plan = plan_utterance(&ScrubbedText::from_static("   "), &roster, None);
        assert!(empty_plan.clauses.is_empty());
        assert!(empty_plan.all_targets.is_empty());

        let unknown_plan = plan_utterance(
            &ScrubbedText::from_static("tell me a joke about clouds"),
            &roster,
            None,
        );
        let unknown_batch = quick_rule_decide(&unknown_plan);
        assert_eq!(unknown_batch.focus_sheet, None);
        assert!(matches!(
            &unknown_batch.clauses[0],
            ClauseDecision::Abstain { .. }
        ));
    }
}
