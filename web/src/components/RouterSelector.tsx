"use client";

import Link from "next/link";
import { moduleAvailability, modules } from "@/modules/registry";
import { useModuleConfiguration } from "@/modules/useModuleConfiguration";
import { Button } from "@/components/ui/button";

type ActiveRouter = "mikrotik" | "xiaomi" | "pfsense";

interface RouterSelectorProps {
  active: ActiveRouter;
}

const primaryActive =
  "border-mesh-accent/40 bg-mesh-accent/15 text-mesh-text hover:bg-mesh-accent/20";
const inactive =
  "border-mesh-border bg-mesh-surface-1 text-mesh-text-dim hover:bg-mesh-surface-2 hover:text-white";

export function RouterSelector({ active }: RouterSelectorProps) {
  const { data } = useModuleConfiguration();
  const routers = modules.filter((entry) =>
    ["mikrotik", "pfsense", "xiaomi"].includes(entry.id) &&
    moduleAvailability(entry, data) === "available",
  );

  return (
    <div className="flex min-w-0 flex-wrap gap-2">
      {routers.map((entry) => {
        const Icon = entry.icon;
        const selected = entry.id === active;
        return (
          <Button
            key={entry.id}
            variant={selected ? "default" : "outline"}
            size="sm"
            asChild
            className={selected ? primaryActive : inactive}
          >
            <Link href={entry.route} aria-current={selected ? "page" : undefined}>
              <Icon className="mr-1.5 h-3.5 w-3.5" />
              {entry.title}
            </Link>
          </Button>
        );
      })}
    </div>
  );
}
