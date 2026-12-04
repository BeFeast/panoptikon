"use client";

import { useEffect, useState } from "react";
import { CheckCircle2, ChevronDown, ChevronRight, Loader2, RotateCcw, ShieldAlert, X, XCircle } from "lucide-react";
import { cn } from "@/lib/utils";
import { useGatewayTx } from "./GatewayTxProvider";

export function formatCountdown(secs: number): string {
  const s = Math.max(0, Math.floor(secs));
  const m = Math.floor(s / 60);
  return `${String(m).padStart(2, "0")}:${String(s % 60).padStart(2, "0")}`;
}

export function DiffView({ text, testId }: { text: string; testId?: string }) {
  if (!text.trim()) {
    return <p className="t-small text-mesh-text-mute">No diff available.</p>;
  }
  return (
    <pre
      data-testid={testId}
      className="mono max-h-72 overflow-auto rounded-md border border-mesh-border bg-mesh-bg p-3 text-[11px] leading-relaxed"
    >
      {text.split("\n").map((line, i) => (
        <div
          key={i}
          className={cn(
            line.startsWith("+") && !line.startsWith("+++")
              ? "text-status-online"
              : line.startsWith("-") && !line.startsWith("---")
                ? "text-status-offline"
                : line.startsWith("@@")
                  ? "text-mesh-accent"
                  : "text-mesh-text-dim",
          )}
        >
          {line || " "}
        </div>
      ))}
    </pre>
  );
}

function useNow(active: boolean): number {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    if (!active) return;
    const id = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(id);
  }, [active]);
  return now;
}

/**
 * Global banner: the pending gateway transaction with its countdown,
 * Confirm / Roll back and the diff; then the outcome. Rendered above the
 * scrolling content of every app page, so it stays in view.
 */
export function GatewayTxBanner() {
  const { tracked, checkingPending, outcome, busy, clockOffset, canWrite, confirm, rollback, dismissOutcome } = useGatewayTx();
  const [open, setOpen] = useState(false);
  const [showRendered, setShowRendered] = useState(false);
  const now = useNow(tracked !== null);

  // A confirmed outcome fades after a while; a rollback stays until dismissed.
  useEffect(() => {
    if (outcome?.status !== "confirmed") return;
    const id = setTimeout(dismissOutcome, 15_000);
    return () => clearTimeout(id);
  }, [outcome, dismissOutcome]);

  if (checkingPending) {
    return (
      <div
        role="status"
        data-testid="gateway-tx-banner"
        data-state="checking"
        className="border-b border-status-warning/40 bg-mesh-surface-2 px-3 py-2 text-sm text-mesh-text md:px-6"
      >
        Checking the pending gateway change…
      </div>
    );
  }

  if (tracked) {
    const remaining = tracked.deadline - (now / 1000 + clockOffset);
    const expired = remaining <= 0;
    const local = tracked.source === "cli";
    return (
      <div
        role="status"
        aria-live="polite"
        data-testid="gateway-tx-banner"
        data-state={local ? "pending-local" : "pending"}
        className="relative z-20 border-b border-status-warning/40 bg-mesh-surface-2 px-3 py-2.5 md:px-6"
      >
        <div className="mx-auto flex w-full max-w-[1700px] flex-col gap-2">
          <div className="flex flex-col gap-2 md:flex-row md:items-center md:justify-between">
            <div className="flex min-w-0 items-start gap-2.5">
              <ShieldAlert className="mt-0.5 h-4 w-4 shrink-0 text-status-warning" />
              <div className="min-w-0">
                <p className="text-sm font-medium text-mesh-text">
                  {expired ? (
                    <>Confirm deadline passed — the gateway is rolling the change back…</>
                  ) : local ? (
                    <>
                      Change started on the gateway itself — decide there (
                      <span className="mono">panoptikon-gw confirm</span> or <span className="mono">rollback</span>) within{" "}
                      <span data-testid="gateway-tx-countdown" className="mono tabular text-status-warning">
                        {formatCountdown(remaining)}
                      </span>
                    </>
                  ) : (
                    <>
                      Change applied — confirm within{" "}
                      <span data-testid="gateway-tx-countdown" className="mono tabular text-status-warning">
                        {formatCountdown(remaining)}
                      </span>{" "}
                      or it will be rolled back
                    </>
                  )}
                </p>
                <p className="t-small truncate text-mesh-text-dim">
                  {tracked.label} · generation {tracked.generation}
                  {tracked.actor ? ` · by ${tracked.actor}` : tracked.by ? ` · by ${tracked.by}` : ""}
                </p>
              </div>
            </div>
            <div className="flex shrink-0 items-center gap-2">
              <button
                type="button"
                className="btn btn-ghost btn-sm"
                aria-expanded={open}
                onClick={() => setOpen((v) => !v)}
              >
                {open ? <ChevronDown className="h-3 w-3" /> : <ChevronRight className="h-3 w-3" />}
                {open ? "Hide diff" : "Show diff"}
              </button>
              {!local && (
              <>
              <button
                type="button"
                className="btn btn-sm disabled:cursor-not-allowed disabled:opacity-50"
                disabled={busy !== null || !canWrite}
                onClick={() => void rollback()}
              >
                {busy === "rollback" ? <Loader2 className="h-3 w-3 animate-spin" /> : <RotateCcw className="h-3 w-3" />}
                Roll back
              </button>
              <button
                type="button"
                className="btn btn-primary btn-sm disabled:cursor-not-allowed disabled:opacity-50"
                disabled={busy !== null || expired || !canWrite}
                onClick={() => void confirm()}
              >
                {busy === "confirm" ? <Loader2 className="h-3 w-3 animate-spin" /> : <CheckCircle2 className="h-3 w-3" />}
                Confirm
              </button>
              </>
              )}
            </div>
          </div>
          {tracked.warnings.length > 0 && (
            <ul className="t-small list-disc pl-9 text-status-warning">
              {tracked.warnings.map((w) => (
                <li key={w}>{w}</li>
              ))}
            </ul>
          )}
          {open && (
            <div className="space-y-2 pl-6" data-testid="gateway-tx-diff">
              <DiffView text={tracked.state_diff} testId="gateway-tx-state-diff" />
              {tracked.files_changed.length > 0 && (
                <p className="t-small text-mesh-text-mute">Files: {tracked.files_changed.join(", ")}</p>
              )}
              {tracked.rendered_diff && (
                <>
                  <button type="button" className="btn btn-ghost btn-sm" onClick={() => setShowRendered((v) => !v)}>
                    {showRendered ? "Hide rendered config diff" : "Show rendered config diff"}
                  </button>
                  {showRendered && <DiffView text={tracked.rendered_diff} />}
                </>
              )}
            </div>
          )}
        </div>
      </div>
    );
  }

  if (outcome) {
    const ok = outcome.status === "confirmed";
    return (
      <div
        role="status"
        aria-live="polite"
        data-testid="gateway-tx-banner"
        data-state={outcome.status}
        className={cn(
          "relative z-20 border-b bg-mesh-surface-2 px-3 py-2.5 md:px-6",
          ok ? "border-status-online/40" : "border-status-offline/40",
        )}
      >
        <div className="mx-auto flex w-full max-w-[1700px] items-start justify-between gap-3">
          <div className="flex min-w-0 items-start gap-2.5">
            {ok ? (
              <CheckCircle2 className="mt-0.5 h-4 w-4 shrink-0 text-status-online" />
            ) : (
              <XCircle className="mt-0.5 h-4 w-4 shrink-0 text-status-offline" />
            )}
            <div className="min-w-0">
              <p className="text-sm font-medium text-mesh-text">
                {ok
                  ? `Change confirmed — generation ${outcome.generation} is now current`
                  : outcome.status === "failed"
                    ? "Change failed and was rolled back"
                    : outcome.status === "unknown"
                      ? "Change is no longer pending"
                      : "Change rolled back"}
              </p>
              <p className="t-small text-mesh-text-dim">
                {outcome.label}
                {outcome.reason ? ` · ${outcome.reason}` : ""}
              </p>
            </div>
          </div>
          <button type="button" className="btn btn-ghost btn-sm" aria-label="Dismiss" onClick={dismissOutcome}>
            <X className="h-3 w-3" />
          </button>
        </div>
      </div>
    );
  }

  return null;
}
