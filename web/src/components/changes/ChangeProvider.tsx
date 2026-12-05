"use client";

/**
 * App-wide state of the change workflow: the one pending change (any
 * module), the outcome of the last change this tab saw resolve, and the
 * actions. Mounted once in the app layout; `ChangeBanner` renders it.
 *
 *   const { pending, apply, confirm, rollback, revision } = useChange();
 *   const change = await apply({ op: "toggle", ids, enabled: false });
 *
 * Changes come from sources: the Controller (Ingress, cutover) and, when
 * `/api/v1/modules` reports `gateway:changes`, the Gateway API
 * (`@/lib/gateway/changes`). A module that submits elsewhere hands the
 * result to `track()`; confirm / rollback go back to the change's source.
 *
 * `revision` increments on every transition, so pages can refetch.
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
} from "@/lib/gateway/changes";
import { useModuleConfiguration } from "@/modules/useModuleConfiguration";

const POLL_PENDING_MS = 1_000;
const POLL_IDLE_MS = 5_000;

export interface ChangeContextValue {
  /** The pending change of any module, or null. */
  pending: Change | null;
  /** The last change this tab saw resolve (until dismissed). */
  outcome: Change | null;
  /** Clock of the pending change's server − local clock, ms (for the countdown). */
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

/** Where changes live and how to decide them. */
interface ChangeSource {
  /** The change awaiting a decision there, or null. */
  pending: () => Promise<Change | null>;
  /** Re-read a change; null when the source no longer knows it. */
  get: (id: string) => Promise<Change | null>;
  confirm: (id: string) => Promise<Change>;
  rollback: (id: string) => Promise<Change>;
}

const CONTROLLER: ChangeSource = {
  pending: async () => (await fetchPendingChange()).change,
  get: fetchChange,
  confirm: confirmChange,
  rollback: rollbackChange,
};

const GATEWAY: ChangeSource = {
  pending: fetchGatewayPending,
  get: fetchGatewayChange,
  confirm: confirmGatewayChange,
  rollback: rollbackGatewayChange,
};

const sourceOf = (c: Change) => (c.source === "gateway" ? GATEWAY : CONTROLLER);
const offsetOf = (c: Change) => {
  const t = Date.parse(c.server_time);
  return Number.isFinite(t) ? t - Date.now() : 0;
};

export function ChangeProvider({ children }: { children: React.ReactNode }) {
  const [pending, setPending] = useState<Change | null>(null);
  const [outcome, setOutcome] = useState<Change | null>(null);
  const [clockOffsetMs, setClockOffsetMs] = useState(0);
  const [busy, setBusy] = useState(false);
  const [revision, setRevision] = useState(0);
  const pendingRef = useRef<Change | null>(null);
  const { data: modules } = useModuleConfiguration();
  const gatewayEnabled = !!modules?.capabilities.includes("gateway:changes");
  const sourcesRef = useRef<ChangeSource[]>([CONTROLLER]);
  useEffect(() => {
    sourcesRef.current = gatewayEnabled ? [CONTROLLER, GATEWAY] : [CONTROLLER];
  }, [gatewayEnabled]);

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

  /** Show `next` as the pending change; bump when it is new or its steps moved. */
  const hold = useCallback(
    (next: Change) => {
      const prev = pendingRef.current;
      pendingRef.current = next;
      setPending(next);
      setClockOffsetMs(offsetOf(next));
      if (!prev || prev.id !== next.id) {
        setOutcome(null);
        bump();
      }
    },
    [bump],
  );

  const refresh = useCallback(async () => {
    const prev = pendingRef.current;
    if (prev) {
      // Follow the tracked change at its source until it resolves.
      let next: Change | null;
      try {
        next = await sourceOf(prev).get(prev.id);
      } catch {
        return; // offline or logged out: keep the last known state
      }
      if (pendingRef.current?.id !== prev.id) return;
      if (!next) {
        // The source forgot it (e.g. a Gateway local recovery receipt).
        pendingRef.current = null;
        setPending(null);
        bump();
      } else if (next.status === "pending") {
        hold(next);
      } else {
        settle(next);
      }
      return;
    }
    for (const source of sourcesRef.current) {
      let next: Change | null;
      try {
        next = await source.pending();
      } catch {
        continue;
      }
      if (next && !pendingRef.current) {
        hold(next);
        return;
      }
    }
  }, [bump, hold, settle]);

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
  }, [refresh, gatewayEnabled]);

  const track = useCallback(
    (change: Change) => {
      if (change.status === "pending") hold(change);
      else settle(change);
    },
    [hold, settle],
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
    async (decision: "confirm" | "rollback") => {
      const current = pendingRef.current;
      if (!current) return;
      setBusy(true);
      try {
        const source = sourceOf(current);
        // A Gateway rollback is accepted (202) and finishes in the background.
        track(await (decision === "confirm" ? source.confirm(current.id) : source.rollback(current.id)));
      } catch (e) {
        toast.error(errorText(e));
        await refresh();
      } finally {
        setBusy(false);
      }
    },
    [refresh, track],
  );

  const confirm = useCallback(() => act("confirm"), [act]);
  const rollback = useCallback(() => act("rollback"), [act]);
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
