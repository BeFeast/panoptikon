"use client";

import { useCallback, useEffect, useRef, useState } from "react";
import { Plus, Pencil, Trash2, Shield, Loader2 } from "lucide-react";
import { toast } from "sonner";
import { Card, CardContent } from "@/components/ui/card";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Switch } from "@/components/ui/switch";
import { Textarea } from "@/components/ui/textarea";
import { Skeleton } from "@/components/ui/skeleton";
import { Badge } from "@/components/ui/badge";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { EmptyState } from "@/components/EmptyState";
import { ApplyChangeDialog, useChange } from "@/components/changes";
import { useWriteAccess } from "@/components/gateway-ops/GatewayUi";
import { fetchCaddyAccessLists } from "@/lib/api";
import {
  planIngressChange,
  type ChangePlan,
  type IngressAccessListInput,
  type IngressChangeRequest,
  type IngressOp,
} from "@/lib/changes";
import type { CaddyAccessList } from "@/lib/types";

const E2E_WINDOW_KEY = "panoptikon-e2e-confirm-window-secs";
function confirmWindowOverride(): number | undefined {
  try {
    const n = Number(localStorage.getItem(E2E_WINDOW_KEY));
    return Number.isFinite(n) && n > 0 ? n : undefined;
  } catch {
    return undefined;
  }
}

interface PendingApply {
  plan: ChangePlan;
  request: IngressChangeRequest;
  subtitle: string;
}

const lines = (s: string) =>
  s
    .split(/[\s,]+/)
    .map((x) => x.trim())
    .filter(Boolean);

/** IP allow/deny lists and basic-auth users shared by proxy hosts. */
export function AccessListsPanel() {
  const [lists, setLists] = useState<CaddyAccessList[] | null>(null);
  const [editing, setEditing] = useState<CaddyAccessList | "new" | null>(null);
  const [planning, setPlanning] = useState(false);
  const [applyReq, setApplyReq] = useState<PendingApply | null>(null);
  const { pending, revision } = useChange();
  const write = useWriteAccess("Ingress");
  const busy = planning || pending !== null || !write.allowed;
  const firstRevision = useRef(revision);

  const load = useCallback(async () => {
    try {
      setLists(await fetchCaddyAccessLists());
    } catch {
      toast.error("Failed to load access lists");
    }
  }, []);

  useEffect(() => {
    load();
  }, [load]);

  useEffect(() => {
    if (revision === firstRevision.current) return;
    load();
  }, [revision, load]);

  async function startChange(op: IngressOp, subtitle: string) {
    setPlanning(true);
    try {
      const plan = await planIngressChange(op);
      const secs = confirmWindowOverride();
      setApplyReq({ plan, request: secs ? { ...op, confirm_timeout_secs: secs } : op, subtitle });
    } catch (e) {
      toast.error((e instanceof Error ? e.message : "Plan failed").replace(/^API error \d+: /, ""));
    } finally {
      setPlanning(false);
    }
  }

  function onSave(body: IngressAccessListInput, existingId?: string) {
    const subtitle = existingId ? `update access list ${body.name}` : `create access list ${body.name}`;
    const op: IngressOp = existingId
      ? { op: "access_list_update", id: existingId, access_list: body }
      : { op: "access_list_create", access_list: body };
    return startChange(op, subtitle);
  }

  function remove(a: CaddyAccessList) {
    startChange({ op: "access_list_delete", ids: [a.id] }, `delete access list ${a.name}`);
  }

  return (
    <>
      <div className="space-y-3" data-testid="access-lists">
        <div className="flex items-center justify-between">
          <p className="text-xs text-mesh-text-mute">
            {write.readOnly && (
              <span data-testid="access-lists-readonly" className="block text-mesh-warn">{write.reason}</span>
            )}
            Restrict a host to source ranges and/or basic-auth users. Matching uses the TCP peer
            address (forwarded headers are not trusted).
          </p>
          <Button size="sm" onClick={() => setEditing("new")} disabled={busy} title={write.reason ?? undefined}>
            <Plus className="mr-1.5 h-3.5 w-3.5" />
            New access list
          </Button>
        </div>
        <Card>
          <CardContent className="space-y-2 p-3">
            {!lists ? (
              <Skeleton className="h-10 w-full bg-mesh-surface-1" />
            ) : lists.length === 0 ? (
              <EmptyState icon={Shield} title="No access lists" description="Hosts are open to every client that reaches Caddy." />
            ) : (
              lists.map((a) => (
                <div key={a.id} className="mesh-card-2 flex items-center justify-between rounded-md px-3 py-2">
                  <div className="space-y-0.5">
                    <div className="text-sm text-white">
                      {a.name}{" "}
                      {a.npm_id != null && (
                        <Badge variant="outline" className="px-1.5 py-0 text-[10px]">NPM</Badge>
                      )}
                    </div>
                    <div className="text-xs text-mesh-text-mute">
                      {a.allow_cidrs.length} allowed ranges · {a.deny_cidrs.length} denied · {a.users.length} users ·{" "}
                      {a.satisfy_any ? "IP or password" : "IP and password"} · used by {a.host_count} hosts
                    </div>
                  </div>
                  <div className="flex gap-1">
                    <Button variant="ghost" size="sm" aria-label={`Edit ${a.name}`} onClick={() => setEditing(a)} disabled={busy} title={write.reason ?? undefined}>
                      <Pencil className="h-3.5 w-3.5" />
                    </Button>
                    <Button
                      variant="ghost"
                      size="sm"
                      aria-label={`Delete ${a.name}`}
                      onClick={() => remove(a)}
                      disabled={busy || a.host_count > 0}
                      title={write.reason ?? (a.host_count > 0 ? `In use by ${a.host_count} hosts` : undefined)}
                    >
                      <Trash2 className="h-3.5 w-3.5" />
                    </Button>
                  </div>
                </div>
              ))
            )}
          </CardContent>
        </Card>
        <AccessListDialog
          value={editing}
          planning={planning}
          onClose={() => setEditing(null)}
          onSave={onSave}
        />
      </div>
      <ApplyChangeDialog
        open={applyReq !== null}
        onOpenChange={(o) => !o && setApplyReq(null)}
        plan={applyReq?.plan ?? null}
        request={applyReq?.request ?? null}
        subtitle={applyReq?.subtitle}
        onApplied={() => {
          setApplyReq(null);
          setEditing(null);
          load();
        }}
      />
    </>
  );
}

function AccessListDialog({
  value,
  planning,
  onClose,
  onSave,
}: {
  value: CaddyAccessList | "new" | null;
  planning: boolean;
  onClose: () => void;
  onSave: (body: IngressAccessListInput, existingId?: string) => void | Promise<void>;
}) {
  const existing = value && value !== "new" ? value : null;
  const [name, setName] = useState("");
  const [allow, setAllow] = useState("");
  const [deny, setDeny] = useState("");
  const [users, setUsers] = useState("");
  const [satisfyAny, setSatisfyAny] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (!value) return;
    setName(existing?.name ?? "");
    setAllow(existing?.allow_cidrs.join("\n") ?? "");
    setDeny(existing?.deny_cidrs.join("\n") ?? "");
    setUsers(existing?.users.map((u) => `${u}:`).join("\n") ?? "");
    setSatisfyAny(existing?.satisfy_any ?? false);
    setError(null);
  }, [value, existing]);

  function save() {
    const parsedUsers = users
      .split("\n")
      .map((l) => l.trim())
      .filter(Boolean)
      .map((l) => {
        const i = l.indexOf(":");
        return i < 0 ? { username: l, password: "" } : { username: l.slice(0, i), password: l.slice(i + 1) };
      });
    const body: IngressAccessListInput = {
      name,
      allow_cidrs: lines(allow),
      deny_cidrs: lines(deny),
      users: parsedUsers,
      satisfy_any: satisfyAny,
    };
    if (!name.trim()) {
      setError("Name is required");
      return;
    }
    setError(null);
    void onSave(body, existing?.id);
  }

  return (
    <Dialog open={value !== null} onOpenChange={(o) => !o && onClose()}>
      <DialogContent className="sm:max-w-lg">
        <DialogHeader>
          <DialogTitle className="text-white">{existing ? "Edit access list" : "New access list"}</DialogTitle>
          <DialogDescription>Ranges one per line (IP or CIDR). Users as user:password; an empty password keeps the stored one.</DialogDescription>
        </DialogHeader>
        <div className="space-y-3">
          <div className="space-y-1.5">
            <Label htmlFor="acl-name" className="text-xs text-mesh-text-dim">Name</Label>
            <Input id="acl-name" value={name} onChange={(e) => setName(e.target.value)} />
          </div>
          <div className="grid gap-3 sm:grid-cols-2">
            <div className="space-y-1.5">
              <Label htmlFor="acl-allow" className="text-xs text-mesh-text-dim">Allow</Label>
              <Textarea id="acl-allow" rows={4} value={allow} onChange={(e) => setAllow(e.target.value)} placeholder="192.0.2.0/24" />
            </div>
            <div className="space-y-1.5">
              <Label htmlFor="acl-deny" className="text-xs text-mesh-text-dim">Deny</Label>
              <Textarea id="acl-deny" rows={4} value={deny} onChange={(e) => setDeny(e.target.value)} />
            </div>
          </div>
          <div className="space-y-1.5">
            <Label htmlFor="acl-users" className="text-xs text-mesh-text-dim">Basic-auth users</Label>
            <Textarea id="acl-users" rows={3} value={users} onChange={(e) => setUsers(e.target.value)} placeholder="alice:secret" />
          </div>
          <div className="flex items-center gap-3">
            <Switch id="acl-satisfy-any" checked={satisfyAny} onCheckedChange={setSatisfyAny} />
            <Label htmlFor="acl-satisfy-any" className="text-sm text-mesh-text">Allowed IP <em>or</em> valid password is enough</Label>
          </div>
          {error && <p className="text-xs text-[#fb7185]">{error}</p>}
          <div className="flex justify-end gap-2">
            <Button variant="outline" onClick={onClose} disabled={planning}>
              Cancel
            </Button>
            <Button onClick={save} disabled={planning}>
              {planning && <Loader2 className="mr-1.5 h-3.5 w-3.5 animate-spin" />}
              Save
            </Button>
          </div>
        </div>
      </DialogContent>
    </Dialog>
  );
}