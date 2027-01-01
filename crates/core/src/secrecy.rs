use crate::desktop::{CapturePixelRect, FrameTransform, RedactedRegion, VisibleWindowInfo};
use aho_corasick::{AhoCorasick, AhoCorasickBuilder};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};
use std::fmt;
use std::sync::{Arc, RwLock};
use thiserror::Error;
use ts_rs::TS;
use zeroize::Zeroizing;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum SecretError {
    #[error("invalid op secret reference {raw:?}: {reason}")]
    InvalidSecretRef { raw: String, reason: &'static str },
    #[error("reserved vault {vault:?} rejected by default policy")]
    ReservedVaultRejected { vault: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct OpSecretRef {
    vault: String,
    item: String,
    section: Option<String>,
    field: String,
}

impl OpSecretRef {
    pub fn parse(raw: &str) -> Result<Self, SecretError> {
        Self::parse_inner(raw, false)
    }

    pub fn parse_allowing_personal(raw: &str) -> Result<Self, SecretError> {
        Self::parse_inner(raw, true)
    }

    fn parse_inner(raw: &str, allow_personal: bool) -> Result<Self, SecretError> {
        let trimmed = raw.trim();
        let rest = trimmed
            .strip_prefix("op://")
            .ok_or_else(|| SecretError::InvalidSecretRef {
                raw: trimmed.to_string(),
                reason: "must start with op://",
            })?;

        let parts: Vec<&str> = rest.split('/').collect();
        if parts.len() != 3 && parts.len() != 4 {
            return Err(SecretError::InvalidSecretRef {
                raw: trimmed.to_string(),
                reason: "expected op://<vault>/<item>/[section/]<field>",
            });
        }
        if parts.iter().any(|p| p.trim().is_empty()) {
            return Err(SecretError::InvalidSecretRef {
                raw: trimmed.to_string(),
                reason: "segments must not be empty or whitespace",
            });
        }

        let vault = parts[0];
        let lower_vault = vault.to_ascii_lowercase();
        if !allow_personal && (lower_vault == "personal" || lower_vault == "private") {
            return Err(SecretError::ReservedVaultRejected {
                vault: vault.to_string(),
            });
        }

        let (item, section, field) = if parts.len() == 3 {
            (parts[1], None, parts[2])
        } else {
            (parts[1], Some(parts[2].to_string()), parts[3])
        };

        Ok(Self {
            vault: vault.to_string(),
            item: item.to_string(),
            section,
            field: field.to_string(),
        })
    }

    pub fn vault(&self) -> &str {
        &self.vault
    }

    pub fn item(&self) -> &str {
        &self.item
    }

    pub fn section(&self) -> Option<&str> {
        self.section.as_deref()
    }

    pub fn field(&self) -> &str {
        &self.field
    }

    pub fn canonical_uri(&self) -> String {
        match &self.section {
            Some(section) => format!("op://{}/{}/{}/{}", self.vault, self.item, section, self.field),
            None => format!("op://{}/{}/{}", self.vault, self.item, self.field),
        }
    }
}

impl Serialize for OpSecretRef {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.canonical_uri())
    }
}

impl<'de> Deserialize<'de> for OpSecretRef {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        OpSecretRef::parse(&raw).map_err(serde::de::Error::custom)
    }
}

impl TS for OpSecretRef {
    type WithoutGenerics = Self;

    fn name() -> String {
        "string".to_string()
    }

    fn inline() -> String {
        "string".to_string()
    }

    fn inline_flattened() -> String {
        "string".to_string()
    }

    fn decl() -> String {
        String::new()
    }

    fn decl_concrete() -> String {
        String::new()
    }
}

pub struct SealedSecret {
    inner: Zeroizing<String>,
}

impl SealedSecret {
    pub fn new(value: String) -> Self {
        Self {
            inner: Zeroizing::new(value),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }

    #[doc(hidden)]
    pub fn expose_to_sink<R>(&self, sink: impl FnOnce(&str) -> R) -> R {
        sink(self.inner.as_str())
    }
}

impl fmt::Debug for SealedSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED:SealedSecret]")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScrubbedText(String);

impl ScrubbedText {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn from_static(literal: &'static str) -> Self {
        Self(literal.to_string())
    }
}

impl Serialize for ScrubbedText {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl TS for ScrubbedText {
    type WithoutGenerics = Self;

    fn name() -> String {
        "ScrubbedText".to_string()
    }

    fn inline() -> String {
        "string".to_string()
    }

    fn inline_flattened() -> String {
        "string".to_string()
    }

    fn decl() -> String {
        "type ScrubbedText = string;".to_string()
    }

    fn decl_concrete() -> String {
        Self::decl()
    }

    fn output_path() -> Option<&'static std::path::Path> {
        Some(std::path::Path::new("ScrubbedText.ts"))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RedactedFrame {
    width: u32,
    height: u32,
    bytes: Arc<[u8]>,
    sha256: [u8; 32],
    captured_at_ms: u64,
}

impl RedactedFrame {
    pub const MAX_WIDTH: u32 = 960;
    pub const MAX_HEIGHT: u32 = 540;
    pub const MAX_DESKTOP_WIDTH: u32 = 1512;
    pub const MAX_DESKTOP_HEIGHT: u32 = 1512;
    pub const MAX_BYTES: usize = 2_097_152;

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub fn sha256(&self) -> [u8; 32] {
        self.sha256
    }

    pub fn captured_at_ms(&self) -> u64 {
        self.captured_at_ms
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameBudget {
    TriageOverview,
    DesktopObservation,
}

impl FrameBudget {
    pub const fn max_width(self) -> u32 {
        match self {
            Self::TriageOverview => RedactedFrame::MAX_WIDTH,
            Self::DesktopObservation => RedactedFrame::MAX_DESKTOP_WIDTH,
        }
    }

    pub const fn max_height(self) -> u32 {
        match self {
            Self::TriageOverview => RedactedFrame::MAX_HEIGHT,
            Self::DesktopObservation => RedactedFrame::MAX_DESKTOP_HEIGHT,
        }
    }

    pub const fn max_bytes(self) -> usize {
        RedactedFrame::MAX_BYTES
    }
}

pub struct CaptureAuditInput<'a> {
    pub active_process: &'a str,
    pub active_bundle_id: Option<&'a str>,
    pub active_window_title: &'a str,
    pub private_browsing: bool,
    pub visible_windows: &'a [VisibleWindowInfo],
    pub transform: Option<&'a FrameTransform>,
    pub redacted_regions: &'a [RedactedRegion],
    pub budget: FrameBudget,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CaptureRedactionOutcome {
    Allowed(RedactedFrame),
    Blocked { matched_rule: String },
    RejectedOversized { width: u32, height: u32 },
}

const OS_AUTH_SHEET_BUNDLES: &[&str] = &[
    "com.apple.passwords",
    "com.apple.securityagent",
    "com.apple.localauthentication.uiagent",
];

const OS_AUTH_SHEET_PROCESSES: &[&str] = &[
    "securityagent",
    "localauthentication",
    "coreautha",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockedAppSet {
    process_patterns: Vec<String>,
    bundle_ids: Vec<String>,
    title_substrings: Vec<String>,
}

impl BlockedAppSet {
    pub fn security_defaults() -> Self {
        Self {
            process_patterns: vec![
                "1password",
                "keychain access",
                "bitwarden",
                "keepass",
                "ledger live",
                "trezor",
                "exodus",
                "metamask",
                "phantom",
            ]
            .into_iter()
            .map(str::to_string)
            .collect(),
            bundle_ids: vec![
                "com.apple.keychainaccess",
                "com.apple.passwords",
                "com.apple.securityagent",
                "com.apple.localauthentication.uiagent",
                "com.agilebits.onepassword7",
                "com.1password.1password",
                "com.bitwarden.desktop",
                "org.keepassxc.keepassxc",
                "com.apple.systempreferences",
            ]
            .into_iter()
            .map(str::to_string)
            .collect(),
            title_substrings: vec![
                "1password",
                "keychain",
                "bitwarden",
                "keepass",
                "incognito",
                "inprivate",
                "private browsing",
                "private window",
                "seed phrase",
                "recovery phrase",
                "wallet",
            ]
            .into_iter()
            .map(str::to_string)
            .collect(),
        }
    }

    pub fn with_extra(
        mut self,
        extra_processes: impl IntoIterator<Item = String>,
        extra_titles: impl IntoIterator<Item = String>,
    ) -> Self {
        self.process_patterns.extend(
            extra_processes
                .into_iter()
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty()),
        );
        self.title_substrings.extend(
            extra_titles
                .into_iter()
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty()),
        );
        self
    }

    pub fn matched_rule(&self, process_name: &str, window_title: &str) -> Option<String> {
        let proc_lower = process_name.to_ascii_lowercase();
        for pattern in &self.process_patterns {
            if proc_lower.contains(pattern) {
                return Some(format!("process:{pattern}"));
            }
        }
        let title_lower = window_title.to_ascii_lowercase();
        for substr in &self.title_substrings {
            if title_lower.contains(substr) {
                return Some(format!("title:{substr}"));
            }
        }
        None
    }

    pub fn matched_rule_with_bundle(
        &self,
        process_name: &str,
        bundle_id: Option<&str>,
        window_title: &str,
    ) -> Option<String> {
        if let Some(bid) = bundle_id {
            let bid_lower = bid.trim().to_ascii_lowercase();
            for pattern in &self.bundle_ids {
                if bid_lower.contains(pattern) {
                    return Some(format!("bundle:{pattern}"));
                }
            }
        }
        self.matched_rule(process_name, window_title)
    }

    pub fn matches_window_with_bundle(
        &self,
        process_name: &str,
        bundle_id: Option<&str>,
        window_title: &str,
    ) -> bool {
        self.matched_rule_with_bundle(process_name, bundle_id, window_title)
            .is_some()
    }

    pub fn is_os_auth_sheet(process_name: &str, bundle_id: Option<&str>) -> bool {
        if let Some(bid) = bundle_id {
            let lower = bid.trim().to_ascii_lowercase();
            if OS_AUTH_SHEET_BUNDLES.iter().any(|pat| lower.contains(pat)) {
                return true;
            }
        }
        let proc_lower = process_name.trim().to_ascii_lowercase();
        OS_AUTH_SHEET_PROCESSES
            .iter()
            .any(|pat| proc_lower.contains(pat))
    }

    pub fn summary_labels(&self) -> Vec<String> {
        let mut labels: Vec<String> = Vec::new();
        for group in [&self.process_patterns, &self.bundle_ids, &self.title_substrings] {
            for entry in group {
                if !labels.iter().any(|existing| existing == entry) {
                    labels.push(entry.clone());
                }
            }
        }
        labels
    }

    pub fn matches_window(&self, process_name: &str, window_title: &str) -> bool {
        self.matched_rule(process_name, window_title).is_some()
    }
}

fn regions_cover_rect(regions: &[RedactedRegion], target: CapturePixelRect) -> bool {
    if target.width == 0 || target.height == 0 {
        return true;
    }
    if regions.iter().any(|r| r.rect.covers(target)) {
        return true;
    }
    let tx0 = u64::from(target.x);
    let ty0 = u64::from(target.y);
    let tx1 = target.right();
    let ty1 = target.bottom();
    let mut xs = vec![tx0, tx1];
    let mut ys = vec![ty0, ty1];
    let mut clipped = Vec::new();
    for region in regions {
        let rx0 = u64::from(region.rect.x).max(tx0);
        let ry0 = u64::from(region.rect.y).max(ty0);
        let rx1 = region.rect.right().min(tx1);
        let ry1 = region.rect.bottom().min(ty1);
        if rx1 > rx0 && ry1 > ry0 {
            xs.push(rx0);
            xs.push(rx1);
            ys.push(ry0);
            ys.push(ry1);
            clipped.push((rx0, ry0, rx1, ry1));
        }
    }
    if clipped.is_empty() {
        return false;
    }
    xs.sort_unstable();
    xs.dedup();
    ys.sort_unstable();
    ys.dedup();
    for y_pair in ys.windows(2) {
        let (y0, y1) = (y_pair[0], y_pair[1]);
        for x_pair in xs.windows(2) {
            let (x0, x1) = (x_pair[0], x_pair[1]);
            let covered = clipped
                .iter()
                .any(|&(rx0, ry0, rx1, ry1)| rx0 <= x0 && rx1 >= x1 && ry0 <= y0 && ry1 >= y1);
            if !covered {
                return false;
            }
        }
    }
    true
}

struct ActiveSecrets {
    next_id: u64,
    entries: Vec<(u64, Zeroizing<String>)>,
    matcher: Option<AhoCorasick>,
}

impl ActiveSecrets {
    fn rebuild(&mut self) {
        let patterns: Vec<&str> = self
            .entries
            .iter()
            .map(|(_, value)| value.as_str())
            .filter(|s| !s.is_empty())
            .collect();
        self.matcher = if patterns.is_empty() {
            None
        } else {
            AhoCorasickBuilder::new()
                .match_kind(aho_corasick::MatchKind::LeftmostLongest)
                .build(patterns)
                .ok()
        };
    }

    fn redact_active(&self, raw: &str) -> String {
        if let Some(ac) = &self.matcher {
            let mut out = String::with_capacity(raw.len());
            ac.replace_all_with(raw, &mut out, |_, _, dst| {
                dst.push_str("[REDACTED]");
                true
            });
            return out;
        }
        if self.entries.is_empty() {
            return raw.to_string();
        }
        let mut needles: Vec<&str> = self
            .entries
            .iter()
            .map(|(_, value)| value.as_str())
            .filter(|s| !s.is_empty())
            .collect();
        needles.sort_unstable_by_key(|a| std::cmp::Reverse(a.len()));
        let mut out = raw.to_string();
        for needle in needles {
            out = out.replace(needle, "[REDACTED]");
        }
        out
    }
}

#[derive(Clone)]
pub struct SecretRedactor {
    active: Arc<RwLock<ActiveSecrets>>,
    blocklist: Arc<BlockedAppSet>,
}

impl Default for SecretRedactor {
    fn default() -> Self {
        Self::with_default_blocklist()
    }
}

impl SecretRedactor {
    pub fn with_default_blocklist() -> Self {
        Self::new(BlockedAppSet::security_defaults())
    }

    pub fn new(blocklist: BlockedAppSet) -> Self {
        Self {
            active: Arc::new(RwLock::new(ActiveSecrets {
                next_id: 1,
                entries: Vec::new(),
                matcher: None,
            })),
            blocklist: Arc::new(blocklist),
        }
    }

    pub fn register_secret(&self, secret: &SealedSecret) -> RedactorRegistration {
        let mut guard = self.active.write().expect("redactor lock poisoned");
        let id = guard.next_id;
        guard.next_id += 1;
        let copy = Zeroizing::new(secret.inner.as_str().to_string());
        guard.entries.push((id, copy));
        guard.rebuild();
        RedactorRegistration {
            id,
            active: Arc::clone(&self.active),
        }
    }

    pub fn scrub(&self, raw: &str) -> ScrubbedText {
        let mut scrubbed = {
            let guard = self.active.read().expect("redactor lock poisoned");
            guard.redact_active(raw)
        };
        scrubbed = redact_pem_blocks(&scrubbed);
        scrubbed = redact_bearer_tokens(&scrubbed);
        scrubbed = redact_prefixed_tokens(&scrubbed, "ops_");
        scrubbed = redact_prefixed_tokens(&scrubbed, "op_");
        ScrubbedText(scrubbed)
    }

    pub fn redact_window_capture(
        &self,
        audit: &CaptureAuditInput<'_>,
        width: u32,
        height: u32,
        bytes: Vec<u8>,
        captured_at_ms: u64,
    ) -> CaptureRedactionOutcome {
        if audit.private_browsing {
            return CaptureRedactionOutcome::Blocked {
                matched_rule: "private_browsing".to_string(),
            };
        }
        if BlockedAppSet::is_os_auth_sheet(audit.active_process, audit.active_bundle_id) {
            let matched_rule = self
                .blocklist
                .matched_rule_with_bundle(
                    audit.active_process,
                    audit.active_bundle_id,
                    audit.active_window_title,
                )
                .unwrap_or_else(|| "os_auth_sheet".to_string());
            return CaptureRedactionOutcome::Blocked { matched_rule };
        }
        if let Some(matched_rule) = self.blocklist.matched_rule_with_bundle(
            audit.active_process,
            audit.active_bundle_id,
            audit.active_window_title,
        ) {
            return CaptureRedactionOutcome::Blocked { matched_rule };
        }
        if let Some(tf) = audit.transform {
            if tf.validate().is_err() || tf.encoded_width != width || tf.encoded_height != height {
                return CaptureRedactionOutcome::Blocked {
                    matched_rule: "invalid_transform".to_string(),
                };
            }
        }
        for win in audit.visible_windows {
            if win.layer < 0 || (win.alpha.is_finite() && win.alpha <= 0.0) {
                continue;
            }
            if BlockedAppSet::is_os_auth_sheet(&win.owner_name, win.bundle_id.as_deref()) {
                let matched_rule = self
                    .blocklist
                    .matched_rule_with_bundle(
                        &win.owner_name,
                        win.bundle_id.as_deref(),
                        &win.title,
                    )
                    .unwrap_or_else(|| "os_auth_sheet".to_string());
                return CaptureRedactionOutcome::Blocked { matched_rule };
            }
            let matched = if win.private_browsing {
                Some("private_browsing".to_string())
            } else {
                self.blocklist.matched_rule_with_bundle(
                    &win.owner_name,
                    win.bundle_id.as_deref(),
                    &win.title,
                )
            };
            if let Some(matched_rule) = matched {
                if !win.bounds.is_valid() {
                    return CaptureRedactionOutcome::Blocked { matched_rule };
                }
                let Some(transform) = audit.transform else {
                    return CaptureRedactionOutcome::Blocked { matched_rule };
                };
                if let Some(req_rect) = transform.window_intersection_to_capture_pixels(win.bounds) {
                    if !regions_cover_rect(audit.redacted_regions, req_rect) {
                        return CaptureRedactionOutcome::Blocked { matched_rule };
                    }
                }
            }
        }
        if width > audit.budget.max_width()
            || height > audit.budget.max_height()
            || bytes.len() > audit.budget.max_bytes()
        {
            return CaptureRedactionOutcome::RejectedOversized { width, height };
        }
        let digest = Sha256::digest(&bytes);
        let mut sha256 = [0u8; 32];
        sha256.copy_from_slice(&digest);
        CaptureRedactionOutcome::Allowed(RedactedFrame {
            width,
            height,
            bytes: Arc::from(bytes),
            sha256,
            captured_at_ms,
        })
    }

    pub fn window_allowed(&self, process_name: &str, window_title: &str) -> bool {
        !self.blocklist.matches_window(process_name, window_title)
    }
}

pub struct RedactorRegistration {
    id: u64,
    active: Arc<RwLock<ActiveSecrets>>,
}

impl Drop for RedactorRegistration {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.active.write() {
            guard.entries.retain(|(entry_id, _)| *entry_id != self.id);
            guard.rebuild();
        }
    }
}

fn redact_pem_blocks(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("-----BEGIN ") {
        out.push_str(&rest[..start]);
        let after_begin = &rest[start..];
        let Some(header_end) = after_begin.find("PRIVATE KEY-----") else {
            out.push_str(&after_begin[..11]);
            rest = &after_begin[11..];
            continue;
        };
        let search_from = header_end + "PRIVATE KEY-----".len();
        if let Some(end_rel) = after_begin[search_from..].find("-----END ") {
            let end_start = search_from + end_rel;
            let after_end = &after_begin[end_start..];
            let block_end = after_end
                .find("-----")
                .and_then(|first| after_end[first + 5..].find("-----").map(|s| first + 5 + s + 5))
                .unwrap_or(after_end.len());
            out.push_str("[REDACTED]");
            rest = &after_end[block_end..];
        } else {
            out.push_str("[REDACTED]");
            rest = "";
        }
    }
    out.push_str(rest);
    out
}

fn scan_token_end(input: &str, token_start: usize) -> usize {
    let mut end = token_start;
    for (offset, ch) in input[token_start..].char_indices() {
        if is_token_char(ch) {
            end = token_start + offset + ch.len_utf8();
        } else {
            break;
        }
    }
    while end > token_start && input.as_bytes()[end - 1] == b'.' {
        end -= 1;
    }
    end
}

fn redact_bearer_tokens(input: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0;
    while let Some(rel) = lower[cursor..].find("bearer") {
        let start = cursor + rel;
        let after_keyword = start + "bearer".len();
        let ws_len = input[after_keyword..]
            .bytes()
            .take_while(|b| b.is_ascii_whitespace())
            .count();
        let preceded_by_ident = input[..start]
            .chars()
            .next_back()
            .map(is_ident_char)
            .unwrap_or(false);
        if preceded_by_ident || ws_len == 0 {
            out.push_str(&input[cursor..after_keyword]);
            cursor = after_keyword;
            continue;
        }
        let token_start = after_keyword + ws_len;
        let end = scan_token_end(input, token_start);
        out.push_str(&input[cursor..token_start]);
        if end > token_start {
            out.push_str("[REDACTED]");
            cursor = end;
        } else {
            cursor = token_start;
        }
    }
    out.push_str(&input[cursor..]);
    out
}

fn redact_prefixed_tokens(input: &str, prefix: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0;
    while let Some(rel) = input[cursor..].find(prefix) {
        let start = cursor + rel;
        let preceded_by_ident = input[..start]
            .chars()
            .next_back()
            .map(is_ident_char)
            .unwrap_or(false);
        let token_start = start + prefix.len();
        let end = scan_token_end(input, token_start);
        if !preceded_by_ident && end > token_start {
            out.push_str(&input[cursor..start]);
            out.push_str("[REDACTED]");
            cursor = end;
        } else {
            out.push_str(&input[cursor..token_start]);
            cursor = token_start;
        }
    }
    out.push_str(&input[cursor..]);
    out
}

fn is_ident_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_' || ch == '-'
}

fn is_token_char(ch: char) -> bool {
    is_ident_char(ch) || ch == '=' || ch == '+' || ch == '/' || ch == '.'
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn op_secret_ref_enforces_vault_policy_and_segments() {
        let ok3 = OpSecretRef::parse("op://Autarky/github-bot/token").expect("valid 3-seg ref");
        assert_eq!(ok3.vault(), "Autarky");
        assert_eq!(ok3.section(), None);
        assert_eq!(ok3.canonical_uri(), "op://Autarky/github-bot/token");

        let ok4 = OpSecretRef::parse("op://Autarky/github-bot/prod/token").expect("valid 4-seg ref");
        assert_eq!(ok4.section(), Some("prod"));
        assert_eq!(ok4.field(), "token");
        assert_eq!(ok4.canonical_uri(), "op://Autarky/github-bot/prod/token");

        assert!(OpSecretRef::parse("plaintext-secret").is_err());
        assert!(OpSecretRef::parse("op://Autarky/only-two").is_err());
        assert!(OpSecretRef::parse("op://Autarky/a/b/c/d").is_err());
        assert!(OpSecretRef::parse("op:// / / ").is_err());
        assert!(OpSecretRef::parse("op://Autarky/ /token").is_err());
        assert!(matches!(
            OpSecretRef::parse("op://Personal/bank/pass"),
            Err(SecretError::ReservedVaultRejected { .. })
        ));
        assert!(matches!(
            OpSecretRef::parse("op://Private/ssh/key"),
            Err(SecretError::ReservedVaultRejected { .. })
        ));
        assert!(OpSecretRef::parse_allowing_personal("op://Personal/bank/pass").is_ok());
    }

    #[test]
    fn sealed_secret_redacts_debug() {
        let secret = SealedSecret::new("super-secret-value".to_string());
        assert_eq!(format!("{secret:?}"), "[REDACTED:SealedSecret]");
        assert_eq!(secret.inner.len(), "super-secret-value".len());
    }

    #[test]
    fn redactor_handles_multiple_overlapping_secrets_and_unregisters_on_drop() {
        let redactor = SecretRedactor::with_default_blocklist();
        let s1 = SealedSecret::new("secret-alpha".to_string());
        let s2 = SealedSecret::new("secret-alpha-extended".to_string());
        let s3 = SealedSecret::new("alpha-extended-tail".to_string());

        let r1 = redactor.register_secret(&s1);
        let r2 = redactor.register_secret(&s2);
        let r3 = redactor.register_secret(&s3);

        let scrubbed = redactor.scrub("a=secret-alpha b=secret-alpha-extended c=alpha-extended-tail");
        assert_eq!(scrubbed.as_str(), "a=[REDACTED] b=[REDACTED] c=[REDACTED]");

        drop(r2);
        let after_drop_r2 = redactor.scrub("a=secret-alpha c=alpha-extended-tail");
        assert_eq!(after_drop_r2.as_str(), "a=[REDACTED] c=[REDACTED]");

        drop(r1);
        drop(r3);
        let after_drop_all = redactor.scrub("a=secret-alpha");
        assert_eq!(after_drop_all.as_str(), "a=secret-alpha");
    }

    #[test]
    fn redactor_fallback_path_never_fails_open() {
        let active = ActiveSecrets {
            next_id: 3,
            entries: vec![
                (1, Zeroizing::new("short".to_string())),
                (2, Zeroizing::new("short-and-longer".to_string())),
            ],
            matcher: None,
        };
        assert_eq!(
            active.redact_active("v=short-and-longer"),
            "v=[REDACTED]"
        );
    }

    #[test]
    fn redactor_scrubs_static_patterns_multispace_bearer_and_dots() {
        let redactor = SecretRedactor::with_default_blocklist();
        let mixed = "tok=ops_abc.123.def. key=op_xyz.789 Authorization: Bearer   eyJ.foo.bar.";
        let scrubbed = redactor.scrub(mixed);
        assert_eq!(scrubbed.as_str(), "tok=[REDACTED]. key=[REDACTED] Authorization: Bearer   [REDACTED].");

        let pem = "prefix -----BEGIN OPENSSH PRIVATE KEY-----\nabc\n-----END OPENSSH PRIVATE KEY----- suffix";
        assert_eq!(redactor.scrub(pem).as_str(), "prefix [REDACTED] suffix");
    }

    #[test]
    fn blocked_app_set_ignores_empty_extra_patterns() {
        let set = BlockedAppSet::security_defaults()
            .with_extra(vec!["".to_string(), "   ".to_string()], vec!["".to_string()]);
        assert!(!set.matches_window("Ghostty", "orca terminal"));
        assert!(set.matches_window("1Password", "Main Vault"));
    }

    #[test]
    fn blocked_app_set_matches_localized_process_by_bundle_id() {
        let set = BlockedAppSet::security_defaults();
        assert!(set.matches_window_with_bundle(
            "Acceso a Llaveros",
            Some("com.apple.keychainaccess"),
            "inicio de sesion",
        ));
        assert_eq!(
            set.matched_rule_with_bundle(
                "Acceso a Llaveros",
                Some("COM.APPLE.KEYCHAINACCESS"),
                "inicio de sesion",
            ),
            Some("bundle:com.apple.keychainaccess".to_string())
        );
        assert!(set.matches_window_with_bundle(
            "Ajustes del Sistema",
            Some("com.apple.systempreferences"),
            "Contrasenas",
        ));
        assert!(!set.matches_window_with_bundle(
            "Terminal",
            Some("com.apple.Terminal"),
            "build log",
        ));
    }

    #[test]
    fn window_capture_blocks_sensitive_apps_and_oversized_frames() {
        let redactor = SecretRedactor::with_default_blocklist();
        let audit_1p = CaptureAuditInput {
            active_process: "1Password",
            active_bundle_id: Some("com.1password.1password"),
            active_window_title: "Vault",
            private_browsing: false,
            visible_windows: &[],
            transform: None,
            redacted_regions: &[],
            budget: FrameBudget::TriageOverview,
        };
        assert!(matches!(
            redactor.redact_window_capture(&audit_1p, 960, 540, vec![1], 0),
            CaptureRedactionOutcome::Blocked { .. }
        ));
        let audit_priv = CaptureAuditInput {
            active_process: "Safari",
            active_bundle_id: Some("com.apple.Safari"),
            active_window_title: "Docs",
            private_browsing: true,
            visible_windows: &[],
            transform: None,
            redacted_regions: &[],
            budget: FrameBudget::TriageOverview,
        };
        assert!(matches!(
            redactor.redact_window_capture(&audit_priv, 960, 540, vec![1], 0),
            CaptureRedactionOutcome::Blocked { .. }
        ));
        let audit_ok = CaptureAuditInput {
            active_process: "Ghostty",
            active_bundle_id: Some("com.mitchellh.ghostty"),
            active_window_title: "orca",
            private_browsing: false,
            visible_windows: &[],
            transform: None,
            redacted_regions: &[],
            budget: FrameBudget::TriageOverview,
        };
        assert!(matches!(
            redactor.redact_window_capture(&audit_ok, 961, 540, vec![1], 0),
            CaptureRedactionOutcome::RejectedOversized { width: 961, height: 540 }
        ));
        assert!(matches!(
            redactor.redact_window_capture(&audit_ok, 1280, 720, vec![1], 0),
            CaptureRedactionOutcome::RejectedOversized { width: 1280, height: 720 }
        ));
        let audit_desktop = CaptureAuditInput {
            budget: FrameBudget::DesktopObservation,
            ..audit_ok
        };
        assert!(matches!(
            redactor.redact_window_capture(&audit_desktop, 1512, 1512, vec![1], 0),
            CaptureRedactionOutcome::Allowed(_)
        ));
        assert!(matches!(
            redactor.redact_window_capture(
                &audit_desktop,
                100,
                100,
                vec![0u8; RedactedFrame::MAX_BYTES + 1],
                0,
            ),
            CaptureRedactionOutcome::RejectedOversized { .. }
        ));
        let frame_a = match redactor.redact_window_capture(&audit_ok, 960, 540, vec![1, 2], 42) {
            CaptureRedactionOutcome::Allowed(frame) => frame,
            other => panic!("expected allowed frame, got {other:?}"),
        };
        let frame_b = match redactor.redact_window_capture(&audit_ok, 960, 540, vec![1, 2], 99) {
            CaptureRedactionOutcome::Allowed(frame) => frame,
            other => panic!("expected allowed frame, got {other:?}"),
        };
        let frame_c = match redactor.redact_window_capture(&audit_ok, 960, 540, vec![1, 3], 99) {
            CaptureRedactionOutcome::Allowed(frame) => frame,
            other => panic!("expected allowed frame, got {other:?}"),
        };
        assert_eq!(frame_a.captured_at_ms(), 42);
        assert_eq!(frame_a.bytes(), [1, 2]);
        assert_eq!(frame_a.sha256(), frame_b.sha256());
        assert_ne!(frame_a.sha256(), frame_c.sha256());
    }

    #[test]
    fn window_capture_audits_visible_windows_covering_boxes_and_os_auth_sheets() {
        use crate::desktop::GlobalCgRect;

        let redactor = SecretRedactor::with_default_blocklist();
        let display = GlobalCgRect {
            x: 0.0,
            y: 0.0,
            width: 1000.0,
            height: 500.0,
        };
        let tf = FrameTransform::for_crop(display, display, 1000, 500, 1.0).expect("tf");
        let blocked_win = VisibleWindowInfo {
            window_id: 2,
            owner_name: "1Password".to_string(),
            bundle_id: Some("com.1password.1password".to_string()),
            title: "Vault".to_string(),
            layer: 0,
            alpha: 1.0,
            bounds: GlobalCgRect {
                x: 100.0,
                y: 100.0,
                width: 200.0,
                height: 150.0,
            },
            is_frontmost: false,
            private_browsing: false,
        };

        let uncovered = CaptureAuditInput {
            active_process: "Ghostty",
            active_bundle_id: Some("com.mitchellh.ghostty"),
            active_window_title: "orca",
            private_browsing: false,
            visible_windows: std::slice::from_ref(&blocked_win),
            transform: Some(&tf),
            redacted_regions: &[],
            budget: FrameBudget::DesktopObservation,
        };
        assert!(matches!(
            redactor.redact_window_capture(&uncovered, 1000, 500, vec![1], 0),
            CaptureRedactionOutcome::Blocked { .. }
        ));

        let no_transform = CaptureAuditInput {
            transform: None,
            ..uncovered
        };
        assert!(matches!(
            redactor.redact_window_capture(&no_transform, 1000, 500, vec![1], 0),
            CaptureRedactionOutcome::Blocked { .. }
        ));

        let covered_regions = [RedactedRegion {
            rect: CapturePixelRect {
                x: 90,
                y: 90,
                width: 220,
                height: 170,
            },
            matched_rule: "bundle:com.1password.1password".to_string(),
        }];
        let covered = CaptureAuditInput {
            redacted_regions: &covered_regions,
            ..uncovered
        };
        assert!(matches!(
            redactor.redact_window_capture(&covered, 1000, 500, vec![1], 0),
            CaptureRedactionOutcome::Allowed(_)
        ));

        let auth_win = VisibleWindowInfo {
            window_id: 3,
            owner_name: "Passwords".to_string(),
            bundle_id: Some("com.apple.passwords".to_string()),
            title: "Unlock".to_string(),
            layer: 100,
            alpha: 1.0,
            bounds: display,
            is_frontmost: false,
            private_browsing: false,
        };
        let auth_regions = [RedactedRegion {
            rect: CapturePixelRect {
                x: 0,
                y: 0,
                width: 1000,
                height: 500,
            },
            matched_rule: "bundle:com.apple.passwords".to_string(),
        }];
        let with_auth = CaptureAuditInput {
            visible_windows: &[auth_win],
            redacted_regions: &auth_regions,
            ..uncovered
        };
        assert!(matches!(
            redactor.redact_window_capture(&with_auth, 1000, 500, vec![1], 0),
            CaptureRedactionOutcome::Blocked { .. }
        ));

        let halves = [
            RedactedRegion {
                rect: CapturePixelRect {
                    x: 100,
                    y: 100,
                    width: 100,
                    height: 150,
                },
                matched_rule: "bundle:com.1password.1password".to_string(),
            },
            RedactedRegion {
                rect: CapturePixelRect {
                    x: 200,
                    y: 100,
                    width: 100,
                    height: 150,
                },
                matched_rule: "bundle:com.1password.1password".to_string(),
            },
        ];
        assert!(matches!(
            redactor.redact_window_capture(
                &CaptureAuditInput {
                    redacted_regions: &halves,
                    ..uncovered
                },
                1000,
                500,
                vec![1],
                0,
            ),
            CaptureRedactionOutcome::Allowed(_)
        ));

        let gap_halves = [
            RedactedRegion {
                rect: CapturePixelRect {
                    x: 100,
                    y: 100,
                    width: 99,
                    height: 150,
                },
                matched_rule: "bundle:com.1password.1password".to_string(),
            },
            RedactedRegion {
                rect: CapturePixelRect {
                    x: 200,
                    y: 100,
                    width: 100,
                    height: 150,
                },
                matched_rule: "bundle:com.1password.1password".to_string(),
            },
        ];
        assert!(matches!(
            redactor.redact_window_capture(
                &CaptureAuditInput {
                    redacted_regions: &gap_halves,
                    ..uncovered
                },
                1000,
                500,
                vec![1],
                0,
            ),
            CaptureRedactionOutcome::Blocked { .. }
        ));

        assert!(matches!(
            redactor.redact_window_capture(&covered, 999, 500, vec![1], 0),
            CaptureRedactionOutcome::Blocked {
                ref matched_rule
            } if matched_rule == "invalid_transform"
        ));

        let mut bad_tf = tf;
        bad_tf.content_rect_in_encoded.width = f64::NAN;
        assert!(matches!(
            redactor.redact_window_capture(
                &CaptureAuditInput {
                    transform: Some(&bad_tf),
                    ..covered
                },
                1000,
                500,
                vec![1],
                0,
            ),
            CaptureRedactionOutcome::Blocked {
                ref matched_rule
            } if matched_rule == "invalid_transform"
        ));

        let nan_alpha_win = VisibleWindowInfo {
            alpha: f32::NAN,
            ..blocked_win.clone()
        };
        assert!(matches!(
            redactor.redact_window_capture(
                &CaptureAuditInput {
                    visible_windows: &[nan_alpha_win],
                    redacted_regions: &[],
                    ..uncovered
                },
                1000,
                500,
                vec![1],
                0,
            ),
            CaptureRedactionOutcome::Blocked { .. }
        ));

        let bad_bounds_win = VisibleWindowInfo {
            bounds: GlobalCgRect {
                x: f64::INFINITY,
                y: 0.0,
                width: 100.0,
                height: 100.0,
            },
            ..blocked_win.clone()
        };
        assert!(matches!(
            redactor.redact_window_capture(
                &CaptureAuditInput {
                    visible_windows: &[bad_bounds_win],
                    ..covered
                },
                1000,
                500,
                vec![1],
                0,
            ),
            CaptureRedactionOutcome::Blocked { .. }
        ));

        let active_auth_no_bid = CaptureAuditInput {
            active_process: "coreautha",
            active_bundle_id: None,
            active_window_title: "Auth",
            private_browsing: false,
            visible_windows: &[],
            transform: Some(&tf),
            redacted_regions: &[],
            budget: FrameBudget::DesktopObservation,
        };
        assert!(matches!(
            redactor.redact_window_capture(&active_auth_no_bid, 1000, 500, vec![1], 0),
            CaptureRedactionOutcome::Blocked { .. }
        ));
    }
}
