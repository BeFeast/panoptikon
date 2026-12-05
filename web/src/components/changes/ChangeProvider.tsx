"use client";

/**
 * App-wide state of the change workflow: the one pending change (any
 * module), the outcome of the last change this tab saw resolve, and the
 * actions. Mounted once in the app layout; `ChangeBanner` renders it.
 *
 *   const { pending, apply, confirm, rollback, revision } = useChange();
 *   const change = await apply({ op: "toggle", ids, enabled: false });
 *
 * `revision` increments on every transition, so pages can refetch.
 *
 * Gateway changes live on the Gateway, not in the Controller feed: when
 * `/api/v1/modules` advertises `gateway:changes`, the provider also polls
 * `/api/v1/gateway/changes` and routes Confirm / Roll back of a Gateway
 * change to the Gateway (`@/lib/gateway-ops`).
 */
import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState } from "react";
import { toast } from "sonner";
import {
  confirmChange,
  fetchChange,
  fetchPendingChange,
  rollbackChange,
  submitIngressChange,
  type Change,
  type IngressChangeRequest,
} from "@/lib/changes";
import {
  confirmGatewayChange,
  fetchGatewayChange,
  fetchGatewayPending,
  rollbackGatewayChange,
} from "@/lib/gateway-ops";
import { useModuleConfiguration } from "@/modules/useModuleConfiguration";

const POLL_PENDING_MS = 1_000;
const POLL_IDLE_MS = 5_000;

export interface ChangeContextValue {
  /** The pending change of any module, or null. */
  pending: Change | null;
  /** The last change this tab saw resolve (until dismissed). */
  outcome: Change | null;
  /** server clock − local clock, ms (for the countdown). */
  clockOffsetMs: number;
  /** A transition is in flight (apply / confirm / rollback). */
  busy: boolean;
  /** Increments on every transition. */
  revision: number;
  /** Apply an Ingress change; it becomes the pending change. Throws on error. */
  apply: (req: IngressChangeRequest) => Promise<Change>;
  confirm: () => Promise<void>;
  rollback: () => Promise<void>;
  /** Start tracking a change applied elsewhere (e.g. another module's API). */
  track: (change: Change) => void;
  refresh: () => Promise<void>;
  dismissOutcome: () => void;
}

const ChangeContext = createContext<ChangeContextValue | null>(null);

export function useChange(): ChangeContextValue {
  const ctx = useContext(ChangeContext);
  if (!ctx) throw new Error("useChange() must be used inside <ChangeProvider>");
  return ctx;
}

/** Same as `useChange`, but null outside the provider (optional consumers). */
export function useOptionalChange(): ChangeContextValue | null {
  return useContext(ChangeContext);
}

/** Milliseconds left until the pending change's deadline, ticking every second. */
export function useChangeCountdown(change: Change | null, clockOffsetMs: number): number | null {
  const [now, setNow] = useState(0);
  const active = change?.status === "pending";
  useEffect(() => {
    if (!active) return;
    const id = setInterval(() => setNow(Date.now()), 250);
    return () => clearInterval(id);
  }, [active]);
  if (!change || !active || !change.deadline) return null;
  // Before the first tick, use the server's own figure.
  if (now === 0) return change.remaining_ms ?? null;
  return Math.max(0, Date.parse(change.deadline) - (now + clockOffsetMs));
}

export function formatCountdown(ms: number): string {
  const s = Math.ceil(ms / 1000);
  return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, "0")}`;
}

function errorText(e: unknown): string {
  const msg = e instanceof Error ? e.message : String(e);
  return msg.replace(/^API error \d+: /, "");
}

export function ChangeProvider({ children }: { children: React.ReactNode }) {
  const [pending, setPending] = useState<Change | null>(null);
  const [outcome, setOutcome] = useState<Change | null>(null);
  const [clockOffsetMs, setClockOffsetMs] = useState(0);
  const [busy, setBusy] = useState(false);
  const [revision, setRevision] = useState(0);
  const pendingRef = useRef<Change | null>(null);
  const { data: modules } = useModuleConfiguration();
  const gatewayChanges = modules?.capabilities.includes("gateway:changes") ?? false;
  const gatewayRef = useRef(gatewayChanges);
  useEffect(() => {
    gatewayRef.current = gatewayChanges;
  }, [gatewayChanges]);

  const bump = useCallback(() => setRevision((r) => r + 1), []);

  const settle = useCallback(
    (resolved: Change) => {
      pendingRef.current = null;
      setPending(null);
      setOutcome(resolved);
      bump();
    },
    [bump],
  );

  const refresh = useCallback(async () => {
    const prev = pendingRef.current;
    // A tracked Gateway change is followed by id until it is terminal (it
    // may be validating or applying before its decision window opens).
    if (prev?.module === "gateway") {
      let c: Change;
      try {
        c = await fetchGatewayChange(prev.id);
      } catch {
        return;
      }
      if (pendingRef.current?.id !== prev.id) return;
      setClockOffsetMs(Date.parse(c.server_time) - Date.now());
      if (c.status === "pending") {
        pendingRef.current = c;
        setPending(c);
      } else {
        settle(c);
      }
      return;
    }
    let res;
    try {
      res = await fetchPendingChange();
    } catch {
      return; // offline or logged out: keep the last known state
    }
    setClockOffsetMs(Date.parse(res.server_time) - Date.now());
    let next = res.change;
    if (!next && gatewayRef.current) {
      try {
        next = await fetchGatewayPending();
        if (next) setClockOffsetMs(Date.parse(next.server_time) - Date.now());
      } catch {
        // Gateway unreachable: Controller changes still work
      }
    }
    if (prev && (!next || next.id !== prev.id)) {
      // The tracked change was resolved (here, elsewhere or by the timer).
      try {
        settle(await fetchChange(prev.id));
      } catch {
        settle({ ...prev, status: "rolled_back", resolved_by: "timer" });
      }
    }
    if (next) {
      if (!prev || prev.id !== next.id) bump();
      pendingRef.current = next;
      setPending(next);
    }
  }, [bump, settle]);

  useEffect(() => {
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout>;
    const loop = async () => {
      await refresh();
      if (cancelled) return;
      timer = setTimeout(loop, pendingRef.current ? POLL_PENDING_MS : POLL_IDLE_MS);
    };
    loop();
    return () => {
      cancelled = true;
      clearTimeout(timer);
    };
  }, [refresh]);

  const track = useCallback(
    (change: Change) => {
      if (change.status === "pending") {
        pendingRef.current = change;
        setPending(change);
        setOutcome(null);
        setClockOffsetMs(Date.parse(change.server_time) - Date.now());
        bump();
      } else {
        settle(change);
      }
    },
    [bump, settle],
  );

  const apply = useCallback(
    async (req: IngressChangeRequest) => {
      setBusy(true);
      try {
        const res = await submitIngressChange(req);
        if (!res.change) throw new Error("the server did not open a change");
        track(res.change);
        if (res.change.status === "failed") toast.error(res.change.result || "Change failed");
        return res.change;
      } finally {
        setBusy(false);
      }
    },
    [track],
  );

  const act = useCallback(
    async (fn: (id: string) => Promise<Change>, gatewayFn: (id: string) => Promise<Change>) => {
      const current = pendingRef.current;
      if (!current) return;
      setBusy(true);
      try {
        const next = await (current.module === "gateway" ? gatewayFn : fn)(current.id);
        // A Gateway rollback is accepted first and restores in the background.
        if (next.status === "pending") {
          pendingRef.current = next;
          setPending(next);
          bump();
        } else {
          settle(next);
        }
      } catch (e) {
        toast.error(errorText(e));
        await refresh();
      } finally {
        setBusy(false);
      }
    },
    [bump, refresh, settle],
  );

  const confirm = useCallback(() => act(confirmChange, confirmGatewayChange), [act]);
  const rollback = useCallback(() => act(rollbackChange, rollbackGatewayChange), [act]);
  const dismissOutcome = useCallback(() => setOutcome(null), []);

  const value = useMemo<ChangeContextValue>(
    () => ({
      pending,
      outcome,
      clockOffsetMs,
      busy,
      revision,
      apply,
      confirm,
      rollback,
      track,
      refresh,
      dismissOutcome,
    }),
    [pending, outcome, clockOffsetMs, busy, revision, apply, confirm, rollback, track, refresh, dismissOutcome],
  );

  return <ChangeContext.Provider value={value}>{children}</ChangeContext.Provider>;
}
