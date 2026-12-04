"use client";

import { createContext, useCallback, useContext, useEffect, useRef, useState, type ReactNode } from "react";
import useSWR, { useSWRConfig } from "swr";
import { ApiError, type ApiErrorBody } from "@/lib/api";
import { changePath, gatewayKey, gatewayRequest, gwFetcher, gwPaths, observeGatewayPending } from "@/lib/gateway/api";
import { applyOps, type StagedOp } from "@/lib/gateway/staging";
import type { DesiredState, GatewayAccess, GatewayChange, GatewayChangeList, GatewayDryRun } from "@/lib/gateway/types";
import { useModuleConfiguration } from "@/modules/useModuleConfiguration";

const trackingKey = "panoptikon.gateway.change";

function newRequestKey() {
  return Array.from(crypto.getRandomValues(new Uint8Array(16)), (byte) =>
    byte.toString(16).padStart(2, "0"),
  ).join("");
}

interface Review {
  preview: GatewayDryRun;
  etag: string;
  key: string;
  body: string;
}

interface Status {
  change: GatewayChange;
  pending: string | null;
  sampledAt: number;
}

interface GatewayTxContextValue {
  canWrite: boolean;
  editLock: string | null;
  confirmTimeout: number;
  setConfirmTimeout: (seconds: number) => void;
  staged: StagedOp[];
  stage: (op: Omit<StagedOp, "id">) => void;
  unstage: (id: string) => void;
  clearStaged: () => void;
  reviewOpen: boolean;
  review: Review | null;
  reviewChanges: () => Promise<void>;
  closeReview: () => void;
  applyStaged: () => Promise<void>;
  reviewError: ApiErrorBody | null;
  writeLock: string | null;
  busy: "review" | "apply" | "confirm" | "rollback" | null;
  status: Status | null;
  trackedId: string | null;
  statusError: ApiErrorBody | null;
  decisionError: ApiErrorBody | null;
  decide: (decision: "confirm" | "rollback") => Promise<void>;
  dismissOutcome: () => void;
}

const GatewayTxContext = createContext<GatewayTxContextValue | null>(null);

export function describeError(error: unknown): ApiErrorBody {
  return error instanceof ApiError ? error.body : {
    code: "request_failed",
    message: error instanceof Error ? error.message : String(error),
    details: [],
  };
}

export function isActiveChange(change: GatewayChange) {
  return change.status === "validating" || change.status === "applying" || change.status === "pending";
}

export function GatewayTxProvider({ children }: { children: ReactNode }) {
  const { data: configuration } = useModuleConfiguration();
  const { mutate } = useSWRConfig();
  const canTrack = configuration?.capabilities.includes("gateway:changes");
  const supportsWrites = configuration?.capabilities.includes("gateway:write");
  const { data: access, error: accessError } = useSWR(
    supportsWrites ? gatewayKey(gwPaths.access) : null,
    () => gwFetcher<GatewayAccess>(gwPaths.access),
  );

  const [status, setStatus] = useState<Status | null>(null);
  const [trackedId, setTrackedId] = useState<string | null>(null);
  const [checked, setChecked] = useState(false);
  const [statusError, setStatusError] = useState<ApiErrorBody | null>(null);
  const [decisionError, setDecisionError] = useState<ApiErrorBody | null>(null);
  const [confirmTimeout, setConfirmTimeout] = useState(300);
  const [staged, setStaged] = useState<StagedOp[]>([]);
  const [reviewOpen, setReviewOpen] = useState(false);
  const [review, setReview] = useState<Review | null>(null);
  const [reviewError, setReviewError] = useState<ApiErrorBody | null>(null);
  const [busy, setBusy] = useState<GatewayTxContextValue["busy"]>(null);
  const decisionKeys = useRef(new Map<string, string>());

  const track = useCallback((id: string | null) => {
    setTrackedId(id);
    try {
      if (id) sessionStorage.setItem(trackingKey, id);
      else sessionStorage.removeItem(trackingKey);
    } catch {
      // Polling can still recover a pending change without browser storage.
    }
  }, []);

  useEffect(() => {
    try {
      const saved = sessionStorage.getItem(trackingKey);
      if (saved) setTrackedId((id) => id ?? saved);
    } catch {
      // Browser storage may be disabled.
    }
    return observeGatewayPending((id) => track(id));
  }, [track]);

  const revalidateResources = useCallback(() => {
    void mutate((key) => typeof key === "string" && key.startsWith(gatewayKey("/"))
      && key !== gatewayKey(gwPaths.access));
  }, [mutate]);

  useEffect(() => {
    if (!canTrack && !trackedId) return;
    let active = true;
    let timer: ReturnType<typeof setTimeout>;
    const controller = new AbortController();
    async function poll() {
      try {
        if (trackedId) {
          const response = await gatewayRequest<GatewayChange>(changePath(trackedId), { signal: controller.signal });
          if (!active) return;
          const { data: change, pending } = response;
          if (pending && pending !== change.id) {
            track(pending);
            return;
          }
          setStatus({ change, pending, sampledAt: performance.now() });
          if (!isActiveChange(change)) {
            decisionKeys.current.clear();
            track(null);
          }
        } else {
          const { data, pending } = await gatewayRequest<GatewayChangeList>(`${gwPaths.changes}?limit=1`, { signal: controller.signal });
          if (!active) return;
          const latest = data.changes[0];
          if (pending) {
            track(pending);
            return;
          }
          // A receipt may exist before the Gateway has armed rollback.
          if (latest && isActiveChange(latest)) {
            track(latest.id);
            return;
          }
        }
        setChecked(true);
        setStatusError(null);
      } catch (error) {
        if (!active) return;
        if (trackedId && error instanceof ApiError && error.status === 404 && error.body.source === "gateway") {
          // A local recovery receipt only exists while the engine is pending.
          track(null);
          setStatus(null);
          revalidateResources();
        } else {
          setStatusError(describeError(error));
        }
      } finally {
        if (active) timer = setTimeout(poll, trackedId ? 1_000 : 8_000);
      }
    }
    void poll();
    return () => {
      active = false;
      controller.abort();
      clearTimeout(timer);
    };
  }, [canTrack, trackedId, track, revalidateResources]);

  const changeId = status?.change.id;
  const changeStatus = status?.change.status;
  useEffect(() => {
    if (changeId && changeStatus) revalidateResources();
  }, [changeId, changeStatus, revalidateResources]);

  const canWrite = !!supportsWrites && access?.can_write === true;
  const writeLock = trackedId ? "Decide the current Gateway change first."
    : !supportsWrites ? "Gateway writes are unavailable."
    : accessError ? "Could not verify Gateway permissions."
    : !access ? "Checking Gateway permissions…"
    : !canWrite ? "Your role has read access."
    : statusError ? "Could not verify Gateway change status."
    : !checked ? "Checking Gateway change status…" : null;
  const editLock = writeLock ?? (busy || reviewOpen ? "A change review is open." : null);

  function stage(op: Omit<StagedOp, "id">) {
    if (!editLock) setStaged((draft) => [...draft, { ...op, id: newRequestKey() }]);
  }

  async function reviewChanges() {
    if (editLock || !staged.length) return;
    setReviewOpen(true);
    setReview(null);
    setReviewError(null);
    setBusy("review");
    try {
      const { data, headers, pending } = await gatewayRequest<DesiredState>(gwPaths.desiredState);
      const etag = headers.get("etag");
      if (pending) throw new Error("Decide the current Gateway change first.");
      if (!etag) throw new Error("The Gateway did not return a desired state ETag.");
      const state = applyOps(data, staged);
      const { data: preview } = await gatewayRequest<GatewayDryRun>(gwPaths.dryRun, {
        method: "POST",
        body: JSON.stringify(state),
      });
      setReview({
        preview,
        etag,
        key: newRequestKey(),
        body: JSON.stringify({ operation: "apply_desired_state", state, confirm_timeout_seconds: confirmTimeout }),
      });
    } catch (error) {
      setReviewError(describeError(error));
    } finally {
      setBusy(null);
    }
  }

  async function applyStaged() {
    if (writeLock || busy || !review?.preview.valid || review.preview.protected_fields.length) return;
    setBusy("apply");
    setReviewError(null);
    try {
      const { data: change, pending } = await gatewayRequest<GatewayChange>(gwPaths.changes, {
        method: "POST",
        headers: { "If-Match": review.etag, "Idempotency-Key": review.key },
        body: review.body,
      });
      setStatus({ change, pending, sampledAt: performance.now() });
      setDecisionError(null);
      track(pending ?? (isActiveChange(change) ? change.id : null));
      setStaged([]);
      setReviewOpen(false);
      setReview(null);
    } catch (error) {
      setReviewError(describeError(error));
      // Keep the reviewed payload and key together for ambiguous failures.
      if (error instanceof ApiError && error.status >= 400 && error.status < 500 && !error.body.retryable) {
        setReview(null);
      }
    } finally {
      setBusy(null);
    }
  }

  async function decide(decision: "confirm" | "rollback") {
    if (!status || !canWrite || busy || status.change.id !== trackedId
      || status.pending !== trackedId || status.change.decision_scope !== "remote") return;
    const { id, deadline, server_time, status: phase } = status.change;
    if (decision === "confirm" && (phase !== "pending" || deadline === null
      || (performance.now() - status.sampledAt) / 1000 >= deadline - server_time)) return;

    setBusy(decision);
    setDecisionError(null);
    const action = `${id}/${decision}`;
    const key = decisionKeys.current.get(action) ?? newRequestKey();
    decisionKeys.current.set(action, key);
    try {
      const { data: change, pending } = await gatewayRequest<GatewayChange>(`${changePath(id)}/${decision}`, {
        method: "POST",
        headers: { "Idempotency-Key": key },
      });
      // Keep polling after 202 rollback until restoration has finished.
      if (!isActiveChange(change)) {
        setStatus({ change, pending, sampledAt: performance.now() });
        track(pending ?? null);
      }
    } catch (error) {
      setDecisionError(describeError(error));
    } finally {
      setBusy(null);
    }
  }

  return (
    <GatewayTxContext.Provider value={{
      canWrite, editLock, confirmTimeout, setConfirmTimeout, staged, stage,
      unstage: (id) => setStaged((draft) => draft.filter((op) => op.id !== id)),
      clearStaged: () => setStaged([]),
      reviewOpen, review, reviewChanges,
      closeReview: () => {
        if (busy) return;
        setReviewOpen(false);
        setReview(null);
        setReviewError(null);
      },
      applyStaged, reviewError, writeLock, busy, status, trackedId, statusError, decisionError, decide,
      dismissOutcome: () => setStatus(null),
    }}>
      {children}
    </GatewayTxContext.Provider>
  );
}

export function useGatewayTx() {
  const value = useContext(GatewayTxContext);
  if (!value) throw new Error("GatewayTxProvider is required.");
  return value;
}
