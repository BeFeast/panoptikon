"use client";

import { Suspense } from "react";
import { useSearchParams } from "next/navigation";
import { Skeleton } from "@/components/ui/skeleton";
import { PageTransition } from "@/components/PageTransition";
import { GatewayHeader } from "@/components/gateway-ops/GatewayUi";
import { useGenerationInfo } from "@/components/gateway/GatewayUi";
import { ReservationForm } from "@/components/gateway/ReservationForm";

export default function AddReservationPage() {
  return (
    <Suspense fallback={<Skeleton className="h-64 w-full" />}>
      <AddReservation />
    </Suspense>
  );
}

/** `?mac=&ip=&hostname=` prefill the form (Reserve on a lease). */
function AddReservation() {
  const gw = useGenerationInfo();
  const params = useSearchParams();
  const fromLease = params.has("mac");
  return (
    <PageTransition>
      <div className="space-y-4" data-testid="gateway-dhcp-new">
        <GatewayHeader
          status={gw.status}
          back={{ href: "/gateway/dhcp/", label: "DHCP" }}
          title="Add reservation"
          sub={fromLease ? "Pin the address of a leased client. Nothing changes until Apply." : "A fixed address for one MAC. Nothing changes until Apply."}
        />
        <ReservationForm
          original={null}
          prefill={{ mac: params.get("mac") ?? "", ip: params.get("ip") ?? "", hostname: params.get("hostname") ?? "", description: params.get("description") ?? "" }}
        />
      </div>
    </PageTransition>
  );
}
