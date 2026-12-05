"use client";

import type { ReactNode } from "react";
import { usePathname } from "next/navigation";
import { EmptyState } from "@/components/EmptyState";
import { Skeleton } from "@/components/ui/skeleton";
import { LAB_SETTINGS_ROUTE, moduleAvailability, moduleForPath } from "./registry";
import { useModuleConfiguration } from "./useModuleConfiguration";

export function ModuleRouteGuard({ children }: { children: ReactNode }) {
  const entry = moduleForPath(usePathname());
  const { data, error } = useModuleConfiguration();

  if (!entry || moduleAvailability(entry, data) === "available") return children;
  if (!data && !error) return <Skeleton className="h-40 w-full" />;
  if (!data) {
    return <EmptyState icon={entry.icon} title={entry.title} description="Could not load module configuration." />;
  }
  if (entry.status === "lab") {
    return (
      <EmptyState
        icon={entry.icon}
        title="Lab is disabled"
        description={`Enable Lab in Settings to access ${entry.title}.`}
        actionHref={LAB_SETTINGS_ROUTE}
        actionLabel="Open Lab settings"
      />
    );
  }
  return <EmptyState icon={entry.icon} title={entry.title} description="Gateway module unavailable." />;
}
