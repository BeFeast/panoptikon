"use client";

import { Suspense, useEffect, useState } from "react";
import Link from "next/link";
import { useRouter, useSearchParams } from "next/navigation";
import { ArrowLeft, FlaskConical, Loader2, Save } from "lucide-react";
import { toast } from "sonner";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { PageTransition } from "@/components/PageTransition";
import { DiffView } from "@/components/caddy/DiffView";
import { HostDetail } from "@/components/caddy/host/HostDetail";
import { HostFormFields, useZoneWarning, type SetField } from "@/components/caddy/host/HostFormFields";
import { TestPanel } from "@/components/caddy/host/TestPanel";
import { PRIVATE_TLDS, blankForm, formFromHost, splitList, toRequest, type HostForm } from "@/components/caddy/host/host-form";
import {
  createCaddyProxyHost,
  fetchCaddyAccessLists,
  fetchCaddyProxyHost,
  fetchCaddySettings,
  fetchCaddyUpstreamCandidates,
  testCaddyHost,
} from "@/lib/api";
import type { CaddyAccessList, CaddyTestResult, CaddyUpstreamCandidate } from "@/lib/types";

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

/** New host (optionally cloned from `?clone=<id>`): test, then create. */
function NewHostEditor() {
  const router = useRouter();
  const cloneId = useSearchParams().get("clone");
  const [form, setForm] = useState<HostForm | null>(cloneId ? null : blankForm());
  const [zones, setZones] = useState<string[]>([]);
  const [acls, setAcls] = useState<CaddyAccessList[]>([]);
  const [candidates, setCandidates] = useState<CaddyUpstreamCandidate[]>([]);
  const [test, setTest] = useState<CaddyTestResult | null>(null);
  const [testing, setTesting] = useState(false);
  const [confirm, setConfirm] = useState<CaddyTestResult | null>(null);
  const [saving, setSaving] = useState(false);
  const [formError, setFormError] = useState<string | null>(null);
  const [touchedTls, setTouchedTls] = useState(false);
  const zoneWarning = useZoneWarning(form, zones);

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
    if (r?.valid) setConfirm(r);
  }

  async function commit() {
    if (!form) return;
    const req = toRequest(form);
    if (typeof req === "string") return setFormError(req);
    setSaving(true);
    try {
      const h = await createCaddyProxyHost(req);
      toast.success(`Created ${h.domain}`);
      setConfirm(null);
      router.replace(`/caddy/host/?id=${h.id}`);
    } catch (e) {
      setConfirm(null);
      setFormError(e instanceof Error ? e.message : "Failed to save proxy host");
    } finally {
      setSaving(false);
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
            <Button variant="outline" size="sm" onClick={runTest} disabled={testing}>
              {testing ? <Loader2 className="mr-1.5 h-3.5 w-3.5 animate-spin" /> : <FlaskConical className="mr-1.5 h-3.5 w-3.5" />}
              Test
            </Button>
            <Button size="sm" onClick={onSave} disabled={saving || testing}>
              <Save className="mr-1.5 h-3.5 w-3.5" />
              Create
            </Button>
          </div>
        </div>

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
            <TestPanel result={test} testing={testing} readyHint="Ready to create." />
          </div>
        </div>

        <Dialog open={confirm !== null} onOpenChange={(o) => !o && setConfirm(null)}>
          <DialogContent className="sm:max-w-3xl" data-testid="save-confirm">
            <DialogHeader>
              <DialogTitle className="text-mesh-text">Save {form.domain}</DialogTitle>
              <DialogDescription>
                This route replaces what Caddy serves for the host (when the host is enabled and Caddy is managed the whole config is pushed atomically; a
                rejected config leaves Caddy unchanged).
              </DialogDescription>
            </DialogHeader>
            {confirm?.route ? <DiffView diff={confirm.route.diff} testId="save-diff" /> : <p className="text-xs text-mesh-text-mute">No route preview.</p>}
            {confirm?.upstream && !confirm.upstream.reachable && (
              <p className="text-xs text-mesh-warn">Upstream is not reachable from Panoptikon ({confirm.upstream.error}).</p>
            )}
            <div className="flex justify-end gap-2">
              <Button variant="outline" onClick={() => setConfirm(null)}>
                Cancel
              </Button>
              <Button onClick={commit} disabled={saving}>
                {saving && <Loader2 className="mr-1.5 h-3.5 w-3.5 animate-spin" />}
                Save &amp; push
              </Button>
            </div>
          </DialogContent>
        </Dialog>
      </div>
    </PageTransition>
  );
}
