"use client";

import { AccessListsPanel } from "@/components/caddy/AccessListsPanel";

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
      <AccessListsPanel />
    </div>
  );
}
