import { useEffect, useMemo, useRef, useState } from "react";
import type {
  DeviceCardView,
  NearbyCandidateView,
  SessionSummaryView,
} from "../generated";
import { IconSearch } from "./Icons";

interface SearchResultItem {
  id: string;
  category: string;
  title: string;
  subtitle: string;
  run: () => void;
}

interface SearchModalProps {
  library: readonly DeviceCardView[];
  nearby: readonly NearbyCandidateView[];
  sessions: readonly SessionSummaryView[];
  listening: boolean;
  halted: boolean;
  onOpenDevice: (card: DeviceCardView) => void;
  onJumpNearby: () => void;
  onJumpSessions: () => void;
  onToggleMic: () => void;
  onToggleKillSwitch: () => void;
  onCycleTheme: () => void;
  onOpenAddDevice: () => void;
  onClose: () => void;
}

export function SearchModal({
  library,
  nearby,
  sessions,
  listening,
  halted,
  onOpenDevice,
  onJumpNearby,
  onJumpSessions,
  onToggleMic,
  onToggleKillSwitch,
  onCycleTheme,
  onOpenAddDevice,
  onClose,
}: SearchModalProps) {
  const [query, setQuery] = useState("");
  const [selectedIndex, setSelectedIndex] = useState(0);
  const inputRef = useRef<HTMLInputElement | null>(null);

  useEffect(() => {
    inputRef.current?.focus();
  }, []);

  const allItems = useMemo<SearchResultItem[]>(() => {
    const devices: SearchResultItem[] = library.map((card) => ({
      id: `dev-${card.id}`,
      category: "Device",
      title: card.name,
      subtitle: [card.meshIp, card.localHost, card.activeTransport]
        .filter(Boolean)
        .join(" · "),
      run: () => onOpenDevice(card),
    }));

    const nearbyItems: SearchResultItem[] = nearby.map((item) => ({
      id: `near-${item.candidateId}`,
      category: "Nearby",
      title: item.suggestedName,
      subtitle: `${item.endpointHint}${item.bridgeSpoke ? ` via ${item.bridgeSpoke}` : ""}`,
      run: onJumpNearby,
    }));

    const sessionItems: SearchResultItem[] = sessions.map((session) => ({
      id: `sess-${session.sessionId}`,
      category: "Session",
      title: session.title,
      subtitle: `${session.provider} · ${session.spokeId}${session.worktree ? ` · ${session.worktree}` : ""}`,
      run: onJumpSessions,
    }));

    const actions: SearchResultItem[] = [
      {
        id: "act-add",
        category: "Action",
        title: "Add new device",
        subtitle: "Mint single-use Ed25519 pairing token (+)",
        run: onOpenAddDevice,
      },
      {
        id: "act-mic",
        category: "Action",
        title: listening ? "Mute Evaristo microphone" : "Enable Evaristo live mic",
        subtitle: "Toggle bilingual EN/ES voice capture",
        run: onToggleMic,
      },
      {
        id: "act-theme",
        category: "Action",
        title: "Cycle Omarchy theme",
        subtitle: "Tokyo Night, Catppuccin, Everforest, Gruvbox, Matte Black, Light (t)",
        run: onCycleTheme,
      },
      {
        id: "act-kill",
        category: "Action",
        title: halted ? "Reset global kill-switch" : "Trigger <10ms global kill-switch",
        subtitle: "Halt or resume input, voice, and watcher across fleet",
        run: onToggleKillSwitch,
      },
    ];

    return [...devices, ...sessionItems, ...nearbyItems, ...actions];
  }, [
    library,
    nearby,
    sessions,
    listening,
    halted,
    onOpenDevice,
    onJumpNearby,
    onJumpSessions,
    onToggleMic,
    onToggleKillSwitch,
    onCycleTheme,
    onOpenAddDevice,
  ]);

  const filtered = useMemo(() => {
    const trimmed = query.trim().toLowerCase();
    if (!trimmed) {
      return allItems.slice(0, 14);
    }
    return allItems.filter(
      (item) =>
        item.title.toLowerCase().includes(trimmed) ||
        item.subtitle.toLowerCase().includes(trimmed) ||
        item.category.toLowerCase().includes(trimmed),
    );
  }, [allItems, query]);

  const clampedIndex = filtered.length === 0 ? 0 : Math.min(selectedIndex, filtered.length - 1);

  const handleKeyDown = (event: React.KeyboardEvent<HTMLInputElement>) => {
    if (event.key === "ArrowDown") {
      event.preventDefault();
      setSelectedIndex((idx) => (filtered.length === 0 ? 0 : (idx + 1) % filtered.length));
    } else if (event.key === "ArrowUp") {
      event.preventDefault();
      setSelectedIndex((idx) =>
        filtered.length === 0 ? 0 : (idx - 1 + filtered.length) % filtered.length,
      );
    } else if (event.key === "Enter" && filtered[clampedIndex]) {
      event.preventDefault();
      const target = filtered[clampedIndex];
      onClose();
      target.run();
    } else if (event.key === "Escape") {
      event.preventDefault();
      onClose();
    }
  };

  return (
    <div
      className="modal-backdrop"
      data-instant="true"
      role="dialog"
      aria-modal="true"
      aria-label="Search fleet"
      onClick={onClose}
    >
      <div
        className="modal-sheet"
        data-animated="false"
        style={{ width: "min(560px, 100%)" }}
        onClick={(event) => event.stopPropagation()}
      >
        <div className="search-input-wrap">
          <IconSearch />
          <input
            ref={inputRef}
            type="text"
            className="search-input"
            value={query}
            onChange={(event) => {
              setQuery(event.target.value);
              setSelectedIndex(0);
            }}
            onKeyDown={handleKeyDown}
            placeholder="Search devices, serial ports, Orca sessions, or actions..."
            aria-label="Search query"
          />
          <span className="kbd-cap">Esc</span>
        </div>

        <div className="search-results">
          {filtered.length === 0 ? (
            <div className="empty-state" style={{ padding: "28px 16px" }}>
              <strong>No matches found.</strong>
              <span>Try searching 100.96, serial, orca, or kill-switch.</span>
            </div>
          ) : (
            filtered.map((item, index) => (
              <button
                key={item.id}
                type="button"
                className="search-result-btn"
                data-selected={index === clampedIndex}
                onMouseEnter={() => setSelectedIndex(index)}
                onClick={() => {
                  onClose();
                  item.run();
                }}
              >
                <div style={{ minWidth: 0 }}>
                  <div className="search-result-title">{item.title}</div>
                  <div className="search-result-sub">{item.subtitle}</div>
                </div>
                <span className="badge">{item.category}</span>
              </button>
            ))
          )}
        </div>
      </div>
    </div>
  );
}
