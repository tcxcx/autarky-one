import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type {
  CapabilityAction,
  ConsentDecision,
  DesktopTarget,
  DeviceCardView,
  DeviceClass,
  DeviceDetailView,
  DeviceTier,
  DisplayId,
  FleetIntent,
  RoutePolicy,
  TaskId,
  ThemePreset,
  UiCommand,
} from "./generated";
import { AddDeviceModal } from "./components/AddDeviceModal";
import { BottomDock, type ActiveTab } from "./components/BottomDock";
import { ConnectionScreen } from "./components/ConnectionScreen";
import { ConsentBanner } from "./components/ConsentBanner";
import { DeviceCard } from "./components/DeviceCard";
import { DeviceSheet } from "./components/DeviceSheet";
import { EmptyState } from "./components/EmptyState";
import { NearbyView } from "./components/NearbyView";
import { SearchModal } from "./components/SearchModal";
import { SessionsView } from "./components/SessionsView";
import { SettingsDrawer } from "./components/SettingsDrawer";
import { TopBar, type ViewMode } from "./components/TopBar";
import {
  applyUiEvent,
  connectBrainClient,
  createInitialClientState,
  fetchDeviceDetail,
  isEvaristoSummaryNewer,
  loadStoredTheme,
  mergeRecentTasks,
  saveStoredTheme,
  themeStorageKeyForFleet,
  type BrainConnectionHandle,
  type FleetClientState,
} from "./lib/brainClient";
import {
  INTENT_META,
  THEME_META,
  THEME_ORDER,
  TIER_META,
  TIER_ORDER,
} from "./lib/catalog";

interface ToastState {
  message: string;
  tone: "info" | "error";
}

interface CommandFeedback {
  sent?: string;
  failed?: string;
}

const INFO_TOAST_MS = 2800;
const ERROR_TOAST_MS = 6000;
const HALT_CONFIRM_TIMEOUT_MS = 2000;
const NOT_SENT_MESSAGE = "Not sent. No connection to the Brain.";

function isEditableTarget(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) {
    return false;
  }
  const tag = target.tagName.toLowerCase();
  return (
    tag === "input" ||
    tag === "textarea" ||
    tag === "select" ||
    target.isContentEditable
  );
}

export function App() {
  const [client, setClient] = useState<FleetClientState>(() =>
    createInitialClientState(),
  );
  const [activeTab, setActiveTab] = useState<ActiveTab>("library");
  const [viewMode, setViewMode] = useState<ViewMode>("grid");
  const [tierFilter, setTierFilter] = useState<DeviceTier | "all">("all");
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [sheetInstant, setSheetInstant] = useState(false);
  const [openCardMenuId, setOpenCardMenuId] = useState<string | null>(null);
  const [addDeviceOpen, setAddDeviceOpen] = useState(false);
  const [searchOpen, setSearchOpen] = useState(false);
  const [sessionSpokeFilter, setSessionSpokeFilter] = useState<string | null>(null);
  const [selectedDeviceId, setSelectedDeviceId] = useState<string | null>(null);
  const [selectedDetail, setSelectedDetail] = useState<DeviceDetailView | null>(
    null,
  );
  const [detailFailed, setDetailFailed] = useState(false);
  const [activeBatchTargets, setActiveBatchTargets] = useState<string[]>([]);
  const [toast, setToast] = useState<ToastState | null>(null);

  const connectionRef = useRef<BrainConnectionHandle | null>(null);
  const pendingPairClassRef = useRef<DeviceClass>("linux_omarchy");
  const selectedDeviceIdRef = useRef<string | null>(null);
  const detailRequestSeqRef = useRef(0);
  const libraryRef = useRef<readonly DeviceCardView[]>(client.snapshot.library);
  const fleetIdRef = useRef<string>(client.snapshot.fleetId);
  const toastTimerRef = useRef<number | null>(null);
  const haltTimerRef = useRef<number | null>(null);
  const haltSentAtRef = useRef(0);

  libraryRef.current = client.snapshot.library;
  fleetIdRef.current = client.snapshot.fleetId;

  const showToast = useCallback(
    (message: string, tone: "info" | "error" = "info") => {
      setToast({ message, tone });
      if (toastTimerRef.current !== null) {
        window.clearTimeout(toastTimerRef.current);
      }
      toastTimerRef.current = window.setTimeout(() => {
        setToast(null);
        toastTimerRef.current = null;
      }, tone === "error" ? ERROR_TOAST_MS : INFO_TOAST_MS);
    },
    [],
  );

  const loadDetail = useCallback((spokeId: string) => {
    const reqSeq = detailRequestSeqRef.current + 1;
    detailRequestSeqRef.current = reqSeq;
    setDetailFailed(false);
    void fetchDeviceDetail(spokeId).then((detail) => {
      if (
        detailRequestSeqRef.current !== reqSeq ||
        selectedDeviceIdRef.current !== spokeId
      ) {
        return;
      }
      if (!detail) {
        setDetailFailed(true);
        return;
      }
      setSelectedDetail((prev) =>
        prev && prev.card.id === spokeId
          ? {
              ...detail,
              recentTasks: mergeRecentTasks(prev.recentTasks, detail.recentTasks),
            }
          : detail,
      );
    });
  }, []);

  const openDevice = useCallback(
    (card: DeviceCardView, fromKeyboard = false) => {
      setOpenCardMenuId(null);
      setSheetInstant(fromKeyboard);
      selectedDeviceIdRef.current = card.id;
      setSelectedDeviceId(card.id);
      setSelectedDetail((prev) => (prev?.card.id === card.id ? prev : null));
      loadDetail(card.id);
    },
    [loadDetail],
  );

  useEffect(() => {
    if (client.mode === "live" && selectedDeviceIdRef.current !== null) {
      loadDetail(selectedDeviceIdRef.current);
    }
  }, [client.mode, loadDetail]);

  const openDeviceById = useCallback(
    (spokeId: string) => {
      const target = libraryRef.current.find((card) => card.id === spokeId);
      if (target) {
        openDevice(target);
      }
    },
    [openDevice],
  );

  useEffect(() => {
    const handle = connectBrainClient({
      onLiveSnapshot: (snapshot) => {
        libraryRef.current = snapshot.library;
        fleetIdRef.current = snapshot.fleetId;
        setClient((prev) => ({
          ...prev,
          hasSnapshot: true,
          snapshot,
        }));
      },
      onEvent: (event) => {
        if (event.type === "library_updated") {
          libraryRef.current = event.devices;
        }
        setClient((prev) =>
          applyUiEvent(prev, event, pendingPairClassRef.current),
        );
        if (event.type === "theme_changed") {
          saveStoredTheme(event.theme, fleetIdRef.current);
        } else if (event.type === "fleet_dispatch_planned") {
          setActiveBatchTargets(event.targetSpokes);
          if (event.focusSheet !== null) {
            const alreadyViewingTarget =
              selectedDeviceIdRef.current !== null &&
              event.targetSpokes.includes(selectedDeviceIdRef.current);
            if (!alreadyViewingTarget) {
              const targetCard = libraryRef.current.find(
                (card) => card.id === event.focusSheet,
              );
              if (targetCard) {
                setSettingsOpen(false);
                setAddDeviceOpen(false);
                setActiveTab("library");
                openDevice(targetCard);
              }
            }
          }
        } else if (event.type === "node_task_updated") {
          if (selectedDeviceIdRef.current === event.spokeId) {
            setSelectedDetail((prev) => {
              if (!prev || prev.card.id !== event.spokeId) {
                return prev;
              }
              const nextRecentTasks = mergeRecentTasks(prev.recentTasks, [
                event.task,
              ]);
              return {
                ...prev,
                card: {
                  ...prev.card,
                  evaristoActive: event.summary.busy,
                  evaristo: event.summary,
                },
                recentTasks: nextRecentTasks,
              };
            });
          }
        } else if (event.type === "capabilities_updated") {
          if (selectedDeviceIdRef.current === event.spokeId) {
            detailRequestSeqRef.current += 1;
            setDetailFailed(false);
            setSelectedDetail((prev) => {
              if (!prev || prev.card.id !== event.spokeId) {
                return event.detail;
              }
              const mergedRecentTasks = mergeRecentTasks(
                prev.recentTasks,
                event.detail.recentTasks,
              );
              const keepPrevCard = isEvaristoSummaryNewer(
                prev.card.evaristo,
                event.detail.card.evaristo,
              );
              return {
                ...event.detail,
                card: keepPrevCard
                  ? {
                      ...event.detail.card,
                      evaristoActive: prev.card.evaristoActive,
                      evaristo: prev.card.evaristo,
                    }
                  : event.detail.card,
                recentTasks: mergedRecentTasks,
              };
            });
          }
        } else if (event.type === "overlays_cleared") {
          showToast(
            event.displayId !== null
              ? `Cleared overlays on ${event.spokeId} Display #${event.displayId}.`
              : `Cleared overlays on ${event.spokeId}.`,
          );
        } else if (event.type === "error") {
          showToast(event.message, "error");
        }
      },
      onMode: (mode) => {
        setClient((prev) => ({
          ...prev,
          mode,
        }));
      },
    });
    connectionRef.current = handle;
    return () => {
      handle.close();
      connectionRef.current = null;
      if (toastTimerRef.current !== null) {
        window.clearTimeout(toastTimerRef.current);
      }
      if (haltTimerRef.current !== null) {
        window.clearTimeout(haltTimerRef.current);
        haltTimerRef.current = null;
      }
    };
  }, [openDevice, showToast]);

  useEffect(() => {
    const handleStorage = (event: StorageEvent) => {
      if (event.key !== themeStorageKeyForFleet(fleetIdRef.current)) {
        return;
      }
      const nextTheme = loadStoredTheme(fleetIdRef.current);
      if (!nextTheme) {
        return;
      }
      setClient((prev) =>
        prev.snapshot.theme === nextTheme
          ? prev
          : { ...prev, snapshot: { ...prev.snapshot, theme: nextTheme } },
      );
    };
    window.addEventListener("storage", handleStorage);
    return () => window.removeEventListener("storage", handleStorage);
  }, []);

  const dispatchCommand = useCallback(
    (command: UiCommand, feedback: CommandFeedback = {}): boolean => {
      if (command.type === "start_pair") {
        pendingPairClassRef.current = command.class;
      }
      const delivered = connectionRef.current?.send(command) ?? false;
      if (command.type === "set_theme") {
        saveStoredTheme(command.theme, fleetIdRef.current);
        setClient((prev) => ({
          ...prev,
          snapshot: { ...prev.snapshot, theme: command.theme },
        }));
      } else if (!delivered) {
        showToast(feedback.failed ?? NOT_SENT_MESSAGE, "error");
        return false;
      }
      if (feedback.sent) {
        showToast(feedback.sent);
      }
      return true;
    },
    [showToast],
  );

  const visibleTiers = useMemo(
    () =>
      TIER_ORDER.map((tier) => ({
        tier,
        count: client.snapshot.library.filter((card) => card.tier === tier).length,
      })).filter((item) => item.count > 0),
    [client.snapshot.library],
  );

  const activeTier = visibleTiers.some((item) => item.tier === tierFilter)
    ? tierFilter
    : "all";

  const visibleLibrary = useMemo(() => {
    if (activeTier === "all") {
      return client.snapshot.library;
    }
    return client.snapshot.library.filter((card) => card.tier === activeTier);
  }, [activeTier, client.snapshot.library]);

  const onlineCount = useMemo(
    () => client.snapshot.library.filter((card) => card.online).length,
    [client.snapshot.library],
  );

  const runningSessionsCount = useMemo(
    () =>
      client.snapshot.sessions.filter(
        (session) =>
          session.status === "running" || session.status === "needs_attention",
      ).length,
    [client.snapshot.sessions],
  );

  const closeDevice = useCallback(() => {
    detailRequestSeqRef.current += 1;
    selectedDeviceIdRef.current = null;
    setSelectedDeviceId(null);
    setSelectedDetail(null);
  }, []);

  const activeDeviceCard = useMemo(
    () =>
      selectedDeviceId
        ? client.snapshot.library.find((card) => card.id === selectedDeviceId) ??
          null
        : null,
    [client.snapshot.library, selectedDeviceId],
  );

  const activeDeviceDetail =
    activeDeviceCard && selectedDetail?.card.id === activeDeviceCard.id
      ? selectedDetail
      : null;

  const activeDeviceTasks = useMemo(() => {
    if (!activeDeviceCard) {
      return [];
    }
    const cardTasks = [
      activeDeviceCard.evaristo.activeTask,
      activeDeviceCard.evaristo.lastCompletedTask,
    ].filter((task): task is NonNullable<typeof task> => task !== null);
    return mergeRecentTasks(activeDeviceDetail?.recentTasks ?? [], cardTasks);
  }, [activeDeviceCard, activeDeviceDetail]);

  const pendingConsents = useMemo(
    () =>
      client.snapshot.library
        .map((card) => {
          const active = card.evaristo.activeTask;
          if (!active || active.status !== "awaiting_consent" || !active.pendingConsent) {
            return null;
          }
          return {
            spokeId: card.id,
            spokeName: card.name,
            taskId: active.taskId,
            consent: active.pendingConsent,
          };
        })
        .filter((item): item is NonNullable<typeof item> => item !== null),
    [client.snapshot.library],
  );

  const cycleTheme = useCallback(() => {
    const idx = THEME_ORDER.indexOf(client.snapshot.theme);
    const nextTheme = THEME_ORDER[(idx + 1) % THEME_ORDER.length];
    dispatchCommand(
      { type: "set_theme", theme: nextTheme },
      { sent: `Theme: ${THEME_META[nextTheme].label}` },
    );
  }, [client.snapshot.theme, dispatchCommand]);

  const selectTheme = useCallback(
    (theme: ThemePreset) => {
      dispatchCommand({ type: "set_theme", theme });
    },
    [dispatchCommand],
  );

  const triggerHalt = useCallback(() => {
    const delivered = dispatchCommand(
      { type: "trigger_kill_switch" },
      {
        sent: "Halt sent. Waiting for the Brain.",
        failed:
          "Halt NOT sent. No connection to the Brain. The fleet may still be running.",
      },
    );
    if (!delivered) {
      return;
    }
    haltSentAtRef.current = performance.now();
    if (haltTimerRef.current !== null) {
      window.clearTimeout(haltTimerRef.current);
    }
    haltTimerRef.current = window.setTimeout(() => {
      haltTimerRef.current = null;
      showToast(
        "Halt not confirmed by the Brain. The fleet may still be running.",
        "error",
      );
    }, HALT_CONFIRM_TIMEOUT_MS);
  }, [dispatchCommand, showToast]);

  useEffect(() => {
    if (client.snapshot.killSwitch.halted && haltTimerRef.current !== null) {
      window.clearTimeout(haltTimerRef.current);
      haltTimerRef.current = null;
      showToast(
        `Halt confirmed by the Brain in ${Math.round(performance.now() - haltSentAtRef.current)} ms.`,
      );
    }
  }, [client.snapshot.killSwitch.halted, showToast]);

  const handleToggleKillSwitch = useCallback(() => {
    if (client.snapshot.killSwitch.halted) {
      dispatchCommand({ type: "reset_kill_switch" }, { sent: "Reset requested." });
    } else {
      triggerHalt();
    }
  }, [client.snapshot.killSwitch.halted, dispatchCommand, triggerHalt]);

  const handleToggleMic = useCallback(() => {
    dispatchCommand(
      { type: "toggle_mic" },
      {
        sent: client.listening
          ? "Mic off requested."
          : "Mic on requested.",
      },
    );
  }, [client.listening, dispatchCommand]);

  const handleCopy = useCallback(
    (text: string, label: string) => {
      if (navigator.clipboard) {
        void navigator.clipboard.writeText(text).then(
          () => showToast(`${label} copied.`),
          () => showToast(`Copy failed for ${label}.`, "error"),
        );
      } else {
        showToast(`${label} ready to copy.`);
      }
    },
    [showToast],
  );

  const handleSetRoute = useCallback(
    (spokeId: string, route: RoutePolicy) => {
      dispatchCommand({ type: "set_route", spokeId, route }, {
        sent: `Route change requested for ${spokeId}.`,
      });
    },
    [dispatchCommand],
  );

  const batchTargetCards = useMemo(() => {
    const byId = new Map(client.snapshot.library.map((card) => [card.id, card]));
    return activeBatchTargets
      .map((id) => byId.get(id))
      .filter((card): card is DeviceCardView => card !== undefined);
  }, [activeBatchTargets, client.snapshot.library]);

  const handleDispatchTask = useCallback(
    (spokeId: string, intent: FleetIntent, instruction: string | null) => {
      if (client.snapshot.killSwitch.halted) {
        showToast("Fleet is halted. Reset kill-switch to run tasks.", "error");
        return;
      }
      dispatchCommand({
        type: "dispatch_node_task",
        spokeId,
        intent,
        instruction,
      }, {
        sent: `${INTENT_META[intent].label} sent to ${spokeId}.`,
      });
    },
    [client.snapshot.killSwitch.halted, dispatchCommand, showToast],
  );

  const handleSubmitNodePrompt = useCallback(
    (spokeId: string, text: string): boolean => {
      if (client.snapshot.killSwitch.halted) {
        showToast("Fleet is halted. Reset kill-switch to send tasks.", "error");
        return false;
      }
      return dispatchCommand({
        type: "broadcast_command",
        text,
        targetSpoke: spokeId,
      }, {
        sent: `Task sent to ${spokeId}.`,
      });
    },
    [client.snapshot.killSwitch.halted, dispatchCommand, showToast],
  );

  const handleCancelTask = useCallback(
    (spokeId: string, taskId: TaskId) => {
      dispatchCommand({
        type: "cancel_node_task",
        spokeId,
        taskId,
      }, {
        sent: `Cancel requested for task #${taskId} on ${spokeId}.`,
      });
    },
    [dispatchCommand],
  );

  const handleStartDesktopTask = useCallback(
    (target: DesktopTarget, instruction: string): boolean => {
      if (client.snapshot.killSwitch.halted) {
        showToast("Fleet is halted. Reset kill-switch to start desktop tasks.", "error");
        return false;
      }
      return dispatchCommand({
        type: "start_desktop_task",
        target,
        instruction,
      }, {
        sent: `Desktop task sent to ${target.spokeId} Display #${target.displayId}.`,
      });
    },
    [client.snapshot.killSwitch.halted, dispatchCommand, showToast],
  );

  const handlePauseTask = useCallback(
    (spokeId: string, taskId: TaskId) => {
      dispatchCommand({
        type: "pause_node_task",
        spokeId,
        taskId,
      }, {
        sent: `Pause requested for task #${taskId} on ${spokeId}.`,
      });
    },
    [dispatchCommand],
  );

  const handleResumeTask = useCallback(
    (spokeId: string, taskId: TaskId) => {
      if (client.snapshot.killSwitch.halted) {
        showToast("Fleet is halted. Reset kill-switch to resume tasks.", "error");
        return;
      }
      dispatchCommand({
        type: "resume_node_task",
        spokeId,
        taskId,
      }, {
        sent: `Resume requested for task #${taskId} on ${spokeId}.`,
      });
    },
    [client.snapshot.killSwitch.halted, dispatchCommand, showToast],
  );

  const handleSteerTask = useCallback(
    (spokeId: string, taskId: TaskId, correction: string): boolean => {
      if (client.snapshot.killSwitch.halted) {
        showToast("Fleet is halted. Reset kill-switch to steer tasks.", "error");
        return false;
      }
      return dispatchCommand({
        type: "steer_node_task",
        spokeId,
        taskId,
        correction,
      }, {
        sent: `Sent steering correction to task #${taskId} on ${spokeId}.`,
      });
    },
    [client.snapshot.killSwitch.halted, dispatchCommand, showToast],
  );

  const handleResolveConsent = useCallback(
    (
      spokeId: string,
      taskId: TaskId,
      consentId: number,
      decision: ConsentDecision,
    ) => {
      if (decision === "approve" && client.snapshot.killSwitch.halted) {
        showToast("Fleet is halted. Cannot approve consent while halted.", "error");
        return;
      }
      dispatchCommand({
        type: "resolve_consent",
        spokeId,
        taskId,
        consentId,
        decision,
      }, {
        sent: decision === "approve"
          ? `Approval sent for consent #${consentId} on ${spokeId}.`
          : `Denial sent for consent #${consentId} on ${spokeId}.`,
      });
    },
    [client.snapshot.killSwitch.halted, dispatchCommand, showToast],
  );

  const handleClearOverlays = useCallback(
    (spokeId: string, displayId: DisplayId | null) => {
      dispatchCommand({
        type: "clear_overlays",
        spokeId,
        displayId,
      });
    },
    [dispatchCommand],
  );

  const handleTriggerCapability = useCallback(
    (spokeId: string, capability: CapabilityAction) => {
      if (capability === "orca_sessions") {
        setOpenCardMenuId(null);
        closeDevice();
        setSessionSpokeFilter(spokeId);
        setActiveTab("sessions");
        return;
      }
      if (capability === "screen_share") {
        handleDispatchTask(spokeId, "screen_triage", null);
      }
    },
    [closeDevice, handleDispatchTask],
  );

  const handleSelectTierFilter = useCallback((tier: DeviceTier | "all") => {
    setOpenCardMenuId(null);
    setTierFilter(tier);
  }, []);

  const handleSelectTab = useCallback((tab: ActiveTab) => {
    setOpenCardMenuId(null);
    if (tab === "sessions") {
      setSessionSpokeFilter(null);
    }
    setActiveTab(tab);
  }, []);

  useEffect(() => {
    if (!client.hasSnapshot) {
      return;
    }
    const handleKeyDown = (event: KeyboardEvent) => {
      if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === "k") {
        event.preventDefault();
        setSearchOpen((open) => !open);
        return;
      }

      if (event.key === "Escape") {
        if (searchOpen) {
          setSearchOpen(false);
        } else if (selectedDeviceId) {
          closeDevice();
        } else if (addDeviceOpen) {
          setAddDeviceOpen(false);
        } else if (settingsOpen) {
          setSettingsOpen(false);
        } else if (
          openCardMenuId &&
          activeTab === "library" &&
          visibleLibrary.some((card) => card.id === openCardMenuId)
        ) {
          setOpenCardMenuId(null);
        } else if (
          !event.repeat &&
          !event.isComposing &&
          !event.shiftKey &&
          !event.metaKey &&
          !event.ctrlKey &&
          !event.altKey &&
          !isEditableTarget(event.target) &&
          !isEditableTarget(document.activeElement) &&
          !client.snapshot.killSwitch.halted
        ) {
          event.preventDefault();
          triggerHalt();
        }
        return;
      }

      if (isEditableTarget(event.target) || event.metaKey || event.ctrlKey || event.altKey) {
        return;
      }

      if (event.key === "/") {
        event.preventDefault();
        setSearchOpen(true);
        return;
      }

      if (event.key === "+") {
        event.preventDefault();
        setAddDeviceOpen(true);
        return;
      }

      if (event.key.toLowerCase() === "t") {
        event.preventDefault();
        cycleTheme();
        return;
      }

      if (/^[1-9]$/.test(event.key)) {
        const index = Number(event.key) - 1;
        const target = visibleLibrary[index];
        if (target) {
          event.preventDefault();
          openDevice(target, true);
        }
      }
    };

    window.addEventListener("keydown", handleKeyDown);
    return () => window.removeEventListener("keydown", handleKeyDown);
  }, [
    activeTab,
    addDeviceOpen,
    client.hasSnapshot,
    client.snapshot.killSwitch.halted,
    closeDevice,
    cycleTheme,
    openCardMenuId,
    openDevice,
    searchOpen,
    selectedDeviceId,
    settingsOpen,
    triggerHalt,
    visibleLibrary,
  ]);

  const brainHost = window.location.host;

  if (!client.hasSnapshot) {
    return (
      <div className="app-shell" data-theme={client.snapshot.theme}>
        <ConnectionScreen
          mode={client.mode}
          brainHost={brainHost}
          onRetry={() => connectionRef.current?.retry()}
        />
      </div>
    );
  }

  return (
    <div className="app-shell" data-theme={client.snapshot.theme}>
      <TopBar
        fleetId={client.snapshot.fleetId}
        library={client.snapshot.library}
        mode={client.mode}
        brainHost={brainHost}
        onRetryConnection={() => connectionRef.current?.retry()}
        viewMode={viewMode}
        onViewModeChange={setViewMode}
        listening={client.listening}
        speaking={client.speaking}
        killSwitch={client.snapshot.killSwitch}
        onOpenSettings={() => setSettingsOpen(true)}
        onOpenAddDevice={() => setAddDeviceOpen(true)}
        onToggleMic={handleToggleMic}
        onToggleKillSwitch={handleToggleKillSwitch}
        onBroadcast={(text) =>
          dispatchCommand({ type: "broadcast_command", text, targetSpoke: null }, {
            sent: `Sent: ${text}`,
          })
        }
      />

      {toast && (
        <div
          className="toast-bar carbon"
          data-tone={toast.tone}
          role={toast.tone === "error" ? "alert" : "status"}
        >
          {toast.message}
        </div>
      )}

      <main className="main-content">
        {pendingConsents.length > 0 && (
          <div className="consent-strip-wrap" aria-label="Pending consent requests">
            {pendingConsents.map((item) => (
              <ConsentBanner
                key={`${item.spokeId}-${item.taskId}-${item.consent.consentId}`}
                spokeId={item.spokeId}
                spokeName={item.spokeName}
                taskId={item.taskId}
                consent={item.consent}
                halted={client.snapshot.killSwitch.halted}
                onResolve={handleResolveConsent}
                onInspectNode={(spokeId) => {
                  setSettingsOpen(false);
                  setAddDeviceOpen(false);
                  setActiveTab("library");
                  openDeviceById(spokeId);
                }}
              />
            ))}
          </div>
        )}

        {activeTab === "library" && (
          <section aria-label="Paired fleet devices">
            <div className="section-header">
              <div>
                <h1>Library</h1>
                {client.snapshot.library.length > 0 && (
                  <p className="section-subtitle">
                    {onlineCount} of {client.snapshot.library.length} devices online
                  </p>
                )}
              </div>

              {visibleTiers.length > 1 && (
              <div
                className="filter-row"
                role="tablist"
                aria-label="Filter devices by tier"
              >
                <button
                  type="button"
                  role="tab"
                  aria-selected={activeTier === "all"}
                  className="filter-tab"
                  data-active={activeTier === "all"}
                  onClick={() => handleSelectTierFilter("all")}
                >
                  <span>All</span>
                  <span className="count">
                    {client.snapshot.library.length}
                  </span>
                </button>
                {visibleTiers.map(({ tier, count }) => {
                  return (
                    <button
                      key={tier}
                      type="button"
                      role="tab"
                      aria-selected={activeTier === tier}
                      className="filter-tab"
                      data-active={activeTier === tier}
                      onClick={() => handleSelectTierFilter(tier)}
                    >
                      <span>{TIER_META[tier].label}</span>
                      <span className="count">{count}</span>
                    </button>
                  );
                })}
              </div>
              )}
            </div>

            {visibleLibrary.length === 0 ? (
              <EmptyState
                title="No devices paired"
                framed
                actions={
                  <>
                    <button
                      type="button"
                      className="primary-btn"
                      onClick={() => setAddDeviceOpen(true)}
                    >
                      Add Device
                    </button>
                    {client.snapshot.nearby.length > 0 && (
                      <button
                        type="button"
                        className="ghost-btn"
                        onClick={() => handleSelectTab("nearby")}
                      >
                        See {client.snapshot.nearby.length} nearby
                      </button>
                    )}
                  </>
                }
              >
                Pair a computer, board, or server to see it here and send it tasks.
              </EmptyState>
            ) : (
              <div className={viewMode === "grid" ? "device-grid" : "device-list"}>
                {visibleLibrary.map((card, index) => (
                  <DeviceCard
                    key={card.id}
                    card={card}
                    shortcutIndex={index < 9 ? index + 1 : null}
                    isBatchTarget={activeBatchTargets.includes(card.id)}
                    viewMode={viewMode}
                    menuOpen={openCardMenuId === card.id}
                    onMenuOpenChange={(open) =>
                      setOpenCardMenuId(open ? card.id : null)
                    }
                    onOpen={(target) => {
                      setOpenCardMenuId(null);
                      openDevice(target);
                    }}
                    onSetLocalFirst={(target) =>
                      handleSetRoute(target.id, {
                        mode: "automatic",
                        prefer: "local_first",
                      })
                    }
                    onSetCloudflareFirst={(target) =>
                      handleSetRoute(target.id, {
                        mode: "automatic",
                        prefer: "cloudflare_one_first",
                      })
                    }
                    onCopyEndpoint={(endpoint) => handleCopy(endpoint, "Endpoint")}
                  />
                ))}
              </div>
            )}

            <div className="kbd-hint-bar" aria-label="Keyboard shortcuts">
              {visibleLibrary.length > 0 && (
                <span className="kbd-hint">
                  <span className="kbd-cap">
                    {visibleLibrary.length > 1
                      ? `1–${Math.min(9, visibleLibrary.length)}`
                      : "1"}
                  </span>
                  <span>Open device</span>
                </span>
              )}
              <span className="kbd-hint">
                <span className="kbd-cap">/</span>
                <span>Search</span>
              </span>
              <span className="kbd-hint">
                <span className="kbd-cap">+</span>
                <span>Add device</span>
              </span>
              <span className="kbd-hint">
                <span className="kbd-cap">t</span>
                <span>Cycle theme ({THEME_META[client.snapshot.theme].label})</span>
              </span>
              <span className="kbd-hint">
                <span className="kbd-cap">Esc</span>
                <span>Close overlay / Halt fleet</span>
              </span>
            </div>
          </section>
        )}

        {activeTab === "nearby" && (
          <NearbyView
            candidates={client.snapshot.nearby}
            mcuPorts={client.snapshot.mcuPorts}
            halted={client.snapshot.killSwitch.halted}
            onOpenAddDevice={() => setAddDeviceOpen(true)}
            onPair={(candidateId, name) => {
              dispatchCommand({ type: "pair_nearby", candidateId, name }, {
                sent: `Pairing ${name} requested.`,
              });
            }}
            onPingMcu={(port) => {
              dispatchCommand({ type: "ping_mcu", port }, {
                sent: `Requested ping on ${port}.`,
              });
            }}
            onSetMcuPin={(port, pin, high) => {
              dispatchCommand({ type: "set_mcu_pin", port, pin, high }, {
                sent: `Requested GPIO ${pin} ${high ? "high" : "low"} on ${port}.`,
              });
            }}
          />
        )}

        {activeTab === "sessions" && (
          <SessionsView
            sessions={client.snapshot.sessions}
            onlineCount={onlineCount}
            deviceCount={client.snapshot.library.length}
            recentTurns={client.snapshot.recentTurns}
            screenWatcher={client.snapshot.screenWatcher}
            halted={client.snapshot.killSwitch.halted}
            spokeFilter={sessionSpokeFilter}
            onClearSpokeFilter={() => setSessionSpokeFilter(null)}
            onOpenSpoke={(spokeId) => {
              const found = client.snapshot.library.find(
                (card) => card.id === spokeId,
              );
              if (found) {
                openDevice(found);
              }
            }}
            onToggleScreenWatcher={(enabled) => {
              if (enabled && client.snapshot.killSwitch.halted) {
                showToast(
                  "Fleet is halted. Reset kill-switch to enable watcher.",
                  "error",
                );
                return;
              }
              dispatchCommand({ type: "toggle_screen_watcher", enabled }, {
                sent: enabled
                  ? "Screen watcher on requested."
                  : "Screen watcher off requested.",
              });
            }}
            onTriggerScreenTriage={() => {
              dispatchCommand({
                type: "dispatch_node_task",
                spokeId: null,
                intent: "screen_triage",
                instruction: null,
              }, {
                sent: "Screen triage requested.",
              });
            }}
          />
        )}
      </main>

      <BottomDock
        activeTab={activeTab}
        onSelectTab={handleSelectTab}
        onOpenSearch={() => setSearchOpen(true)}
        nearbyCount={client.snapshot.nearby.length}
        runningSessionsCount={runningSessionsCount}
      />

      {activeDeviceCard && (
        <DeviceSheet
          card={activeDeviceCard}
          detail={activeDeviceDetail}
          detailFailed={detailFailed}
          recentTasks={activeDeviceTasks}
          onRetryDetail={() => loadDetail(activeDeviceCard.id)}
          batchTargets={batchTargetCards}
          halted={client.snapshot.killSwitch.halted}
          instant={sheetInstant}
          onClose={closeDevice}
          onSwitchNode={openDeviceById}
          onSetRoute={handleSetRoute}
          onTriggerCapability={handleTriggerCapability}
          onDispatchTask={handleDispatchTask}
          onSubmitNodePrompt={handleSubmitNodePrompt}
          onCancelTask={handleCancelTask}
          onStartDesktopTask={handleStartDesktopTask}
          onPauseTask={handlePauseTask}
          onResumeTask={handleResumeTask}
          onSteerTask={handleSteerTask}
          onResolveConsent={handleResolveConsent}
          onClearOverlays={handleClearOverlays}
        />
      )}

      {addDeviceOpen && (
        <AddDeviceModal
          invite={client.pairInvite}
          onMintInvite={(deviceClass) => {
            dispatchCommand({ type: "start_pair", class: deviceClass }, {
              sent: "Pairing invite requested.",
            });
          }}
          onCopy={handleCopy}
          onClose={() => setAddDeviceOpen(false)}
        />
      )}

      {settingsOpen && (
        <SettingsDrawer
          theme={client.snapshot.theme}
          onSelectTheme={selectTheme}
          mode={client.mode}
          brainHost={brainHost}
          library={client.snapshot.library}
          secretPlane={client.snapshot.secretPlane}
          redactionRules={client.snapshot.redactionRules}
          retentionPolicySummary={client.snapshot.retentionPolicySummary}
          onClose={() => setSettingsOpen(false)}
        />
      )}

      {searchOpen && (
        <SearchModal
          library={client.snapshot.library}
          nearby={client.snapshot.nearby}
          sessions={client.snapshot.sessions}
          listening={client.listening}
          halted={client.snapshot.killSwitch.halted}
          onOpenDevice={(card) => openDevice(card, true)}
          onJumpNearby={() => handleSelectTab("nearby")}
          onJumpSessions={() => handleSelectTab("sessions")}
          onToggleMic={handleToggleMic}
          onToggleKillSwitch={handleToggleKillSwitch}
          onCycleTheme={cycleTheme}
          onOpenAddDevice={() => setAddDeviceOpen(true)}
          onClose={() => setSearchOpen(false)}
        />
      )}
    </div>
  );
}
