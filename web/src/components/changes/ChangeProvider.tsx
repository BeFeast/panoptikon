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
  anchorRemaining,
  confirmChange,
  fetchChange,
  fetchPendingChange,
  nextAnchor,
  rollbackChange,
  submitIngressChange,
  type Change,
  type CountdownAnchor,
  type IngressChangeRequest,
} from "@/lib/changes";
import {
  confirmGatewayChange,
  fetchGatewayChange,
  fetchGatewayPending,
  GatewayApiError,
  rollbackGatewayChange,
} from "@/lib/gateway-ops";
import { isBoundTo, bindingOf, type Approval } from "@/lib/gateway/approval";
import { confirmGate, escapeUntrustedText, type ConfirmGate } from "@/lib/gateway/confirm";
import { useModuleConfiguration } from "@/modules/useModuleConfiguration";

const POLL_PENDING_MS = 1_000;
const POLL_IDLE_MS = 5_000;

export interface ChangeContextValue {
  /** The pending change of any module, or null. */
  pending: Change | null;
  /** The last change this tab saw resolve (until dismissed). */
  outcome: Change | null;
  /** The pending change's window on the monotonic clock; read it with `useChangeCountdown`. */
  countdown: CountdownAnchor | null;
  /** The pending Gateway change cannot be read right now. */
  contactLost: boolean;
  /** A transition is in flight (apply / confirm / rollback). */
  busy: boolean;
  /** A rollback request is in flight. Unlike `busy`, a slow Confirm does not set it. */
  rollingBack: boolean;
  /** Increments on every transition. */
  revision: number;
  /** Apply an Ingress change; it becomes the pending change. Throws on error. */
  apply: (req: IngressChangeRequest) => Promise<Change>;
  confirm: () => Promise<void>;
  /** A signed approval that Confirm sends. null once the change, or what has to be signed, is another one. */
  approval: Approval | null;
  /** Attach an approval made for `binding` (`bindingOf`), or remove it. Ignored if the change has moved on since. */
  attachApproval: (approval: Approval | null, binding: string) => void;
  /** Confirm with an approval made for `binding`, unless the change has moved on since. */
  confirmWith: (approval: Approval, binding: string) => Promise<void>;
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

/**
 * Milliseconds left in the pending change's window, or null. Counts from the
 * server's `remaining_ms` with the monotonic clock (ADR #836 §9.5).
 */
export function useChangeCountdown(): number | null {
  const anchor = useContext(ChangeContext)?.countdown ?? null;
  const [now, setNow] = useState(0);
  const active = anchor !== null;
  useEffect(() => {
    if (!active) return;
    const id = setInterval(() => setNow(performance.now()), 250);
    return () => clearInterval(id);
  }, [active]);
  return anchor ? anchorRemaining(anchor, now) : null;
}

/** Whether the pending change can be confirmed now, and what is missing. */
export function useConfirmGate(): ConfirmGate | null {
  const ctx = useContext(ChangeContext);
  const remaining = useChangeCountdown();
  return ctx?.pending ? confirmGate(ctx.pending, remaining, ctx.contactLost, ctx.approval !== null) : null;
}

export function formatCountdown(ms: number): string {
  const s = Math.ceil(ms / 1000);
  return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, "0")}`;
}

function errorText(e: unknown): string {
  const msg = e instanceof Error ? e.message : String(e);
  return escapeUntrustedText(msg.replace(/^API error \d+: /, ""));
}

export function ChangeProvider({ children }: { children: React.ReactNode }) {
  const [pending, setPendingState] = useState<Change | null>(null);
  const [outcome, setOutcome] = useState<Change | null>(null);
  const [countdown, setCountdown] = useState<CountdownAnchor | null>(null);
  const [contactLost, setContactLost] = useState(false);
  const [working, setWorking] = useState(false);
  const [rollingBack, setRollingBack] = useState(false);
  const [attached, setAttached] = useState<{ binding: string; approval: Approval } | null>(null);
  const busy = working || rollingBack;
  const [revision, setRevision] = useState(0);
  const pendingRef = useRef<Change | null>(null);
  const { data: modules } = useModuleConfiguration();
  const gatewayChanges = modules?.capabilities.includes("gateway:changes") ?? false;
  const gatewayRef = useRef(gatewayChanges);
  useEffect(() => {
    gatewayRef.current = gatewayChanges;
  }, [gatewayChanges]);

  const bump = useCallback(() => setRevision((r) => r + 1), []);

  /** Every fresh answer about the pending change goes through here. */
  const setPending = useCallback((change: Change | null) => {
    const at = performance.now();
    pendingRef.current = change;
    setPendingState(change);
    if (!change) setAttached(null);
    setCountdown((prev) => nextAnchor(prev, change, at));
    setContactLost(false);
  }, []);

  const settle = useCallback(
    (resolved: Change) => {
      setPending(null);
      setOutcome(resolved);
      bump();
    },
    [bump, setPending],
  );

  const refresh = useCallback(async () => {
    const prev = pendingRef.current;
    // A tracked Gateway change is followed by id until it is terminal (it
    // may be validating or applying before its decision window opens).
    if (prev?.module === "gateway") {
      let c: Change;
      try {
        c = await fetchGatewayChange(prev.id);
      } catch (e) {
        // A refusal (4xx) is an answer; anything else means no contact. The
        // change stays pending on screen: the outcome is not known.
        const refused = e instanceof GatewayApiError && e.status < 500;
        if (pendingRef.current?.id !== prev.id) return;
        // The Gateway forgets a local change once it is decided on its console.
        if (prev.gateway?.localOnly && refused && e.status === 404) {
          setPending(null);
          bump();
          toast.info("The local change ended on the device. See Gateway history for the outcome.");
          return;
        }
        setContactLost(!refused);
        return;
      }
      if (pendingRef.current?.id !== prev.id) return;
      if (c.status === "pending") {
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
    let next = res.change;
    if (!next && gatewayRef.current) {
      try {
        next = await fetchGatewayPending();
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
      setPending(next);
    }
  }, [bump, setPending, settle]);

  /** Restarts the wait for the next poll, because the interval has changed. */
  const rescheduleRef = useRef<() => void>(() => {});
  useEffect(() => {
    let cancelled = false;
    let polling = false;
    let timer: ReturnType<typeof setTimeout>;
    const schedule = () => {
      clearTimeout(timer);
      timer = setTimeout(loop, pendingRef.current ? POLL_PENDING_MS : POLL_IDLE_MS);
    };
    const loop = async () => {
      polling = true;
      await refresh();
      polling = false;
      if (!cancelled) schedule();
    };
    // A running poll schedules the next one itself.
    rescheduleRef.current = () => {
      if (!cancelled && !polling) schedule();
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
        setPending(change);
        setOutcome(null);
        bump();
        // Do not wait for the end of the idle interval.
        rescheduleRef.current();
      } else {
        settle(change);
      }
    },
    [bump, setPending, settle],
  );

  const apply = useCallback(
    async (req: IngressChangeRequest) => {
      setWorking(true);
      try {
        const res = await submitIngressChange(req);
        if (!res.change) throw new Error("the server did not open a change");
        track(res.change);
        if (res.change.status === "failed") toast.error(res.change.result || "Change failed");
        return res.change;
      } finally {
        setWorking(false);
      }
    },
    [track],
  );

  const act = useCallback(
    async (
      fn: (id: string) => Promise<Change>,
      gatewayFn: (id: string) => Promise<Change>,
      setInFlight: (on: boolean) => void,
    ) => {
      const current = pendingRef.current;
      if (!current) return;
      setInFlight(true);
      try {
        const next = await (current.module === "gateway" ? gatewayFn : fn)(current.id);
        // A poll, or a rollback sent during a slow Confirm, already resolved it.
        if (pendingRef.current?.id !== current.id) {
          // The poll may have seen the revert before this rollback was
          // acknowledged; only the acknowledgement names who asked for it.
          if (next.status === "rolled_back") {
            setOutcome((o) => (o?.id === next.id && o.status === "rolled_back" ? next : o));
          }
          return;
        }
        // A Gateway rollback is accepted first and restores in the background.
        if (next.status === "pending") {
          setPending(next);
          bump();
        } else {
          settle(next);
        }
      } catch (e) {
        // The device refused this signature, so it cannot be sent again.
        if (e instanceof GatewayApiError && e.code === "approval_invalid") setAttached(null);
        toast.error(errorText(e));
        await refresh();
      } finally {
        setInFlight(false);
      }
    },
    [bump, refresh, setPending, settle],
  );

  const approval = pending && attached?.binding === bindingOf(pending) ? attached.approval : null;
  const attachApproval = useCallback((next: Approval | null, binding: string) => {
    if (isBoundTo(pendingRef.current, binding)) setAttached(next && { binding, approval: next });
  }, []);
  const confirmBound = useCallback(
    async (binding: string, own: Approval | null) => {
      // A poll can bring another change, or another challenge, after what the operator sees was drawn.
      if (!isBoundTo(pendingRef.current, binding)) {
        toast.error("The change has moved on. Look at it again. Nothing was confirmed.");
        return;
      }
      await act(confirmChange, (id) => confirmGatewayChange(id, own), setWorking);
    },
    [act],
  );
  const confirm = useCallback(
    async () => {
      if (pending) await confirmBound(bindingOf(pending), approval);
    },
    [approval, confirmBound, pending],
  );
  const confirmWith = useCallback((own: Approval, binding: string) => confirmBound(binding, own), [confirmBound]);
  const rollback = useCallback(() => act(rollbackChange, rollbackGatewayChange, setRollingBack), [act]);
  const dismissOutcome = useCallback(() => setOutcome(null), []);

  const value = useMemo<ChangeContextValue>(
    () => ({
      pending,
      outcome,
      countdown,
      contactLost,
      busy,
      rollingBack,
      revision,
      apply,
      confirm,
      approval,
      attachApproval,
      confirmWith,
      rollback,
      track,
      refresh,
      dismissOutcome,
    }),
    [pending, outcome, countdown, contactLost, busy, rollingBack, revision, apply, confirm, approval, attachApproval, confirmWith, rollback, track, refresh, dismissOutcome],
  );

  return <ChangeContext.Provider value={value}>{children}</ChangeContext.Provider>;
}
