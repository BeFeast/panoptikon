"use client";

import { useEffect, useState } from "react";
import { Loader2, Download } from "lucide-react";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Button } from "@/components/ui/button";
import { Badge } from "@/components/ui/badge";
import { Skeleton } from "@/components/ui/skeleton";
import { toast } from "sonner";
import { importCaddyHostsFromNpm } from "@/lib/api";
import type { CaddyNpmImportReport } from "@/lib/types";

const STATUS_TONE: Record<string, string> = {
  mapped: "border-[#4ade80]/30 text-[#4ade80]",
  "caddy-default": "border-mesh-primary/40 text-mesh-primary",
  dropped: "border-mesh-border-strong text-mesh-text-mute",
  review: "border-[#fbbf24]/40 text-[#fbbf24]",
  blocker: "border-[#fb7185]/40 text-[#fb7185]",
};

/**
 * Import from NPM: always a dry run first (counts, coverage of every NPM
 * feature, review list, collisions), then an explicit confirm. Imported hosts
 * arrive disabled; nothing is pushed to Caddy and NPM is only read.
 */
export function NpmImportDialog({
  open,
  onOpenChange,
  onImported,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  onImported: () => void;
}) {
  const [report, setReport] = useState<CaddyNpmImportReport | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [importing, setImporting] = useState(false);

  useEffect(() => {
    if (!open) return;
    setReport(null);
    setError(null);
    importCaddyHostsFromNpm(true)
      .then(setReport)
      .catch((e) => {
        const msg = e instanceof Error ? e.message : String(e);
        setError(msg.includes("503") ? "NPM is not configured" : msg);
      });
  }, [open]);

  const n = report ? report.created + report.updated : 0;

  async function confirm() {
    setImporting(true);
    try {
      const r = await importCaddyHostsFromNpm(false);
      toast.success(`Imported ${r.created + r.updated} hosts from NPM`);
      onOpenChange(false);
      onImported();
    } catch (e) {
      toast.error(e instanceof Error ? e.message : "Import failed");
    } finally {
      setImporting(false);
    }
  }

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-3xl" data-testid="npm-import-dialog">
        <DialogHeader>
          <DialogTitle className="text-white">Import from Nginx Proxy Manager</DialogTitle>
          <DialogDescription>
            Dry run first. Imported hosts arrive disabled and flagged for review;
            Caddy is not touched and NPM is only read.
          </DialogDescription>
        </DialogHeader>

        {error && <p className="text-sm text-[#fb7185]">{error}</p>}

        <div className="space-y-4">
          <div className="grid grid-cols-3 gap-3" data-testid="npm-import-counts">
            {!report && !error
              ? Array.from({ length: 3 }).map((_, i) => (
                  <Skeleton
                    key={i}
                    data-testid={i === 0 ? "npm-import-skeleton" : undefined}
                    className="h-14 bg-mesh-surface-1"
                  />
                ))
              : report && (
                  <>
                    <Stat label="new" value={report.created} />
                    <Stat label="updated" value={report.updated} />
                    <Stat label="skipped" value={report.skipped.length} />
                  </>
                )}
          </div>

          {report && (
            <>
              <p className="text-xs text-mesh-text-mute">
                NPM: {report.npm_proxy_hosts} proxy hosts, {report.npm_redirection_hosts} redirection
                hosts, {report.npm_access_lists} access lists, {report.npm_streams} streams,{" "}
                {report.npm_dead_hosts} 404 hosts.
                {report.recreated.length > 0 &&
                  ` ${report.recreated.length} previously deleted hosts will be recreated.`}
              </p>

              {report.blockers.length > 0 && (
                <div className="rounded-md border border-[#fb7185]/30 bg-[#fb7185]/10 px-3 py-2 text-xs text-[#fb7185]" data-testid="npm-import-blockers">
                  {report.blockers.map((b) => (
                    <p key={b}>{b}</p>
                  ))}
                </div>
              )}

              <details open>
                <summary className="cursor-pointer text-xs font-medium text-mesh-text">
                  Feature coverage
                </summary>
                <table className="mt-2 w-full text-xs" data-testid="npm-import-coverage">
                  <tbody>
                    {report.coverage
                      .filter((c) => c.hosts > 0)
                      .map((c) => (
                        <tr key={c.feature} className="border-b border-mesh-border/40">
                          <td className="py-1 pr-2 text-mesh-text">{c.feature}</td>
                          <td className="py-1 pr-2 text-mesh-text-dim">{c.caddy}</td>
                          <td className="py-1 pr-2 text-right tabular-nums text-mesh-text">{c.hosts}</td>
                          <td className="py-1">
                            <Badge variant="outline" className={STATUS_TONE[c.status] ?? ""}>
                              {c.status}
                            </Badge>
                          </td>
                        </tr>
                      ))}
                  </tbody>
                </table>
              </details>

              {report.needs_review.length > 0 && (
                <details>
                  <summary className="cursor-pointer text-xs font-medium text-mesh-text">
                    Needs review ({report.needs_review.length})
                  </summary>
                  <ul className="mt-2 space-y-1 text-xs" data-testid="npm-import-review">
                    {report.needs_review.map((r) => (
                      <li key={`${r.npm_kind}-${r.npm_id}`}>
                        <span className="font-mono text-mesh-text">{r.domain}</span>{" "}
                        <span className="text-mesh-text-mute">{r.reasons.join("; ")}</span>
                      </li>
                    ))}
                  </ul>
                </details>
              )}

              {report.skipped.length > 0 && (
                <details>
                  <summary className="cursor-pointer text-xs font-medium text-mesh-text">
                    Skipped ({report.skipped.length})
                  </summary>
                  <ul className="mt-2 space-y-1 text-xs" data-testid="npm-import-skipped">
                    {report.skipped.map((s) => (
                      <li key={`${s.npm_kind}-${s.npm_id}`}>
                        <span className="font-mono text-mesh-text">{s.domain}</span>{" "}
                        <span className="text-mesh-text-mute">
                          {s.reason}
                          {s.existing_forward ? ` → ${s.existing_forward}` : ""}
                        </span>
                      </li>
                    ))}
                  </ul>
                </details>
              )}
            </>
          )}
        </div>

        <div className="flex justify-end gap-2 pt-2">
          <Button variant="outline" onClick={() => onOpenChange(false)}>
            Cancel
          </Button>
          <Button onClick={confirm} disabled={!report || importing || n === 0}>
            {importing ? (
              <Loader2 className="mr-1.5 h-3.5 w-3.5 animate-spin" />
            ) : (
              <Download className="mr-1.5 h-3.5 w-3.5" />
            )}
            {`Import ${n} hosts`}
          </Button>
        </div>
      </DialogContent>
    </Dialog>
  );
}

function Stat({ label, value }: { label: string; value: number }) {
  return (
    <div className="mesh-card-2 rounded-md px-3 py-2">
      <div className="t-data text-lg text-white tabular-nums">{value}</div>
      <div className="t-micro text-mesh-text-mute">{label}</div>
    </div>
  );
}
