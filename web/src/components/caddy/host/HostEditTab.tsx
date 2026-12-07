"use client";

import { useMemo, useState } from "react";
import { Loader2 } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Card, CardContent, CardHeader, CardTitle } from "@/components/ui/card";
import { DiffView } from "@/components/caddy/DiffView";
import { useWriteAccess } from "@/components/gateway-ops/GatewayUi";
import { testCaddyHost } from "@/lib/api";
import { hostToRequest, type CaddyAccessList, type CaddyProxyHost, type CaddyRouteView, type CaddyTestResult, type CaddyUpstreamCandidate } from "@/lib/types";
import { HostFormFields, useZoneWarning, type SetField } from "./HostFormFields";
import { TestPanel } from "./TestPanel";
import { fieldChanges, formFromHost, timeoutSeconds, toRequest, type FieldChange, type HostForm } from "./host-form";
import { lineDiff, prettyJson } from "./line-diff";

function FieldDiff({ fields }: { fields: FieldChange[] }) {
  return (
    <div className="grid grid-cols-[minmax(0,9rem)_minmax(0,1fr)_auto_minmax(0,1fr)] gap-x-2 gap-y-1.5 text-xs" data-testid="field-diff">
      {fields.map(([label, a, b]) => (
        <div key={label} className="contents" data-testid="field-change">
          <span className="text-mesh-text-dim">{label}</span>
          <span className="break-words font-mono text-mesh-bad line-through decoration-mesh-bad/60">{a}</span>
          <span className="text-mesh-text-mute">→</span>
          <span className="break-words font-mono text-mesh-ok">{b}</span>
        </div>
      ))}
    </div>
  );
}

export function HostEditTab({
  host,
  draft,
  setDraft,
  route,
  acls,
  candidates,
  zones,
  busy,
  onApply,
}: {
  host: CaddyProxyHost;
  draft: HostForm;
  setDraft: (f: HostForm) => void;
  route: CaddyRouteView | null | undefined;
  acls: CaddyAccessList[];
  candidates: CaddyUpstreamCandidate[];
  zones: string[];
  /** Another change is being applied or awaits confirmation. */
  busy: boolean;
  /** Plan the update and open the shared Apply dialog (banner → Confirm). */
  onApply: (body: ReturnType<typeof hostToRequest>, fieldCount: number) => Promise<void>;
}) {
  const stored = useMemo(() => formFromHost(host), [host]);
  const [test, setTest] = useState<CaddyTestResult | null>(null);
  const [testedKey, setTestedKey] = useState<string | null>(null);
  const [testing, setTesting] = useState(false);
  const [formError, setFormError] = useState<string | null>(null);
  const [applying, setApplying] = useState(false);
  const zoneWarning = useZoneWarning(draft, zones);
  const write = useWriteAccess("Ingress");
  const denied = write.reason ?? undefined;

  const set: SetField = (k, v) => setDraft({ ...draft, [k]: v });
  const fields = useMemo(() => fieldChanges(stored, draft, acls), [stored, draft, acls]);
  const parsed = useMemo(() => toRequest(draft), [draft]);
  const body = useMemo(() => {
    if (typeof parsed === "string") return null;
    return {
      ...hostToRequest(host),
      ...parsed,
      ...(host.source === "npm-import" ? { needs_review: draft.needs_review } : {}),
    };
  }, [parsed, host, draft.needs_review]);
  const draftKey = body ? JSON.stringify(body) : null;
  const fresh = test !== null && testedKey === draftKey;
  const jsonDiff = useMemo(() => {
    if (!fresh || !test?.route) return null;
    return lineDiff(prettyJson(route?.generated), prettyJson(test.route.generated));
  }, [fresh, test, route]);

  async function runTest(): Promise<CaddyTestResult | null> {
    if (typeof parsed === "string" || !body) {
      setFormError(typeof parsed === "string" ? parsed : "Invalid form");
      return null;
    }
    setFormError(null);
    setTesting(true);
    try {
      const r = await testCaddyHost(body, host.id);
      setTest(r);
      setTestedKey(JSON.stringify(body));
      if (!r.valid) setFormError(r.error);
      return r;
    } catch (e) {
      setFormError(e instanceof Error ? e.message : "Test failed");
      return null;
    } finally {
      setTesting(false);
    }
  }

  /** Test first when the draft changed since the last test, then plan + Apply dialog. */
  async function openApply() {
    const r = fresh ? test : await runTest();
    if (!r?.valid || !body) return;
    setApplying(true);
    try {
      await onApply(body, fields.length);
    } finally {
      setApplying(false);
    }
  }

  const dirty = fields.length > 0;
  const canApply = write.allowed && dirty && !busy && !testing && !applying && (!fresh || !!test?.valid);

  return (
    <div className="grid gap-4 lg:grid-cols-[minmax(0,1fr)_minmax(0,26rem)]" data-testid="host-edit">
      <div className="space-y-4">
        <div className="mesh-card flex items-center justify-between px-4 py-2.5">
          <span className="text-sm font-medium text-mesh-text">Edit</span>
          <span className="text-xs text-mesh-text-dim" data-testid="draft-state">
            {dirty ? `draft: ${fields.length} ${fields.length === 1 ? "change" : "changes"}, nothing applied yet` : "no changes"}
          </span>
        </div>
        {formError && (
          <div className="rounded-md border border-mesh-bad/30 bg-mesh-bad/10 px-3 py-2 text-xs text-mesh-bad" data-testid="form-error">
            {formError}
          </div>
        )}
        <HostFormFields
          form={draft}
          set={set}
          setForm={setDraft}
          existing={host}
          acls={acls}
          candidates={candidates}
          zoneWarning={zoneWarning}
          onDomain={(v) => set("domain", v)}
          onTlsTouched={() => undefined}
        />
      </div>

      <div className="space-y-4 lg:sticky lg:top-4 lg:self-start">
        <TestPanel result={fresh ? test : null} testing={testing} onTest={runTest} timeoutSecs={timeoutSeconds(draft)} />
        <Card>
          <CardHeader className="flex flex-row items-center justify-between space-y-0 pb-3">
            <CardTitle className="text-sm text-mesh-text">What changes</CardTitle>
            <span className="text-[11px] text-mesh-text-mute">fields · Caddy JSON</span>
          </CardHeader>
          <CardContent className="space-y-3" data-testid="what-changes">
            {!dirty ? (
              <p className="text-xs text-mesh-text-mute">No changes yet.</p>
            ) : (
              <>
                <FieldDiff fields={fields} />
                {jsonDiff === null ? (
                  <p className="text-[11px] text-mesh-text-mute">Press Test to render the Caddy route for this draft.</p>
                ) : jsonDiff === "" ? (
                  <p className="text-[11px] text-mesh-text-mute">The Caddy route does not change (metadata only).</p>
                ) : (
                  <DiffView diff={jsonDiff} maxHeight="20rem" testId="json-diff" />
                )}
              </>
            )}
          </CardContent>
        </Card>
        <div className="flex flex-wrap items-center justify-end gap-2">
          <Button variant="ghost" onClick={() => { setDraft(stored); setFormError(null); }} disabled={!dirty || applying}>
            Reset
          </Button>
          <Button variant="outline" onClick={runTest} disabled={testing || !write.allowed} title={denied}>
            {testing && <Loader2 className="mr-1.5 h-3.5 w-3.5 animate-spin" />}
            Test
          </Button>
          <Button onClick={openApply} disabled={!canApply} title={denied} data-testid="apply-open">
            {applying && <Loader2 className="mr-1.5 h-3.5 w-3.5 animate-spin" />}
            Apply…
          </Button>
        </div>
        {write.readOnly ? (
          <p className="text-right text-[11px] text-mesh-warn" data-testid="host-edit-readonly">{write.reason}</p>
        ) : (
          busy && <p className="text-right text-[11px] text-mesh-warn">Another change awaits confirmation: one change at a time.</p>
        )}
      </div>

    </div>
  );
}
