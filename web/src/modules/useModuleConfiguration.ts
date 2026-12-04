"use client";

import { useApiFetch } from "@/hooks/useApiFetch";
import { apiGet } from "@/lib/api";
import type { ModuleConfiguration } from "./registry";

const modulesPath = "/api/v1/modules";

async function fetchModuleConfiguration() {
  const configuration = await apiGet<ModuleConfiguration>(modulesPath);
  if (typeof configuration?.ui_lab_enabled !== "boolean" || !Array.isArray(configuration.capabilities)) {
    throw new Error("Invalid module configuration");
  }
  return configuration;
}

export function useModuleConfiguration() {
  return useApiFetch(modulesPath, fetchModuleConfiguration, {
    revalidateOnFocus: true,
  });
}
