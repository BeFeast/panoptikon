"use client";

import { Suspense } from "react";
import { useSearchParams } from "next/navigation";
import { Skeleton } from "@/components/ui/skeleton";
import { PageTransition } from "@/components/PageTransition";
import { GatewayHeader } from "@/components/gateway-ops/GatewayUi";
import { useGenerationInfo } from "@/components/gateway/GatewayUi";
import { ForwardForm, OutboundForm } from "@/components/gateway/ForwardForm";

export default function AddForwardPage() {
  return (
    <Suspense fallback={<Skeleton className="h-64 w-full" />}>
      <AddForward />
    </Suspense>
  );
}

function AddForward() {
  const gw = useGenerationInfo();
  const params = useSearchParams();
  const outbound = params.get("type") === "outbound";
  return (
    <PageTransition>
      <div className="space-y-4" data-testid="gateway-port-forward-new">
        <GatewayHeader
          status={gw.status}
          back={{ href: `/gateway/port-forwards/${outbound ? "?tab=outbound" : ""}`, label: "Port forwards" }}
          title={outbound ? "Add static-port mapping" : "Add port forward"}
          sub={outbound ? "Outgoing traffic of one LAN source keeps its port. Nothing changes until Apply." : "WAN port and target. Nothing changes until Apply."}
        />
        {outbound ? (
          <OutboundForm />
        ) : (
          <ForwardForm
            original={null}
            prefill={{ target: params.get("target") ?? "", target_port: params.get("target_port") ?? "", description: params.get("description") ?? "" }}
          />
        )}
      </div>
    </PageTransition>
  );
}
