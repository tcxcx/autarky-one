import type { DeviceCardView } from "../generated";
import { QUICK_NODE_TASKS } from "./catalog";

const ORDINAL_WORDS: ReadonlyArray<readonly [number, readonly string[]]> = [
  [1, ["1", "one", "uno", "una", "first", "primero", "primera"]],
  [2, ["2", "two", "dos", "second", "segundo", "segunda"]],
  [3, ["3", "three", "tres", "third", "tercero", "tercera"]],
  [4, ["4", "four", "cuatro", "fourth", "cuarto", "cuarta"]],
  [5, ["5", "five", "cinco", "fifth", "quinto", "quinta"]],
  [6, ["6", "six", "seis", "sixth", "sexto", "sexta"]],
  [7, ["7", "seven", "siete", "seventh", "septimo", "séptimo"]],
  [8, ["8", "eight", "ocho", "eighth", "octavo", "octava"]],
  [9, ["9", "nine", "nueve", "ninth", "noveno", "novena"]],
];

const NODE_MARKERS: ReadonlySet<string> = new Set([
  "no",
  "no.",
  "node",
  "nodo",
  "num",
  "num.",
  "number",
  "numero",
  "número",
]);

const COMPACT_MARKERS: readonly string[] = [
  "no.",
  "num.",
  "node",
  "nodo",
  "number",
  "numero",
  "número",
  "no",
  "num",
];

type MatchKindRank = 5 | 4 | 3 | 2 | 1;

interface MatchCandidate {
  card: DeviceCardView;
  start: number;
  end: number;
  rank: MatchKindRank;
}

interface TokenSpan {
  raw: string;
  start: number;
  end: number;
}

const WORD_CHAR_RE = /[\p{L}\p{N}_]/u;
const ALNUM_RE = /[\p{L}\p{N}]/u;

function isWordChar(ch: string | undefined): boolean {
  return ch !== undefined && WORD_CHAR_RE.test(ch);
}

function splitAffixes(raw: string): { lead: string; core: string; trail: string } {
  let start = 0;
  while (start < raw.length && !ALNUM_RE.test(raw[start] ?? "")) {
    start += 1;
  }
  let end = raw.length;
  while (end > start && !ALNUM_RE.test(raw[end - 1] ?? "")) {
    end -= 1;
  }
  return {
    lead: raw.slice(0, start),
    core: raw.slice(start, end),
    trail: raw.slice(end),
  };
}

function parsePositiveInt(value: string): number | null {
  if (!/^\d+$/.test(value)) {
    return null;
  }
  const parsed = Number.parseInt(value, 10);
  return Number.isSafeInteger(parsed) && parsed > 0 ? parsed : null;
}

function parseOrdinalWord(core: string): number | null {
  const lowered = core.toLowerCase();
  if (lowered.length === 0) {
    return null;
  }
  for (const [ordinal, words] of ORDINAL_WORDS) {
    if (words.includes(lowered)) {
      return ordinal;
    }
  }
  return parsePositiveInt(lowered);
}

function isNodeMarker(core: string): boolean {
  const lowered = core.toLowerCase();
  if (NODE_MARKERS.has(lowered)) {
    return true;
  }
  return NODE_MARKERS.has(lowered.replace(/\.$/, ""));
}

function parseCompactMarkerOrdinal(core: string, rawToken: string): number | null {
  const trimmed = rawToken.replace(/^[([{'" ]+/, "");
  if (trimmed.startsWith("#")) {
    const rest = trimmed.slice(1);
    const digitsMatch = /^(\d+)/.exec(rest);
    if (digitsMatch) {
      const tail = rest.slice(digitsMatch[1].length);
      if (!ALNUM_RE.test(tail)) {
        return parsePositiveInt(digitsMatch[1]);
      }
    }
  }
  const lowered = core.toLowerCase();
  for (const marker of COMPACT_MARKERS) {
    if (lowered.startsWith(marker)) {
      const rest = lowered.slice(marker.length);
      const parsed = parsePositiveInt(rest);
      if (parsed !== null) {
        return parsed;
      }
    }
  }
  return null;
}

function findCardByOrdinal(
  library: readonly DeviceCardView[],
  ordinal: number,
): DeviceCardView | null {
  return (
    library.find((card) => card.ordinal === ordinal && card.online) ??
    library.find((card) => card.ordinal === ordinal) ??
    null
  );
}

function preferredCardForMatch(
  card: DeviceCardView,
  library: readonly DeviceCardView[],
  preferOnlineByOrdinal: boolean,
): DeviceCardView {
  if (!preferOnlineByOrdinal || card.online || card.ordinal === null) {
    return card;
  }
  return findCardByOrdinal(library, card.ordinal) ?? card;
}

function tokenizeWithSpans(text: string): TokenSpan[] {
  const tokens: TokenSpan[] = [];
  const matcher = /\S+/g;
  let match = matcher.exec(text);
  while (match !== null) {
    tokens.push({
      raw: match[0],
      start: match.index,
      end: match.index + match[0].length,
    });
    match = matcher.exec(text);
  }
  return tokens;
}

function collectOrdinalCandidates(
  text: string,
  library: readonly DeviceCardView[],
): MatchCandidate[] {
  const tokens = tokenizeWithSpans(text);
  const candidates: MatchCandidate[] = [];
  let i = 0;

  while (i < tokens.length) {
    const token = tokens[i];
    const { core, lead, trail } = splitAffixes(token.raw);

    const compactOrdinal = parseCompactMarkerOrdinal(core, token.raw);
    if (compactOrdinal !== null) {
      const card = findCardByOrdinal(library, compactOrdinal);
      if (card !== null) {
        const hashIndex = lead.endsWith("#") ? token.start + lead.length - 1 : token.start + lead.length;
        const end = token.end - trail.length;
        candidates.push({ card, start: hashIndex, end: Math.max(hashIndex + 1, end), rank: 5 });
        i += 1;
        continue;
      }
    }

    if (i + 1 < tokens.length && isNodeMarker(core)) {
      const nextToken = tokens[i + 1];
      const nextAffixes = splitAffixes(nextToken.raw);
      if (nextAffixes.lead.length === 0) {
        const ordinal = parseOrdinalWord(nextAffixes.core);
        if (ordinal !== null) {
          const card = findCardByOrdinal(library, ordinal);
          if (card !== null) {
            const start = token.start + lead.length;
            const end = nextToken.end - nextAffixes.trail.length;
            candidates.push({ card, start, end, rank: 5 });
            i += 2;
            continue;
          }
        }
      }
    }

    i += 1;
  }

  return candidates;
}

function findWordBoundedSpans(haystack: string, needle: string): Array<[number, number]> {
  const spans: Array<[number, number]> = [];
  if (needle.length === 0) {
    return spans;
  }
  let offset = 0;
  while (offset <= haystack.length - needle.length) {
    const index = haystack.indexOf(needle, offset);
    if (index === -1) {
      break;
    }
    const end = index + needle.length;
    const leftOk = !isWordChar(index > 0 ? haystack[index - 1] : undefined);
    const rightOk = !isWordChar(end < haystack.length ? haystack[end] : undefined);
    if (leftOk && rightOk) {
      spans.push([index, end]);
    }
    offset = index + 1;
  }
  return spans;
}

function collectLexicalCandidates(
  text: string,
  library: readonly DeviceCardView[],
): MatchCandidate[] {
  const lowered = text.toLowerCase();
  const candidates: MatchCandidate[] = [];

  for (const card of library) {
    const patterns: Array<{ value: string; rank: MatchKindRank; preferOnlineByOrdinal: boolean }> = [
      { value: card.id.toLowerCase(), rank: 4, preferOnlineByOrdinal: false },
    ];

    const trimmedName = card.name.trim().toLowerCase();
    if (trimmedName.length >= 2) {
      patterns.push({ value: trimmedName, rank: 3, preferOnlineByOrdinal: false });
    }

    patterns.push({
      value: `${card.id.toLowerCase()}.local`,
      rank: 2,
      preferOnlineByOrdinal: false,
    });

    if (card.localHost !== null) {
      const hostToken = card.localHost.trim().split(/\s+/)[0]?.toLowerCase() ?? "";
      if (hostToken.endsWith(".local")) {
        patterns.push({ value: hostToken, rank: 2, preferOnlineByOrdinal: false });
        const stripped = hostToken.slice(0, -".local".length);
        if (stripped.length >= 2) {
          patterns.push({ value: stripped, rank: 2, preferOnlineByOrdinal: false });
        }
      }
    }

    for (const alias of card.aliases) {
      const trimmed = alias.trim().toLowerCase();
      if (trimmed.length < 2) {
        continue;
      }
      if (trimmed.endsWith(".local")) {
        patterns.push({ value: trimmed, rank: 2, preferOnlineByOrdinal: false });
        const stripped = trimmed.slice(0, -".local".length);
        if (stripped.length >= 2) {
          patterns.push({ value: stripped, rank: 2, preferOnlineByOrdinal: true });
        }
      } else {
        patterns.push({ value: trimmed, rank: 1, preferOnlineByOrdinal: true });
      }
    }

    for (const pattern of patterns) {
      const spans = findWordBoundedSpans(lowered, pattern.value);
      for (const [start, end] of spans) {
        candidates.push({
          card: preferredCardForMatch(card, library, pattern.preferOnlineByOrdinal),
          start,
          end,
          rank: pattern.rank,
        });
      }
    }
  }

  return candidates;
}

function overlaps(a: MatchCandidate, b: MatchCandidate): boolean {
  return a.start < b.end && b.start < a.end;
}

export function detectMentionedNodes(
  text: string,
  library: readonly DeviceCardView[],
): DeviceCardView[] {
  if (text.trim().length === 0 || library.length === 0) {
    return [];
  }

  const allCandidates = [
    ...collectOrdinalCandidates(text, library),
    ...collectLexicalCandidates(text, library),
  ];

  allCandidates.sort((a, b) => {
    const rankDiff = b.rank === 5 || a.rank === 5 ? b.rank - a.rank : 0;
    if (rankDiff !== 0) {
      return rankDiff;
    }
    const lenDiff = b.end - b.start - (a.end - a.start);
    if (lenDiff !== 0) {
      return lenDiff;
    }
    if (b.rank !== a.rank) {
      return b.rank - a.rank;
    }
    const onlineDiff = (b.card.online ? 1 : 0) - (a.card.online ? 1 : 0);
    if (onlineDiff !== 0) {
      return onlineDiff;
    }
    return a.start - b.start;
  });

  const accepted: MatchCandidate[] = [];
  for (const candidate of allCandidates) {
    if (accepted.some((existing) => overlaps(existing, candidate))) {
      continue;
    }
    accepted.push(candidate);
  }

  accepted.sort((a, b) => a.start - b.start);

  const seen = new Set<string>();
  const result: DeviceCardView[] = [];
  for (const item of accepted) {
    if (seen.has(item.card.id)) {
      continue;
    }
    seen.add(item.card.id);
    result.push(item.card);
  }
  return result;
}

export function buildCommandExample(library: readonly DeviceCardView[]): string {
  const clauses = library
    .filter((card) => card.online)
    .slice(0, 2)
    .map((card, index) => `${card.name} ${QUICK_NODE_TASKS[index].label.toLowerCase()}`);
  return clauses.length > 0
    ? clauses.join(", ")
    : "No device is online to take a command";
}
