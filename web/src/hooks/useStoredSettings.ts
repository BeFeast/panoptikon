"use client";

import { useEffect, useEffectEvent, useState } from "react";

export type StoredSettingsStatus = "loading" | "ready" | "error";

/**
 * Load the stored settings of a form once and hand them to `apply`.
 *
 * `status` turns "ready" in the same render in which the applied values appear,
 * so a form behind `StoredSettingsGate` never shows defaults as stored values
 * and a late answer never overwrites input.
 */
export function useStoredSettings<T>(
  load: () => Promise<T>,
  apply: (stored: T) => void,
): { status: StoredSettingsStatus; retry: () => void } {
  const [status, setStatus] = useState<StoredSettingsStatus>("loading");
  const [attempt, setAttempt] = useState(0);
  const onLoaded = useEffectEvent(apply);

  useEffect(() => {
    let cancelled = false;
    load()
      .then((stored) => {
        if (cancelled) return;
        onLoaded(stored);
        setStatus("ready");
      })
      .catch(() => {
        if (!cancelled) setStatus("error");
      });
    return () => {
      cancelled = true;
    };
  }, [load, attempt]);

  function retry() {
    setStatus("loading");
    setAttempt((n) => n + 1);
  }

  return { status, retry };
}
