"use client";

import { AccessListsPanel } from "@/components/caddy/AccessListsPanel";
import { AccessListIpCheck } from "@/components/caddy/AccessListIpCheck";

/** IP rules shared by several hosts (Caddy: remote_ip match, everyone else gets 403). */
export default function IngressAccessListsPage() {
  return (
    <div className="space-y-4">
      <div>
        <div className="font-mono text-[11px] font-semibold uppercase tracking-[0.2em] text-mesh-text-mute">Ingress</div>
        <h1 className="t-h1 mt-1 text-mesh-text">Access lists</h1>
        <p className="mt-1 text-sm text-mesh-text-dim">
          IP rules shared by several hosts. In Caddy: remote_ip match, everyone else gets 403.
        </p>
      </div>
      <div className="grid items-start gap-4 xl:grid-cols-[minmax(0,1.6fr)_minmax(0,1fr)]">
        <AccessListsPanel />
        <AccessListIpCheck />
      </div>
    </div>
  );
}
