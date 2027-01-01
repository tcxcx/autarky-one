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
import { ConsentBanner } from "./components/ConsentBanner";
import { DeviceCard } from "./components/DeviceCard";
import { DeviceSheet } from "./components/DeviceSheet";
import { NearbyView } from "./components/NearbyView";
import { SearchModal } from "./components/SearchModal";
import { SessionsView } from "./components/SessionsView";
import { SettingsDrawer } from "./components/SettingsDrawer";
import { TopBar, type ViewMode } from "./components/TopBar";
import {
  applyLocalCommand,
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
  const [activeBatchTargets, setActiveBatchTargets] = useState<string[]>([]);
  const [toast, setToast] = useState<ToastState | null>(null);

  const connectionRef = useRef<BrainConnectionHandle | null>(null);
  const pendingPairClassRef = useRef<DeviceClass>("linux_omarchy");
  const selectedDeviceIdRef = useRef<string | null>(null);
  const detailRequestSeqRef = useRef(0);
  const libraryRef = useRef<readonly DeviceCardView[]>(client.snapshot.library);
  const fleetIdRef = useRef<string>(client.snapshot.fleetId);
  const modeRef = useRef(client.mode);
  const secretPlaneRef = useRef(client.snapshot.secretPlane);
  const toastTimerRef = useRef<number | null>(null);
  const haltTimerRef = useRef<number | null>(null);

  libraryRef.current = client.snapshot.library;
  fleetIdRef.current = client.snapshot.fleetId;
  modeRef.current = client.mode;
  secretPlaneRef.current = client.snapshot.secretPlane;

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

  const openDevice = useCallback(
    (card: DeviceCardView, fromKeyboard = false) => {
      setOpenCardMenuId(null);
      setSheetInstant(fromKeyboard);
      const reqSeq = detailRequestSeqRef.current + 1;
      detailRequestSeqRef.current = reqSeq;
      selectedDeviceIdRef.current = card.id;
      setSelectedDeviceId(card.id);
      setSelectedDetail((prev) =>
        prev && prev.card.id === card.id
          ? { ...prev, card }
          : {
              card,
              osSummary: "Loading device details…",
              chipSummary: null,
              loadPct: null,
              batteryPct: null,
              capabilities: [],
              secretHealth: [],
              dualBootPair: null,
              recentTasks: card.evaristo.activeTask
                ? [card.evaristo.activeTask]
                : card.evaristo.lastCompletedTask
                  ? [card.evaristo.lastCompletedTask]
                  : [],
              securityFooter: "Loading security posture…",
              sessionBootId: null,
              displays: [],
              permissions: {
                screenRecording: "unknown",
                accessibility: "unknown",
                postInput: "unknown",
                listenInput: "unknown",
                portalRemoteDesktop: "unknown",
                elevatedUipiRestricted: false,
                secureEventInputActive: false,
              },
              canCaptureScreen: false,
              canInjectInput: false,
              canRenderOverlay: false,
              keyboardLayout: null,
            },
      );
      void fetchDeviceDetail(
        modeRef.current,
        card,
        secretPlaneRef.current,
      ).then((detail) => {
        if (
          detailRequestSeqRef.current === reqSeq &&
          selectedDeviceIdRef.current === detail.card.id
        ) {
          setSelectedDetail((prev) => {
            if (!prev || prev.card.id !== detail.card.id) {
              return detail;
            }
            const mergedRecentTasks = mergeRecentTasks(
              prev.recentTasks,
              detail.recentTasks,
            );
            const keepPrevCard = isEvaristoSummaryNewer(
              prev.card.evaristo,
              detail.card.evaristo,
            );
            return {
              ...detail,
              card: keepPrevCard ? prev.card : detail.card,
              recentTasks: mergedRecentTasks,
            };
          });
        }
      });
    },
    [],
  );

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
        secretPlaneRef.current = snapshot.secretPlane;
        setClient((prev) => ({
          ...prev,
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
        modeRef.current = mode;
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
      if (command.type === "set_theme") {
        saveStoredTheme(command.theme, fleetIdRef.current);
      }
      const isPreview = client.mode === "preview";
      const appliesLocally =
        isPreview || command.type === "set_theme" || command.type === "set_route";
      const delivered =
        isPreview || (connectionRef.current?.send(command) ?? false);
      if (!delivered && command.type !== "set_theme") {
        showToast(feedback.failed ?? NOT_SENT_MESSAGE, "error");
        return false;
      }
      if (appliesLocally) {
        setClient((prev) => applyLocalCommand(prev, command));
      }
      if (feedback.sent) {
        showToast(feedback.sent);
      }
      return true;
    },
    [client.mode, showToast],
  );

  const visibleLibrary = useMemo(() => {
    if (tierFilter === "all") {
      return client.snapshot.library;
    }
    return client.snapshot.library.filter((card) => card.tier === tierFilter);
  }, [client.snapshot.library, tierFilter]);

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

  const activeDeviceDetail = useMemo(() => {
    if (!activeDeviceCard || !selectedDetail) {
      return null;
    }
    if (selectedDetail.card.id !== activeDeviceCard.id) {
      return null;
    }
    const cardTasks = [
      activeDeviceCard.evaristo.activeTask,
      activeDeviceCard.evaristo.lastCompletedTask,
    ].filter((task): task is NonNullable<typeof task> => task !== null);
    return {
      ...selectedDetail,
      card: activeDeviceCard,
      recentTasks: mergeRecentTasks(selectedDetail.recentTasks, cardTasks),
    };
  }, [activeDeviceCard, selectedDetail]);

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
    const isPreview = client.mode === "preview";
    const delivered = dispatchCommand(
      { type: "trigger_kill_switch" },
      {
        sent: isPreview
          ? "Preview: halted. No fleet is connected."
          : "Halt sent. Waiting for the Brain.",
        failed:
          "Halt NOT sent. No connection to the Brain. The fleet may still be running.",
      },
    );
    if (!delivered || isPreview) {
      return;
    }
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
  }, [client.mode, dispatchCommand, showToast]);

  useEffect(() => {
    if (client.snapshot.killSwitch.halted && haltTimerRef.current !== null) {
      window.clearTimeout(haltTimerRef.current);
      haltTimerRef.current = null;
      showToast("Halt confirmed by the Brain.");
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
          ? "Evaristo mic muted."
          : "Evaristo listening (EN / ES).",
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
        sent: `Route updated for ${spokeId}.`,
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
      if (client.mode === "preview") {
        showToast(
          `Preview mode. Connect to a live Brain to run ${INTENT_META[intent].label} on ${spokeId}.`,
        );
        return;
      }
      dispatchCommand({
        type: "dispatch_node_task",
        spokeId,
        intent,
        instruction,
      }, {
        sent: `${INTENT_META[intent].label} queued on ${spokeId}.`,
      });
    },
    [client.mode, client.snapshot.killSwitch.halted, dispatchCommand, showToast],
  );

  const handleSubmitNodePrompt = useCallback(
    (spokeId: string, text: string): boolean => {
      if (client.snapshot.killSwitch.halted) {
        showToast("Fleet is halted. Reset kill-switch to send tasks.", "error");
        return false;
      }
      if (client.mode === "preview") {
        showToast(
          `Preview mode. Connect to a live Brain to dispatch directly to ${spokeId}.`,
        );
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
    [client.mode, client.snapshot.killSwitch.halted, dispatchCommand, showToast],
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
        sent: client.mode === "preview"
          ? `Preview: started desktop task on ${target.spokeId} Display #${target.displayId}.`
          : `Desktop task started on ${target.spokeId} Display #${target.displayId}.`,
      });
    },
    [client.mode, client.snapshot.killSwitch.halted, dispatchCommand, showToast],
  );

  const handlePauseTask = useCallback(
    (spokeId: string, taskId: TaskId) => {
      dispatchCommand({
        type: "pause_node_task",
        spokeId,
        taskId,
      }, {
        sent: `Paused task #${taskId} on ${spokeId}.`,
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
        sent: `Resumed task #${taskId} on ${spokeId}.`,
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
          ? `Approved consent #${consentId} on ${spokeId}.`
          : `Denied consent #${consentId} on ${spokeId}.`,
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
      if (client.mode === "preview") {
        showToast(
          displayId !== null
            ? `Preview: cleared overlays on ${spokeId} Display #${displayId}.`
            : `Preview: cleared overlays on ${spokeId}.`,
        );
      }
    },
    [client.mode, dispatchCommand, showToast],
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

  return (
    <div className="app-shell" data-theme={client.snapshot.theme}>
      <TopBar
        fleetId={client.snapshot.fleetId}
        library={client.snapshot.library}
        mode={client.mode}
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
            sent: client.mode === "preview"
              ? `Preview mode. Recorded turn: ${text}`
              : `Dispatching: ${text}`,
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
                <p className="section-subtitle">
                  {onlineCount} of {client.snapshot.library.length} devices online ·{" "}
                  {client.snapshot.securityBadge}
                </p>
              </div>

              <div
                className="filter-row"
                role="tablist"
                aria-label="Filter devices by tier"
              >
                <button
                  type="button"
                  role="tab"
                  aria-selected={tierFilter === "all"}
                  className="filter-tab"
                  data-active={tierFilter === "all"}
                  onClick={() => handleSelectTierFilter("all")}
                >
                  <span>All</span>
                  <span className="count">
                    {client.snapshot.library.length}
                  </span>
                </button>
                {TIER_ORDER.map((tier) => {
                  const count = client.snapshot.library.filter(
                    (card) => card.tier === tier,
                  ).length;
                  return (
                    <button
                      key={tier}
                      type="button"
                      role="tab"
                      aria-selected={tierFilter === tier}
                      className="filter-tab"
                      data-active={tierFilter === tier}
                      onClick={() => handleSelectTierFilter(tier)}
                    >
                      <span>{TIER_META[tier].label}</span>
                      <span className="count">{count}</span>
                    </button>
                  );
                })}
              </div>
            </div>

            {visibleLibrary.length === 0 ? (
              <div className="empty-state" data-framed="true">
                <strong>No devices in this tier yet.</strong>
                <span>Use Add Device, or pair hardware from Nearby.</span>
              </div>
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
              <span className="kbd-hint">
                <span className="kbd-cap">1–9</span>
                <span>Open device</span>
              </span>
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
            onPair={(candidateId, name) => {
              dispatchCommand({ type: "pair_nearby", candidateId, name }, {
                sent: `Paired ${name} into Library.`,
              });
            }}
            onPingMcu={(port) => {
              if (client.mode === "preview") {
                showToast(`Preview mode. Connect to a live Brain to ping ${port}.`);
                return;
              }
              dispatchCommand({ type: "ping_mcu", port }, {
                sent: `Requested ping on ${port}.`,
              });
            }}
            onSetMcuPin={(port, pin, high) => {
              if (client.mode === "preview") {
                showToast(
                  `Preview mode. Connect to a live Brain to set GPIO ${pin} ${high ? "high" : "low"} on ${port}.`,
                );
                return;
              }
              dispatchCommand({ type: "set_mcu_pin", port, pin, high }, {
                sent: `Requested GPIO ${pin} ${high ? "high" : "low"} on ${port}.`,
              });
            }}
          />
        )}

        {activeTab === "sessions" && (
          <SessionsView
            sessions={client.snapshot.sessions}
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
                  ? "Clef-Flash screen watcher active."
                  : "Clef-Flash screen watcher paused.",
              });
            }}
            onTriggerScreenTriage={() => {
              if (client.mode === "preview") {
                showToast("Preview mode. Connect to a live Brain to run screen triage.");
                return;
              }
              dispatchCommand({
                type: "dispatch_node_task",
                spokeId: null,
                intent: "screen_triage",
                instruction: null,
              }, {
                sent: "Clef-Flash screen triage requested.",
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

      {activeDeviceDetail && (
        <DeviceSheet
          detail={activeDeviceDetail}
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
              sent: "Single-use pairing invite minted.",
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
