"use client";

import { Suspense } from "react";
import { useSearchParams } from "next/navigation";
import { Skeleton } from "@/components/ui/skeleton";
import { PageTransition } from "@/components/PageTransition";
import { GatewayHeader } from "@/components/gateway-ops/GatewayUi";
import { useGenerationInfo } from "@/components/gateway/GatewayUi";
import { DNS_KIND_LABEL, DnsRecordForm, type DnsKind } from "@/components/gateway/DnsRecordForm";

export default function AddDnsRecordPage() {
  return (
    <Suspense fallback={<Skeleton className="h-64 w-full" />}>
      <AddDnsRecord />
    </Suspense>
  );
}

function AddDnsRecord() {
  const gw = useGenerationInfo();
  const params = useSearchParams();
  const k = params.get("kind") as DnsKind | null;
  const prefill = {
    address: params.get("address") ?? "",
    aliases: params.get("aliases") ?? "",
    description: params.get("description") ?? "",
  };
  const kind: DnsKind = k && k in DNS_KIND_LABEL ? k : "host";
  return (
    <PageTransition>
      <div className="space-y-4" data-testid="gateway-dns-new">
        <GatewayHeader
          status={gw.status}
          back={{ href: "/gateway/dns/", label: "DNS" }}
          title="Add DNS record"
          sub="Host override, split-horizon zone or domain override. Checked by a dry run on the Gateway before anything is applied."
        />
        <DnsRecordForm original={null} initialKind={kind} prefill={prefill} />
      </div>
    </PageTransition>
  );
}
