"use client";

/**
 * Gateway write transactions for the whole app.
 *
 * Every gateway write is applied at once with a confirm deadline; without
 * `POST /confirm` the gateway rolls it back by itself. This provider tracks
 * the pending transaction (persisted in localStorage and re-read from
 * `/transactions`, so it survives reloads and navigation), the outcome, the
 * staged batch and the edit lock that other screens use.
 */

import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState } from "react";
import { usePathname } from "next/navigation";
import { useSWRConfig } from "swr";
import { toast } from "sonner";
import {
  GatewayApiError,
  confirmTransaction,
  fetchAccess,
  fetchDesiredState,
  fetchTransactions,
  putDesiredState,
  rollbackTransaction,
  subscribeToGatewayPending,
  writeResource,
  type ResourceWrite,
} from "@/lib/gateway/api";
import { applyOps, newOpId, type StagedOp } from "@/lib/gateway/staging";
import type { ApplyResult, GatewayAccess, Generation, TransactionList } from "@/lib/gateway/types";

export interface TrackedTx {
  id: string;
  generation: number;
  deadline: number;
  label: string;
  state_diff: string;
  rendered_diff: string;
  files_changed: string[];
  warnings: string[];
  by?: string;
  actor?: string | null;
  /** `cli` = started on the gateway itself: decided there only (`409 local_transaction`). */
  source?: "api" | "cli" | "restore";
}

export interface TxOutcome {
  status: "confirmed" | "rolled_back" | "failed" | "unknown";
  generation: number;
  label: string;
  reason: string | null;
  at: number;
}

interface GatewayTxContextValue {
  access: GatewayAccess | null;
  canWrite: boolean;
  tracked: TrackedTx | null;
  checkingPending: boolean;
  outcome: TxOutcome | null;
  staged: StagedOp[];
  confirmTimeout: number;
  clockOffset: number;
  busy: "confirm" | "rollback" | "apply" | "write" | null;
  /** Why edits are disabled now, or null when editing is allowed. */
  editLock: string | null;
  setConfirmTimeout: (secs: number) => void;
  write: (w: ResourceWrite, label: string) => Promise<ApplyResult>;
  /** Apply ops in one `PUT /desired-state` with If-Match (renames; replace never renames). */
  writeOps: (ops: Omit<StagedOp, "id">[], label: string) => Promise<ApplyResult>;
  stage: (op: Omit<StagedOp, "id">) => void;
  unstage: (id: string) => void;
  clearStaged: () => void;
  applyStaged: () => Promise<void>;
  confirm: () => Promise<void>;
  rollback: () => Promise<void>;
  dismissOutcome: () => void;
  refresh: () => Promise<void>;
  trackApplyResult: (result: ApplyResult, label: string) => void;
}

const GatewayTxContext = createContext<GatewayTxContextValue | null>(null);

const LS_TX = "panoptikon.gateway.tx";
const LS_OUTCOME = "panoptikon.gateway.outcome";
const LS_STAGED = "panoptikon.gateway.staged";
const LS_TIMEOUT = "panoptikon.gateway.confirmTimeout";

function lsGet<T>(key: string): T | null {
  try {
    const raw = window.localStorage.getItem(key);
    return raw ? (JSON.parse(raw) as T) : null;
  } catch {
    return null;
  }
}

function lsSet(key: string, value: unknown) {
  try {
    if (value === null || value === undefined) window.localStorage.removeItem(key);
    else window.localStorage.setItem(key, JSON.stringify(value));
  } catch {
    /* storage unavailable: state lives in memory only */
  }
}

export const LOCK_PENDING = "Confirm or roll back the pending gateway change first.";
export const LOCK_READ_ONLY = "Your role is read-only: gateway changes are disabled.";

function outcomeFromGeneration(gen: Generation | undefined, tracked: TrackedTx): TxOutcome {
  const now = Math.floor(Date.now() / 1000);
  if (!gen) {
    return { status: "unknown", generation: tracked.generation, label: tracked.label, reason: "The transaction is no longer pending.", at: now };
  }
  const status =
    gen.status === "confirmed" || gen.status === "no_change"
      ? "confirmed"
      : gen.status === "rolled_back"
        ? "rolled_back"
        : gen.status === "failed"
          ? "failed"
          : "unknown";
  const reason =
    gen.reason ??
    (status === "rolled_back" ? "Not confirmed before the deadline." : status === "failed" ? "The apply failed on the gateway." : null);
  return { status, generation: gen.generation, label: tracked.label, reason, at: now };
}

export function GatewayTxProvider({ children }: { children: React.ReactNode }) {
  const pathname = usePathname() || "";
  const onGatewayPage = pathname.startsWith("/gateway");
  const { mutate } = useSWRConfig();

  const [hydrated, setHydrated] = useState(false);
  const [access, setAccess] = useState<GatewayAccess | null>(null);
  const [tracked, setTrackedState] = useState<TrackedTx | null>(null);
  const [pendingHint, setPendingHintState] = useState<string | null>(null);
  const [outcome, setOutcome] = useState<TxOutcome | null>(null);
  const [staged, setStaged] = useState<StagedOp[]>([]);
  const [confirmTimeout, setConfirmTimeoutState] = useState(300);
  const [clockOffset, setClockOffset] = useState(0);
  const [busy, setBusy] = useState<GatewayTxContextValue["busy"]>(null);
  const [forbidden, setForbidden] = useState(false);
  const trackedRef = useRef<TrackedTx | null>(null);
  const pendingHintRef = useRef<string | null>(null);
  const setPendingHint = useCallback((id: string | null) => {
    pendingHintRef.current = id;
    setPendingHintState(id);
  }, []);
  // Keep the ref in step synchronously, so a poll that lands right after a
  // write sees the transaction this tab started.
  const setTracked = useCallback((t: TrackedTx | null) => {
    trackedRef.current = t;
    setTrackedState(t);
  }, []);
  const localChange = useRef(0);
  const refreshSequence = useRef(0);

  // Restore persisted state after mount (localStorage is client-only).
  useEffect(() => {
    const saved = lsGet<TrackedTx>(LS_TX);
    setTracked(saved);
    setPendingHint(saved?.id ?? null);
    setOutcome(lsGet<TxOutcome>(LS_OUTCOME));
    setStaged(lsGet<StagedOp[]>(LS_STAGED) ?? []);
    const t = lsGet<number>(LS_TIMEOUT);
    if (typeof t === "number" && t >= 10 && t <= 1800) setConfirmTimeoutState(t);
    setHydrated(true);
  }, [setPendingHint, setTracked]);

  useEffect(() => {
    if (hydrated) lsSet(LS_TX, tracked);
  }, [tracked, hydrated]);
  useEffect(() => {
    if (hydrated) lsSet(LS_OUTCOME, outcome);
  }, [outcome, hydrated]);
  useEffect(() => {
    if (hydrated) lsSet(LS_STAGED, staged.length ? staged : null);
  }, [staged, hydrated]);

  const revalidateData = useCallback(() => {
    void mutate((key) => typeof key === "string" && (key.startsWith("gw:") || key.startsWith("gateway:")));
  }, [mutate]);

  const settle = useCallback(
    (o: TxOutcome) => {
      localChange.current += 1;
      setPendingHint(null);
      setTracked(null);
      setOutcome(o);
      revalidateData();
    },
    [revalidateData, setPendingHint, setTracked],
  );

  const handleList = useCallback(
    (list: TransactionList) => {
      const current = trackedRef.current;
      const pending = list.pending ?? null;
      if (pending) {
        if (!current || current.id !== pending.id) {
          // Adopt a pending transaction started elsewhere (another tab, user or the CLI).
          const gen = list.generations.find((g) => g.generation === pending.generation);
          setTracked({
            id: pending.id,
            generation: pending.generation,
            deadline: pending.deadline,
            label: pending.source === "cli" ? "Change applied from the gateway CLI" : "Pending gateway change",
            state_diff: pending.state_diff ?? gen?.summary ?? "",
            rendered_diff: pending.rendered_diff ?? "",
            files_changed: [],
            warnings: [],
            by: pending.by,
            actor: pending.actor,
            source: pending.source,
          });
          setOutcome(null);
        } else if (current.deadline !== pending.deadline) {
          setTracked({ ...current, deadline: pending.deadline });
        }
        return;
      }
      if (current) {
        const gen = list.generations.find(
          (g) => (g.transaction_id && g.transaction_id === current.id) || g.generation === current.generation,
        );
        settle(outcomeFromGeneration(gen, current));
      }
    },
    [settle, setTracked],
  );

  const refresh = useCallback(async () => {
    const sequence = ++refreshSequence.current;
    const revision = localChange.current;
    try {
      const res = await fetchTransactions();
      if (sequence !== refreshSequence.current || revision !== localChange.current) return;
      if (res.serverTime) setClockOffset(res.serverTime - Math.floor(Date.now() / 1000));
      handleList(res.data);
      setPendingHint(null);
    } catch {
      /* the page shows gateway errors; the banner keeps its last state */
    }
  }, [handleList, setPendingHint]);

  useEffect(() => subscribeToGatewayPending((id) => {
    if (pendingHintRef.current === id || (!pendingHintRef.current && trackedRef.current?.id === id)) return;
    setPendingHint(id);
    void refresh();
  }), [refresh, setPendingHint]);

  // Verify authority even when the banner was restored outside the Gateway pages.
  const needsAccess = onGatewayPage || tracked !== null || pendingHint !== null;
  useEffect(() => {
    if (!needsAccess || access) return;
    let active = true;
    fetchAccess()
      .then((result) => { if (active) setAccess(result); })
      .catch(() => { if (active) setAccess({ can_write: false, role: null }); });
    return () => { active = false; };
  }, [needsAccess, access]);

  // Poll: on gateway pages always, elsewhere only while a transaction is tracked.
  const polling = hydrated && needsAccess;
  const fast = tracked !== null || pendingHint !== null;
  useEffect(() => {
    if (!polling) return;
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const loop = async () => {
      await refresh();
      if (!cancelled) timer = setTimeout(loop, fast ? 2000 : 10000);
    };
    void loop();
    return () => {
      cancelled = true;
      if (timer) clearTimeout(timer);
    };
  }, [polling, fast, refresh]);

  const onApplyResult = useCallback(
    (res: ApplyResult, label: string) => {
      if (res.status === "pending" && res.transaction) {
        localChange.current += 1;
        setPendingHint(null);
        setOutcome(null);
        setTracked({
          id: res.transaction.id,
          generation: res.transaction.generation,
          deadline: res.transaction.deadline,
          label,
          state_diff: res.state_diff ?? "",
          rendered_diff: res.rendered_diff ?? "",
          files_changed: res.files_changed ?? [],
          warnings: res.warnings ?? [],
          by: res.transaction.by,
          actor: res.transaction.actor,
          source: res.transaction.source,
        });
      } else if (res.status === "no_change") {
        toast.success("Saved — the rendered config did not change, nothing to confirm.");
      } else {
        toast.info("No change: the gateway already has this configuration.");
      }
      revalidateData();
    },
    [revalidateData, setPendingHint, setTracked],
  );

  const handleWriteError = useCallback(
    (e: unknown, label: string) => {
      if (e instanceof GatewayApiError) {
        if (e.status === 403) setForbidden(true);
        if (e.code === "transaction_pending" || e.status === 0 || e.status === 502 || e.status === 504) {
          void refresh();
        }
        if (e.code === "store_write_failed") {
          // The gateway could not record the change and already rolled it back.
          settle({
            status: "failed",
            generation: trackedRef.current?.generation ?? 0,
            label,
            reason: `${e.message} The gateway already rolled the change back.`,
            at: Math.floor(Date.now() / 1000),
          });
        }
      }
    },
    [refresh, settle],
  );

  const write = useCallback(
    async (w: ResourceWrite, label: string) => {
      setBusy("write");
      try {
        const res = await writeResource(w, confirmTimeout);
        onApplyResult(res, label);
        return res;
      } catch (e) {
        handleWriteError(e, label);
        throw e;
      } finally {
        setBusy(null);
      }
    },
    [confirmTimeout, onApplyResult, handleWriteError],
  );

  const stage = useCallback((op: Omit<StagedOp, "id">) => {
    setStaged((prev) => [...prev, { ...op, id: newOpId() }]);
  }, []);
  const unstage = useCallback((id: string) => setStaged((prev) => prev.filter((o) => o.id !== id)), []);
  const clearStaged = useCallback(() => setStaged([]), []);

  // Read the current state (redacted fields stay `<redacted>`, which keeps
  // them), apply the ops and send one PUT with If-Match.
  const putOps = useCallback(
    async (ops: Omit<StagedOp, "id">[], label: string) => {
      const cur = await fetchDesiredState();
      if (!cur.etag) throw new Error("The gateway did not return an ETag for the desired state.");
      const next = applyOps(cur.data, ops.map((o, i) => ({ ...o, id: String(i) })));
      const res = await putDesiredState(next, cur.etag, confirmTimeout);
      onApplyResult(res, label);
      return res;
    },
    [confirmTimeout, onApplyResult],
  );

  const writeOps = useCallback(
    async (ops: Omit<StagedOp, "id">[], label: string) => {
      setBusy("write");
      try {
        return await putOps(ops, label);
      } catch (e) {
        handleWriteError(e, label);
        throw e;
      } finally {
        setBusy(null);
      }
    },
    [putOps, handleWriteError],
  );

  const applyStaged = useCallback(async () => {
    if (staged.length === 0) return;
    setBusy("apply");
    const label = staged.length === 1 ? staged[0].label : `${staged.length} staged changes`;
    try {
      await putOps(staged, label);
      setStaged([]);
    } catch (e) {
      handleWriteError(e, label);
      if (e instanceof GatewayApiError && e.status === 412) {
        toast.error("The gateway state changed while applying. Press Apply again to re-apply the staged edits on the new state.");
      } else {
        const details = e instanceof GatewayApiError && e.details.length ? ` — ${e.details.join("; ")}` : "";
        toast.error(`Apply failed: ${e instanceof Error ? e.message : String(e)}${details}`);
      }
    } finally {
      setBusy(null);
    }
  }, [staged, putOps, handleWriteError]);

  const decide = useCallback(
    async (kind: "confirm" | "rollback") => {
      const cur = trackedRef.current;
      if (!cur || pendingHintRef.current || !access?.can_write || forbidden || cur.source === "cli") return;
      setBusy(kind);
      try {
        const out = kind === "confirm" ? await confirmTransaction(cur.id) : await rollbackTransaction(cur.id);
        settle({
          status: out.status === "confirmed" ? "confirmed" : "rolled_back",
          generation: out.generation,
          label: cur.label,
          reason:
            out.message ??
            (out.status === "rolled_back"
              ? kind === "confirm"
                ? "Rolled back before the confirm arrived."
                : "Rolled back on request."
              : null),
          at: Math.floor(Date.now() / 1000),
        });
      } catch (e) {
        const code = e instanceof GatewayApiError ? e.code : "";
        if (code === "local_transaction") {
          setTracked({ ...cur, source: "cli" });
          toast.error("This change was started on the gateway itself; confirm or roll it back there.");
        } else if (code === "transaction_mismatch") {
          toast.error("Another change is pending now; the banner shows it.");
        } else if (code === "store_write_failed") {
          handleWriteError(e, cur.label);
        } else {
          toast.error(`${kind === "confirm" ? "Confirm" : "Rollback"} failed: ${e instanceof Error ? e.message : String(e)}`);
        }
        await refresh();
      } finally {
        setBusy(null);
      }
    },
    [access, forbidden, settle, refresh, setTracked, handleWriteError],
  );
  const confirm = useCallback(() => decide("confirm"), [decide]);
  const rollback = useCallback(() => decide("rollback"), [decide]);

  const setConfirmTimeout = useCallback((secs: number) => {
    setConfirmTimeoutState(secs);
    lsSet(LS_TIMEOUT, secs);
  }, []);

  const canWrite = !forbidden && access?.can_write === true;
  const checkingPending = pendingHint !== null;
  const editLock = tracked || checkingPending ? LOCK_PENDING
    : !access ? "Checking gateway permissions…"
    : !canWrite ? LOCK_READ_ONLY
    : busy ? "Working…" : null;

  const value = useMemo<GatewayTxContextValue>(
    () => ({
      access,
      canWrite,
      tracked,
      checkingPending,
      outcome,
      staged,
      confirmTimeout,
      clockOffset,
      busy,
      editLock,
      setConfirmTimeout,
      write,
      writeOps,
      stage,
      unstage,
      clearStaged,
      applyStaged,
      confirm,
      rollback,
      dismissOutcome: () => setOutcome(null),
      refresh,
      trackApplyResult: onApplyResult,
    }),
    [access, canWrite, tracked, checkingPending, outcome, staged, confirmTimeout, clockOffset, busy, editLock, setConfirmTimeout, write, writeOps, stage, unstage, clearStaged, applyStaged, confirm, rollback, refresh, onApplyResult],
  );

  return <GatewayTxContext.Provider value={value}>{children}</GatewayTxContext.Provider>;
}

export function useGatewayTx(): GatewayTxContextValue {
  const ctx = useContext(GatewayTxContext);
  if (!ctx) throw new Error("useGatewayTx must be used inside GatewayTxProvider");
  return ctx;
}
