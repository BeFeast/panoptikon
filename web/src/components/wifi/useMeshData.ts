"use client";

import { useCallback, useEffect, useState } from "react";
import { fetchMeshLabels, fetchMeshManageState } from "@/lib/api";
import type { MeshManageState } from "@/lib/types";
import { useOptionalChange } from "@/components/changes";

const REFRESH_MS = 15_000;

/**
 * Mesh state (latest poll, guards, budget) plus the place labels. Refetches
 * every 15 s, and whenever the shared change workflow moves (a Fix window
 * opens, is confirmed or restored). Reading the state never logs in to a node.
 */
export function useMeshData() {
  const [state, setState] = useState<MeshManageState | null>(null);
  const [labels, setLabels] = useState<Record<string, string>>({});
  const [error, setError] = useState<string | null>(null);
  const revision = useOptionalChange()?.revision ?? 0;

  const refresh = useCallback(async () => {
    try {
      const [s, l] = await Promise.all([
        fetchMeshManageState(),
        fetchMeshLabels().catch(() => ({ labels: {} as Record<string, string> })),
      ]);
      setState(s);
      setLabels(l.labels);
      setError(null);
    } catch (e) {
      setError((e instanceof Error ? e.message : String(e)).replace(/^API error \d+: /, ""));
    }
  }, []);

  useEffect(() => {
    const first = setTimeout(refresh, 0);
    const id = setInterval(refresh, REFRESH_MS);
    return () => {
      clearTimeout(first);
      clearInterval(id);
    };
  }, [refresh, revision]);

  return { state, labels, setLabels, error, refresh };
}
