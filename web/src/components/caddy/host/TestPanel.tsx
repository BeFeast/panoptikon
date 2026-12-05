"use client";

import { FlaskConical, ScrollText } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "@/components/ui/card";
import { Skeleton } from "@/components/ui/skeleton";
import { DiffView } from "@/components/caddy/DiffView";
import type { CaddyCertSummary, CaddyTestResult } from "@/lib/types";

type Mark = "ok" | "bad" | "warn";

const MARK: Record<Mark, { sym: string; cls: string }> = {
  ok: { sym: "✓", cls: "text-mesh-ok" },
  bad: { sym: "✕", cls: "text-mesh-bad" },
  warn: { sym: "!", cls: "text-mesh-warn" },
};

function certCheck(c: CaddyCertSummary): [Mark, string] {
  if (c.error) return ["warn", c.error];
  if (!c.covers_name) return ["warn", "certificate does not cover the name"];
  const issuer = (c.issuer ?? "").split(",").map((p) => p.trim()).find((p) => p.startsWith("CN="))?.slice(3) ?? c.issuer ?? "";
  return [c.chain_valid === false ? "warn" : "ok", `${issuer ? `${issuer} · ` : ""}${c.days_remaining ?? "?"} days left${c.chain_valid === false ? " · untrusted chain" : ""}`];
}

/** Turn a test result into the checklist rows of the "Test before save" card. */
export function testChecks(r: CaddyTestResult, timeoutSecs: string): { key: string; mark: Mark; title: string; detail: string }[] {
  const rows: { key: string; mark: Mark; title: string; detail: string }[] = [];
  rows.push({ key: "valid", mark: r.valid ? "ok" : "bad", title: r.valid ? "Definition is valid" : "Definition rejected", detail: r.valid ? "name is free, whole config generates" : r.error ?? "invalid" });
  if (r.caddy_cert) {
    const [mark, detail] = certCheck(r.caddy_cert);
    rows.push({ key: "tls", mark, title: "TLS on Caddy", detail });
  }
  if (r.upstream) {
    rows.push({
      key: "upstream",
      mark: r.upstream.reachable ? "ok" : "warn",
      title: "Upstream TCP",
      detail: r.upstream.reachable ? `accepts connections · ${r.upstream.latency_ms ?? 0} ms` : r.upstream.error ?? "unreachable",
    });
  }
  if (r.upstream_http) {
    rows.push({
      key: "http",
      mark: r.upstream_http.ok ? "ok" : "warn",
      title: "HTTP GET /",
      detail: r.upstream_http.status ? `${r.upstream_http.status} from ${r.upstream_http.url}` : r.upstream_http.error ?? "no answer",
    });
  }
  if (r.lane_name) {
    const [mark, detail] = r.lane_cert ? certCheck(r.lane_cert) : (["ok", ""] as [Mark, string]);
    rows.push({ key: "lane", mark, title: "Verification lane", detail: `${r.lane_name} goes live with the change; ${detail || "the main name keeps its current proxy until cutover"}` });
  }
  if (timeoutSecs) rows.push({ key: "timeout", mark: "ok", title: "Timeout", detail: `read/write ${timeoutSecs} s` });
  return rows;
}

export function TestPanel({
  result,
  testing,
  onTest,
  timeoutSecs = "",
  readyHint = "Ready to apply. Apply goes through the global banner with auto-rollback.",
}: {
  result: CaddyTestResult | null;
  testing: boolean;
  onTest?: () => void;
  timeoutSecs?: string;
  readyHint?: string;
}) {
  const rows = result ? testChecks(result, timeoutSecs) : [];
  // Only an invalid definition blocks Apply; probes are advisory (a host whose
  // upstream is down today must still be editable, e.g. to point it elsewhere).
  const blocked = rows.some((r) => r.mark === "bad");
  const warned = rows.some((r) => r.mark === "warn");
  return (
    <Card>
      <CardHeader className="flex flex-row items-start justify-between gap-2 space-y-0 pb-2">
        <div className="space-y-1">
          <CardTitle className="flex items-center gap-2 text-sm text-mesh-text">
            <FlaskConical className="h-4 w-4" /> Test before save
          </CardTitle>
          <CardDescription className="text-xs text-mesh-text-mute">Name, TLS, upstream and lane are checked. Nothing is applied.</CardDescription>
        </div>
        {onTest && (
          <Button variant="outline" size="sm" onClick={onTest} disabled={testing} data-testid="test-panel-run">
            Test
          </Button>
        )}
      </CardHeader>
      <CardContent className="space-y-2" data-testid="test-panel">
        {testing ? (
          <Skeleton className="h-16 w-full bg-mesh-surface-1" data-testid="test-skeleton" />
        ) : !result ? (
          <p className="text-xs text-mesh-text-mute">Press Test to run the checks.</p>
        ) : (
          <>
            <ul className="divide-y divide-mesh-border">
              {rows.map((r) => (
                <li key={r.key} className="flex gap-3 py-2" data-testid={`check-${r.key}`} data-state={r.mark}>
                  <span className={`w-4 shrink-0 text-sm font-semibold ${MARK[r.mark].cls}`} aria-hidden>
                    {MARK[r.mark].sym}
                  </span>
                  <div className="min-w-0">
                    <div className="text-xs font-medium text-mesh-text">{r.title}</div>
                    <div
                      className="break-words text-xs text-mesh-text-dim"
                      data-testid={r.key === "valid" ? "test-valid" : r.key === "upstream" ? "test-upstream" : undefined}
                    >
                      {r.key === "valid" ? (result.valid ? "valid · name is free, whole config generates" : result.error) : r.key === "upstream" ? `${result.upstream?.reachable ? "reachable" : "unreachable"} · ${r.detail}` : r.detail}
                    </div>
                  </div>
                </li>
              ))}
            </ul>
            <div
              data-testid="test-verdict"
              data-state={blocked ? "blocked" : "ready"}
              className={`rounded-md border px-3 py-2 text-xs ${blocked ? "border-mesh-bad/40 bg-mesh-bad/10 text-mesh-bad" : warned ? "border-mesh-warn/40 bg-mesh-warn/10 text-mesh-warn" : "border-mesh-ok/40 bg-mesh-ok/10 text-mesh-ok"}`}
            >
              {blocked ? "Fix the errors above to enable Apply." : warned ? `Warnings above. ${readyHint}` : readyHint}
            </div>
            {result.route && (
              <details>
                <summary className="cursor-pointer text-xs text-mesh-primary">
                  <ScrollText className="mr-1 inline h-3 w-3" />
                  Caddy route {result.route.live ? "(diff vs live)" : "(new)"}
                </summary>
                <DiffView diff={result.route.diff} maxHeight="16rem" testId="test-route-diff" />
              </details>
            )}
          </>
        )}
      </CardContent>
    </Card>
  );
}
