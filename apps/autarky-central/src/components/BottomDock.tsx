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
    <div className="bottom-dock-wrap">
      <nav className="bottom-dock" aria-label="Primary navigation">
        <button
          type="button"
          className="dock-btn"
          data-active={activeTab === "library"}
          onClick={() => onSelectTab("library")}
        >
          <IconLibrary />
          <span>Library</span>
        </button>

        <button
          type="button"
          className="dock-btn"
          data-active={activeTab === "nearby"}
          onClick={() => onSelectTab("nearby")}
        >
          <IconRadar />
          <span>Nearby</span>
          {nearbyCount > 0 && <span className="dock-count">{nearbyCount}</span>}
        </button>

        <button
          type="button"
          className="dock-btn"
          data-active={activeTab === "sessions"}
          onClick={() => onSelectTab("sessions")}
        >
          <IconTerminal />
          <span>Sessions</span>
          {runningSessionsCount > 0 && (
            <span className="dock-count">{runningSessionsCount}</span>
          )}
        </button>

        <button
          type="button"
          className="dock-btn"
          onClick={onOpenSearch}
          title="Search (/ or Cmd+K)"
        >
          <IconSearch />
          <span>Search</span>
          <span className="dock-count">/</span>
        </button>
      </nav>
    </div>
  );
}
