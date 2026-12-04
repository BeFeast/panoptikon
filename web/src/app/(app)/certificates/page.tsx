"use client";

import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import Link from "next/link";
import { RefreshCw, ShieldAlert, ShieldCheck, Shield } from "lucide-react";
import { toast } from "sonner";
import { Card, CardContent } from "@/components/ui/card";
import { Badge } from "@/components/ui/badge";
import { Skeleton } from "@/components/ui/skeleton";
import { Button } from "@/components/ui/button";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@/components/ui/table";
import {
  Tooltip,
  TooltipContent,
  TooltipTrigger,
} from "@/components/ui/tooltip";
import { PageTransition } from "@/components/PageTransition";
import { HelpTooltip } from "@/components/HelpTooltip";
import { EmptyState } from "@/components/EmptyState";
import { ErrorState } from "@/components/ErrorState";
import { fetchCaddyCertificates, probeCaddyCertificates } from "@/lib/api";
import type { CaddyCertificate, CaddyCertificatesResponse } from "@/lib/types";
import { timeAgo } from "@/lib/format";

const STATUS_TONE: Record<CaddyCertificate["status"], string> = {
  ok: "border-[#4ade80]/30 bg-[#4ade80]/10 text-[#4ade80]",
  expiring: "border-[#fbbf24]/40 bg-[#fbbf24]/10 text-[#fbbf24]",
  expired: "border-[#fb7185]/40 bg-[#fb7185]/10 text-[#fb7185]",
  error: "border-[#fb7185]/40 bg-[#fb7185]/10 text-[#fb7185]",
};

function statusText(c: CaddyCertificate): string {
  switch (c.status) {
    case "ok":
      return "Valid";
    case "expiring":
      return `Expiring in ${c.days_remaining ?? 0}d`;
    case "expired":
      return "Expired";
    default:
      return "Error";
  }
}

function formatExpiry(c: CaddyCertificate): string {
  if (!c.not_after || c.days_remaining == null) return "—";
  const date = c.not_after.slice(0, 10);
  if (c.days_remaining < 0) return `${-c.days_remaining} days ago · ${date}`;
  return `in ${c.days_remaining} days · ${date}`;
}

function formatInterval(secs: number): string {
  if (secs === 0) return "manual only";
  if (secs % 3600 === 0) return `${secs / 3600}h`;
  if (secs % 60 === 0) return `${secs / 60}m`;
  return `${secs}s`;
}

/** Short issuer: the CN when present. */
function issuerName(issuer: string | null): string {
  if (!issuer) return "—";
  const cn = issuer.split(",").map((p) => p.trim()).find((p) => p.startsWith("CN="));
  return cn ? cn.slice(3) : issuer;
}

export default function CertificatesPage() {
  const [data, setData] = useState<CaddyCertificatesResponse | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [polling, setPolling] = useState(false);
  const pollRef = useRef<ReturnType<typeof setInterval> | null>(null);

  const load = useCallback(async () => {
    try {
      const d = await fetchCaddyCertificates();
      setData(d);
      setError(null);
      return d;
    } catch (e) {
      setError(e instanceof Error ? e.message : "Failed to load certificates");
      return null;
    }
  }, []);

  const startPolling = useCallback(() => {
    setPolling(true);
    if (pollRef.current) clearInterval(pollRef.current);
    pollRef.current = setInterval(async () => {
      const d = await load();
      if (d && !d.probe_running) {
        if (pollRef.current) clearInterval(pollRef.current);
        pollRef.current = null;
        setPolling(false);
      }
    }, 3000);
  }, [load]);

  useEffect(() => {
    load().then((d) => {
      if (d?.probe_running) startPolling();
    });
    return () => {
      if (pollRef.current) clearInterval(pollRef.current);
    };
  }, [load, startPolling]);

  async function probe() {
    try {
      await probeCaddyCertificates();
      toast.success("Probe started");
    } catch (e) {
      const msg = e instanceof Error ? e.message : "";
      if (msg.includes("409")) {
        toast.info("Probe already running");
      } else {
        toast.error(msg || "Failed to start probe");
        return;
      }
    }
    startPolling();
  }

  const running = polling || !!data?.probe_running;
  const counts = useMemo(() => {
    const c = { ok: 0, expiring: 0, expired: 0, error: 0 };
    data?.certificates.forEach((x) => (c[x.status] += 1));
    return c;
  }, [data]);

  return (
    <PageTransition>
      <div className="mx-auto max-w-6xl space-y-6 py-8">
        <div className="flex flex-wrap items-center justify-between gap-3">
          <div className="flex items-center gap-3">
            <h1 className="t-display text-white">SSL Certificates</h1>
            <HelpTooltip text="What each hostname is actually served with: a TLS handshake per name, on the Caddy host (via caddy) and where the name resolves today (via dns). Chain validity is recorded, not required." />
          </div>
          <Button size="sm" onClick={probe} disabled={running}>
            <RefreshCw className={`mr-1.5 h-3.5 w-3.5 ${running ? "animate-spin" : ""}`} />
            {running ? "Probing…" : "Probe now"}
          </Button>
        </div>

        {data && (
          <p className="text-xs text-mesh-text-mute" data-testid="cert-probe-status">
            Last probe: {data.last_probe_at ? timeAgo(data.last_probe_at) : "never"} · every{" "}
            {formatInterval(data.interval_secs)} · target {data.probe_host}:{data.probe_port} ·
            alert below {data.threshold_days} days
          </p>
        )}

        {data && data.certificates.length > 0 && (
          <div className="flex flex-wrap gap-2" data-testid="cert-counts">
            <Badge variant="outline" className={STATUS_TONE.ok}>{counts.ok} valid</Badge>
            <Badge variant="outline" className={STATUS_TONE.expiring}>{counts.expiring} expiring</Badge>
            <Badge variant="outline" className={STATUS_TONE.expired}>{counts.expired} expired</Badge>
            <Badge variant="outline" className={STATUS_TONE.error}>{counts.error} errors</Badge>
          </div>
        )}

        {error && !data ? (
          <ErrorState message={error} onRetry={load} />
        ) : (
          <Card>
            <CardContent className="p-0">
              <Table>
                <TableHeader>
                  <TableRow className="border-mesh-border-strong hover:bg-transparent">
                    <TableHead className="text-mesh-text-dim">Domain</TableHead>
                    <TableHead className="text-mesh-text-dim">Via</TableHead>
                    <TableHead className="text-mesh-text-dim">Issuer</TableHead>
                    <TableHead className="text-mesh-text-dim">Expires</TableHead>
                    <TableHead className="text-mesh-text-dim">Chain</TableHead>
                    <TableHead className="text-mesh-text-dim">Status</TableHead>
                    <TableHead className="text-mesh-text-dim">Probed</TableHead>
                  </TableRow>
                </TableHeader>
                <TableBody>
                  {!data ? (
                    Array.from({ length: 4 }).map((_, i) => (
                      <TableRow key={i} className="border-mesh-border-strong">
                        {Array.from({ length: 7 }).map((__, j) => (
                          <TableCell key={j}>
                            <Skeleton className="h-4 w-24 bg-mesh-surface-1" />
                          </TableCell>
                        ))}
                      </TableRow>
                    ))
                  ) : data.certificates.length === 0 ? (
                    <TableRow className="hover:bg-transparent">
                      <TableCell colSpan={7} className="py-12">
                        <EmptyState
                          icon={Shield}
                          title="No TLS hosts yet"
                          description="Certificates appear here for every TLS-enabled proxy host after the next probe."
                        />
                        <p className="mt-2 text-center text-xs">
                          <Link href="/caddy/" className="text-mesh-primary hover:underline">
                            Manage proxy hosts
                          </Link>
                        </p>
                      </TableCell>
                    </TableRow>
                  ) : (
                    data.certificates.map((c) => (
                      <TableRow
                        key={`${c.domain}-${c.via}`}
                        data-testid="cert-row"
                        className="border-mesh-border-strong hover:bg-mesh-surface-2/55"
                      >
                        <TableCell className="font-medium">
                          <a
                            href={`https://${c.domain}`}
                            target="_blank"
                            rel="noreferrer"
                            className="text-mesh-primary hover:underline"
                          >
                            {c.domain}
                          </a>
                        </TableCell>
                        <TableCell className="text-xs text-mesh-text-dim">
                          <span title={c.endpoint ?? undefined}>{c.via}</span>
                        </TableCell>
                        <TableCell className="text-xs text-mesh-text-dim">
                          <span title={c.issuer ?? undefined}>{issuerName(c.issuer)}</span>
                        </TableCell>
                        <TableCell className="text-xs text-mesh-text tabular-nums">
                          {formatExpiry(c)}
                        </TableCell>
                        <TableCell>
                          {c.chain_valid == null ? (
                            <span className="text-mesh-text-mute">—</span>
                          ) : c.chain_valid ? (
                            <ShieldCheck className="h-4 w-4 text-[#4ade80]" aria-label="Chain trusted" />
                          ) : (
                            <Tooltip>
                              <TooltipTrigger asChild>
                                <ShieldAlert className="h-4 w-4 text-[#fbbf24]" aria-label="Chain not trusted" />
                              </TooltipTrigger>
                              <TooltipContent>
                                Chain not trusted by the public root store (internal CA or self-signed)
                              </TooltipContent>
                            </Tooltip>
                          )}
                        </TableCell>
                        <TableCell>
                          <Badge
                            variant="outline"
                            className={STATUS_TONE[c.status]}
                            title={c.error ?? undefined}
                            data-testid="cert-status"
                          >
                            {statusText(c)}
                          </Badge>
                        </TableCell>
                        <TableCell className="text-xs text-mesh-text-mute">
                          {timeAgo(c.probed_at)}
                        </TableCell>
                      </TableRow>
                    ))
                  )}
                </TableBody>
              </Table>
            </CardContent>
          </Card>
        )}
      </div>
    </PageTransition>
  );
}
