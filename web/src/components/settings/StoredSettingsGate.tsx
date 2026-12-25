"use client";

import type { ReactNode } from "react";
import { ErrorState } from "@/components/ErrorState";
import { Skeleton } from "@/components/ui/skeleton";
import type { StoredSettingsStatus } from "@/hooks/useStoredSettings";

interface StoredSettingsGateProps {
  status: StoredSettingsStatus;
  onRetry: () => void;
  /** Number of field placeholders to show while loading. */
  rows?: number;
  children: ReactNode;
}

/** Renders a settings form only once its stored values are there. */
export function StoredSettingsGate({
  status,
  onRetry,
  rows = 3,
  children,
}: StoredSettingsGateProps) {
  if (status === "ready") return children;
  if (status === "error") {
    return (
      <div role="alert" data-testid="stored-settings-error">
        <ErrorState message="Could not load the stored settings." onRetry={onRetry} />
      </div>
    );
  }
  return (
    <div className="space-y-4" aria-busy="true" data-testid="stored-settings-loading">
      <span className="sr-only">Loading stored settings</span>
      {Array.from({ length: rows }, (_, i) => (
        <div key={i} className="space-y-1.5">
          <Skeleton className="h-4 w-32" />
          <Skeleton className="h-10 w-full" />
        </div>
      ))}
    </div>
  );
}
