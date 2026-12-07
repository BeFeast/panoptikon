"use client";

import { Suspense, useEffect, useState } from "react";
import Link from "next/link";
import { useRouter, useSearchParams } from "next/navigation";
import { ArrowLeft, FlaskConical, Loader2, Save } from "lucide-react";
import { toast } from "sonner";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import { PageTransition } from "@/components/PageTransition";
import { ApplyChangeDialog, useChange } from "@/components/changes";
import { useWriteAccess } from "@/components/gateway-ops/GatewayUi";
import { HostDetail } from "@/components/caddy/host/HostDetail";
import { HostFormFields, useZoneWarning, type SetField } from "@/components/caddy/host/HostFormFields";
import { TestPanel } from "@/components/caddy/host/TestPanel";
import { PRIVATE_TLDS, blankForm, formFromHost, splitList, toRequest, type HostForm } from "@/components/caddy/host/host-form";
import {
  fetchCaddyAccessLists,
  fetchCaddyProxyHost,
  fetchCaddySettings,
  fetchCaddyUpstreamCandidates,
  testCaddyHost,
} from "@/lib/api";
import { planIngressChange, type ChangePlan, type IngressChangeRequest } from "@/lib/changes";
import type { CaddyAccessList, CaddyTestResult, CaddyUpstreamCandidate } from "@/lib/types";

const E2E_WINDOW_KEY = "panoptikon-e2e-confirm-window-secs";
function confirmWindowOverride(): number | undefined {
  try {
    const n = Number(localStorage.getItem(E2E_WINDOW_KEY));
    return Number.isFinite(n) && n > 0 ? n : undefined;
  } catch {
    return undefined;
  }
}

interface PendingCreate {
  plan: ChangePlan;
  request: IngressChangeRequest;
  subtitle: string;
}

export default function HostPage() {
  return (
    <Suspense fallback={<Skeleton className="mx-auto mt-8 h-64 max-w-6xl bg-mesh-surface-1" />}>
      <HostRoute />
    </Suspense>
  );
}

function HostRoute() {
  const id = useSearchParams().get("id");
  return id ? <HostDetail key={id} id={id} /> : <NewHostEditor />;
}

/** New host (optionally cloned from `?clone=<id>`): test → plan → Apply dialog → shared change banner. */
function NewHostEditor() {
  const router = useRouter();
  const cloneId = useSearchParams().get("clone");
  const { pending, outcome } = useChange();
  const [form, setForm] = useState<HostForm | null>(cloneId ? null : blankForm());
  const [zones, setZones] = useState<string[]>([]);
  const [acls, setAcls] = useState<CaddyAccessList[]>([]);
  const [candidates, setCandidates] = useState<CaddyUpstreamCandidate[]>([]);
  const [test, setTest] = useState<CaddyTestResult | null>(null);
  const [testing, setTesting] = useState(false);
  const [planning, setPlanning] = useState(false);
  const [applyReq, setApplyReq] = useState<PendingCreate | null>(null);
  const [changeId, setChangeId] = useState<string | null>(null);
  const [formError, setFormError] = useState<string | null>(null);
  const [touchedTls, setTouchedTls] = useState(false);
  const zoneWarning = useZoneWarning(form, zones);
  const write = useWriteAccess("Ingress");
  const denied = write.reason ?? undefined;

  const ours = changeId && outcome?.id === changeId ? outcome : null;
  const ourPending = changeId && pending?.id === changeId ? pending : null;
  const busy = testing || planning || pending !== null;

  useEffect(() => {
    if (ours?.status === "confirmed" && ours.host_ids[0]) {
      router.replace(`/caddy/host/?id=${ours.host_ids[0]}`);
    }
  }, [ours, router]);

  useEffect(() => {
    fetchCaddySettings()
      .then((s) => setZones(splitList(s.caddy_acme_zones)))
      .catch(() => undefined);
    fetchCaddyAccessLists().then(setAcls).catch(() => undefined);
    fetchCaddyUpstreamCandidates().then(setCandidates).catch(() => undefined);
    if (cloneId) {
      fetchCaddyProxyHost(cloneId)
        .then((h) => setForm({ ...formFromHost(h), domain: "", aliases: "", needs_review: false }))
        .catch(() => {
          toast.error("Host not found");
          setForm(blankForm());
        });
    }
  }, [cloneId]);

  const set: SetField = (k, v) => setForm((f) => (f ? { ...f, [k]: v } : f));

  // Pick TLS from the domain (public zone → HTTPS + HSTS, fake TLD → HTTP).
  function onDomain(v: string) {
    if (touchedTls) return set("domain", v);
    const tld = v.trim().toLowerCase().split(".").pop() ?? "";
    const isPrivate = PRIVATE_TLDS.includes(tld);
    setForm((f) => (f ? { ...f, domain: v, tls_enabled: !isPrivate, hsts: !isPrivate, force_https: true } : f));
  }

  async function runTest(): Promise<CaddyTestResult | null> {
    if (!form) return null;
    const req = toRequest(form);
    if (typeof req === "string") {
      setFormError(req);
      return null;
    }
    setFormError(null);
    setTesting(true);
    try {
      const r = await testCaddyHost(req);
      setTest(r);
      if (!r.valid) setFormError(r.error);
      return r;
    } catch (e) {
      setFormError(e instanceof Error ? e.message : "Test failed");
      return null;
    } finally {
      setTesting(false);
    }
  }

  async function onSave() {
    if (!form) return;
    if (!form.domain.trim()) return setFormError("Domain is required");
    if (form.kind === "proxy" && !form.forward_host.trim()) return setFormError("Forward host is required");
    const r = await runTest();
    if (!r?.valid) return;
    const req = toRequest(form);
    if (typeof req === "string") return setFormError(req);
    setPlanning(true);
    setFormError(null);
    try {
      const op = { op: "create" as const, host: req };
      const plan = await planIngressChange(op);
      const secs = confirmWindowOverride();
      const target =
        req.kind === "redirect"
          ? `redirect → ${req.redirect_to ?? ""}`
          : `${req.forward_scheme}://${req.forward_host}:${req.forward_port}`;
      setApplyReq({
        plan,
        request: secs ? { ...op, confirm_timeout_secs: secs } : op,
        subtitle: `${cloneId ? "clone · " : ""}${target}`,
      });
    } catch (e) {
      setFormError((e instanceof Error ? e.message : "Plan failed").replace(/^API error \d+: /, ""));
    } finally {
      setPlanning(false);
    }
  }

  if (!form) {
    return (
      <div className="mx-auto max-w-6xl space-y-4 py-8">
        <Skeleton className="h-10 w-1/3 bg-mesh-surface-1" />
        <Skeleton className="h-64 w-full bg-mesh-surface-1" />
      </div>
    );
  }

  return (
    <PageTransition>
      <div className="mx-auto max-w-6xl space-y-6 py-8">
        <div className="flex flex-wrap items-center justify-between gap-3">
          <div className="flex items-center gap-3">
            <Link href="/caddy/" className="text-mesh-text-dim hover:text-mesh-text" aria-label="Back to hosts">
              <ArrowLeft className="h-4 w-4" />
            </Link>
            <h1 className="t-h1 text-mesh-text" data-testid="host-title">
              {cloneId ? "Clone host" : "New host"}
            </h1>
          </div>
          <div className="flex gap-2">
            <Button variant="outline" size="sm" onClick={runTest} disabled={testing || !write.allowed} title={denied}>
              {testing ? <Loader2 className="mr-1.5 h-3.5 w-3.5 animate-spin" /> : <FlaskConical className="mr-1.5 h-3.5 w-3.5" />}
              Test
            </Button>
            <Button size="sm" onClick={onSave} disabled={busy || !write.allowed} title={denied} data-testid="create-host">
              {planning ? <Loader2 className="mr-1.5 h-3.5 w-3.5 animate-spin" /> : <Save className="mr-1.5 h-3.5 w-3.5" />}
              Create
            </Button>
          </div>
        </div>

        {ourPending && (
          <div
            className="rounded-md border border-status-warning/40 bg-status-warning/10 px-3 py-2 text-xs text-status-warning"
            data-testid="create-pending-hint"
          >
            Applied and awaiting confirmation in the banner above. Confirm to open the host, or Roll back to cancel.
          </div>
        )}
        {!ourPending && pending && (
          <div
            className="rounded-md border border-status-warning/40 bg-status-warning/10 px-3 py-2 text-xs text-status-warning"
            data-testid="create-blocked-hint"
          >
            Another change awaits confirmation: one change at a time.
          </div>
        )}
        {formError && (
          <div className="rounded-md border border-mesh-bad/30 bg-mesh-bad/10 px-3 py-2 text-xs text-mesh-bad" data-testid="form-error">
            {formError}
          </div>
        )}

        <div className="grid gap-6 lg:grid-cols-[minmax(0,1fr)_minmax(0,26rem)]">
          <HostFormFields
            form={form}
            set={set}
            setForm={setForm}
            existing={null}
            acls={acls}
            candidates={candidates}
            zoneWarning={zoneWarning}
            onDomain={onDomain}
            onTlsTouched={() => setTouchedTls(true)}
          />
          <div className="space-y-6">
            <TestPanel result={test} testing={testing} readyHint="Ready to plan and apply." />
          </div>
        </div>

        <ApplyChangeDialog
          open={applyReq !== null}
          onOpenChange={(o) => !o && setApplyReq(null)}
          plan={applyReq?.plan ?? null}
          request={applyReq?.request ?? null}
          subtitle={applyReq?.subtitle}
          onApplied={(id) => {
            setApplyReq(null);
            setChangeId(id);
          }}
        />
      </div>
    </PageTransition>
  );
}
