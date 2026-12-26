"use client";

import { useEffect, useState } from "react";
import { fetchDeviceTraffic } from "@/lib/api";
import type { DeviceTrafficPoint } from "@/lib/types";

export type TimeRange = "1h" | "24h" | "7d" | "30d";

/** Measured traffic of one device; `data` is null until the first answer. */
export function useDeviceTraffic(deviceId: string, range: TimeRange) {
  const [data, setData] = useState<DeviceTrafficPoint[] | null>(null);
  const [failed, setFailed] = useState(false);

  useEffect(() => {
    let cancelled = false;
    // Never show the points of one device or range under the name of another.
    setData(null);
    setFailed(false);
    const load = async () => {
      try {
        const points = await fetchDeviceTraffic(deviceId, range);
        if (cancelled) return;
        setData(points);
        setFailed(false);
      } catch {
        // Points that are already shown stay.
        if (!cancelled) setFailed(true);
      }
    };
    load();
    // Refresh every 30s for short ranges, less for longer
    const intervalMs = range === "1h" ? 30_000 : 60_000;
    const interval = setInterval(load, intervalMs);
    return () => {
      cancelled = true;
      clearInterval(interval);
    };
  }, [deviceId, range]);

  return { data, failed };
}
