import { IconLibrary, IconRadar, IconSearch, IconTerminal } from "./Icons";

export type ActiveTab = "library" | "nearby" | "sessions";

interface BottomDockProps {
  activeTab: ActiveTab;
  onSelectTab: (tab: ActiveTab) => void;
  onOpenSearch: () => void;
  nearbyCount: number;
  runningSessionsCount: number;
}

export function BottomDock({
  activeTab,
  onSelectTab,
  onOpenSearch,
  nearbyCount,
  runningSessionsCount,
}: BottomDockProps) {
  return (
    <div className="bottom-dock-wrap carbon">
      <nav className="bottom-dock" aria-label="Primary navigation">
        <button
          type="button"
          className="dock-btn"
          data-active={activeTab === "library"}
          aria-current={activeTab === "library" ? "page" : undefined}
          onClick={() => onSelectTab("library")}
        >
          <IconLibrary />
          <span className="dock-label">
            <span>Library</span>
          </span>
        </button>

        <button
          type="button"
          className="dock-btn"
          data-active={activeTab === "nearby"}
          aria-current={activeTab === "nearby" ? "page" : undefined}
          onClick={() => onSelectTab("nearby")}
        >
          <IconRadar />
          <span className="dock-label">
            <span>Nearby</span>
            {nearbyCount > 0 && <span className="count">{nearbyCount}</span>}
          </span>
        </button>

        <button
          type="button"
          className="dock-btn"
          data-active={activeTab === "sessions"}
          aria-current={activeTab === "sessions" ? "page" : undefined}
          onClick={() => onSelectTab("sessions")}
        >
          <IconTerminal />
          <span className="dock-label">
            <span>Sessions</span>
            {runningSessionsCount > 0 && (
              <span className="count">{runningSessionsCount}</span>
            )}
          </span>
        </button>

        <button
          type="button"
          className="dock-btn"
          onClick={onOpenSearch}
          title="Search (/ or Cmd+K)"
        >
          <IconSearch />
          <span className="dock-label">
            <span>Search</span>
            <span className="kbd-cap hide-narrow">/</span>
          </span>
        </button>
      </nav>
    </div>
  );
}
