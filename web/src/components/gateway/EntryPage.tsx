"use client";

/** Detail page frame of a Gateway entry: header, Overview / Edit / History tabs, Delete. */

import { useEffect, useState, type ReactNode } from "react";
import Link from "next/link";
import { useRouter } from "next/navigation";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import { useChange } from "@/components/changes";
import type { GatewayEdit } from "@/lib/gateway/changes";
import { GatewayHeader, useCanWrite } from "@/components/gateway-ops/GatewayUi";
import { useGatewayAction } from "./GatewayChangeForm";
import { ErrorNote, QueryTabs, useGenerationInfo, useTab } from "./GatewayUi";

const TABS = ["overview", "edit", "history"] as const;
export type EntryTab = (typeof TABS)[number];

export function EntryPage({
  back,
  title,
  subtitle,
  loading,
  error,
  missing,
  deleteEdit,
  deleteLabel = "Delete…",
  cloneHref,
  overview,
  edit,
  history,
}: {
  back: { href: string; label: string };
  title: string;
  subtitle?: ReactNode;
  loading: boolean;
  /** The snapshot the page reads from failed: no actions, the error instead. */
  error?: unknown;
  missing: boolean;
  /** The change that removes this entry. */
  deleteEdit: GatewayEdit | null;
  deleteLabel?: string;
  cloneHref?: string;
  overview: ReactNode;
  edit: ReactNode;
  history: ReactNode;
}) {
  const router = useRouter();
  const tab = useTab(TABS);
  const { outcome, pending } = useChange();
  const access = useCanWrite("apply_desired_state");
  const { status } = useGenerationInfo();
  const [deleting, setDeleting] = useState<string | null>(null);
  const del = useGatewayAction(setDeleting);

  // Back to the list once the deletion is confirmed.
  useEffect(() => {
    if (deleting && outcome?.id === deleting && outcome.status === "confirmed") router.push(back.href);
  }, [deleting, outcome, back.href, router]);

  if (loading) {
    return (
      <div className="space-y-4">
        <Skeleton className="h-16 w-full" />
        <Skeleton className="h-64 w-full" />
      </div>
    );
  }
  if (error) {
    return (
      <div className="space-y-4">
        <GatewayHeader back={back} title={title} mono status={status} />
        <ErrorNote error={error} />
      </div>
    );
  }
  if (missing) {
    return (
      <div className="space-y-4">
        <GatewayHeader back={back} title={title} mono status={status} />
        <div data-testid="entry-missing" className="mesh-card rounded-lg p-6 text-sm text-mesh-text-dim">
          Not in the confirmed Gateway state: it was removed or changed. Reload, or go{" "}
          <Link href={back.href} className="text-mesh-accent hover:underline">
            back to {back.label}
          </Link>
        </div>
      </div>
    );
  }

  const locked = !access.allowed || !!pending;
  return (
    <div className="space-y-4">
      <GatewayHeader
        back={back}
        title={title}
        mono
        status={status}
        sub={subtitle}
        actions={
          <>
            {cloneHref && (
              <Button variant="outline" asChild>
                <Link href={cloneHref}>Clone</Link>
              </Button>
            )}
            <Button
              variant="outline"
              className="border-status-offline/60 text-status-offline hover:bg-status-offline/10"
              disabled={locked || !deleteEdit || del.running}
              title={access.reason ?? (pending ? "Another change is pending." : undefined)}
              onClick={() => deleteEdit && void del.run(deleteEdit)}
            >
              {deleteLabel}
            </Button>
          </>
        }
      />
      {del.error && (
        <p role="alert" className="text-sm text-status-offline">
          {del.error}
        </p>
      )}
      <QueryTabs
        label="Entry"
        active={tab}
        tabs={[
          { id: "overview", label: "Overview" },
          { id: "edit", label: "Edit" },
          { id: "history", label: "History" },
        ]}
      />
      {tab === "overview" && overview}
      {tab === "edit" && edit}
      {tab === "history" && history}
      {del.dialog}
    </div>
  );
}
