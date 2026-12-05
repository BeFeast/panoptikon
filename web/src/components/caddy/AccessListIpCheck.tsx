"use client";

import { useState } from "react";
import Link from "next/link";
import { Check, KeyRound, Search, X } from "lucide-react";
import { Button } from "@/components/ui/button";
import { cn } from "@/lib/utils";
import { checkAccessListIp, type AclCheck, type AclVerdict } from "@/lib/ingress";

const TONE: Record<AclVerdict, string> = {
  allow: "border-status-online/40 bg-status-online/10",
  deny: "border-status-offline/40 bg-status-offline/10",
  auth: "border-status-warning/40 bg-status-warning/10",
};

const LABEL: Record<AclVerdict, string> = {
  allow: "allowed",
  deny: "gets 403",
  auth: "password prompt",
};

function VerdictIcon({ v }: { v: AclVerdict }) {
  const cls = "mt-0.5 h-4 w-4 shrink-0";
  if (v === "allow") return <Check aria-hidden className={cn(cls, "text-status-online")} />;
  if (v === "deny") return <X aria-hidden className={cn(cls, "text-status-offline")} />;
  return <KeyRound aria-hidden className={cn(cls, "text-status-warning")} />;
}

/** "Check an address": which lists let an IP through, refuse it or ask for a password, and the hosts behind each. */
export function AccessListIpCheck() {
  const [ip, setIp] = useState("");
  const [result, setResult] = useState<AclCheck | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  async function run(e?: React.FormEvent) {
    e?.preventDefault();
    if (!ip.trim()) return;
    setBusy(true);
    try {
      setResult(await checkAccessListIp(ip));
      setError(null);
    } catch (err) {
      setResult(null);
      setError(err instanceof Error ? err.message : "Check failed");
    } finally {
      setBusy(false);
    }
  }

  return (
    <section className="mesh-card rounded-lg" data-testid="acl-ip-check">
      <h2 className="border-b border-mesh-border px-4 py-3 text-sm font-semibold text-mesh-text">Check an address</h2>
      <div className="space-y-3 p-4">
        <form onSubmit={run} className="flex gap-2">
          <label className="relative block flex-1">
            <Search aria-hidden className="absolute left-3 top-1/2 h-4 w-4 -translate-y-1/2 text-mesh-text-mute" />
            <input
              value={ip}
              onChange={(e) => setIp(e.target.value)}
              placeholder="Client IP, e.g. 192.0.2.10"
              aria-label="IP address to check"
              data-testid="acl-ip-input"
              inputMode="decimal"
              className="h-9 w-full rounded-md border border-mesh-border-strong bg-mesh-bg pl-9 pr-3 font-mono text-sm text-mesh-text placeholder:font-sans placeholder:text-mesh-text-mute focus:border-mesh-accent focus:outline-none"
            />
          </label>
          <Button type="submit" variant="outline" disabled={busy || !ip.trim()} data-testid="acl-ip-submit">
            Check
          </Button>
        </form>
        {error && (
          <p role="alert" className="text-sm text-status-offline" data-testid="acl-ip-error">
            {error}
          </p>
        )}
        {result && (
          <div className="space-y-2" data-testid="acl-ip-result">
            {result.lists.length === 0 ? (
              <p className="text-sm text-mesh-text-mute">No access lists: every host is open to {result.ip}.</p>
            ) : (
              result.lists.map((l) => (
                <div
                  key={l.id}
                  data-testid="acl-ip-verdict"
                  data-list={l.name}
                  data-verdict={l.verdict}
                  className={cn("rounded-md border px-3 py-2", TONE[l.verdict])}
                >
                  <div className="flex items-start gap-2 text-sm text-mesh-text">
                    <VerdictIcon v={l.verdict} />
                    <span>
                      <b className="font-mono">{result.ip}</b> {LABEL[l.verdict]} by <b>{l.name}</b>
                      <span className="block text-[13px] text-mesh-text-dim">{l.reason}</span>
                    </span>
                  </div>
                  <div className="mt-1.5 flex flex-wrap gap-1.5 pl-6">
                    {l.hosts.length === 0 ? (
                      <span className="text-[12px] text-mesh-text-mute">no hosts use this list</span>
                    ) : (
                      l.hosts.map((h) => (
                        <Link
                          key={h.id}
                          href={`/caddy/host/?id=${encodeURIComponent(h.id)}`}
                          data-testid="acl-ip-host"
                          className={cn(
                            "rounded border border-mesh-border-strong px-2 py-0.5 font-mono text-[12px] text-mesh-text hover:border-mesh-accent",
                            !h.enabled && "opacity-60",
                          )}
                          title={h.enabled ? undefined : "disabled host"}
                        >
                          {h.domain}
                        </Link>
                      ))
                    )}
                  </div>
                </div>
              ))
            )}
            <p className="text-[12px] text-mesh-text-mute" data-testid="acl-open-hosts">
              {result.open_hosts} hosts have no access list and are open to every client.
            </p>
          </div>
        )}
        {!result && !error && (
          <p className="text-[13px] text-mesh-text-mute">
            Enter a client address to see which lists allow or refuse it and which hosts that affects. Matching uses the
            TCP peer address, as Caddy does.
          </p>
        )}
      </div>
    </section>
  );
}
