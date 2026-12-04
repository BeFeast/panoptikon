"use client";

import { useCallback, useEffect, useState } from "react";
import { Plus, Pencil, Trash2, Shield } from "lucide-react";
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
import {
  createCaddyAccessList,
  deleteCaddyAccessList,
  fetchCaddyAccessLists,
  updateCaddyAccessList,
} from "@/lib/api";
import type { CaddyAccessList } from "@/lib/types";

const lines = (s: string) =>
  s
    .split(/[\s,]+/)
    .map((x) => x.trim())
    .filter(Boolean);

/** IP allow/deny lists and basic-auth users shared by proxy hosts. */
export function AccessListsPanel() {
  const [lists, setLists] = useState<CaddyAccessList[] | null>(null);
  const [editing, setEditing] = useState<CaddyAccessList | "new" | null>(null);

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

  async function remove(a: CaddyAccessList) {
    try {
      await deleteCaddyAccessList(a.id);
      toast.success(`Deleted ${a.name}`);
      load();
    } catch (e) {
      toast.error(e instanceof Error ? e.message : "Delete failed");
    }
  }

  return (
    <div className="space-y-3" data-testid="access-lists">
      <div className="flex items-center justify-between">
        <p className="text-xs text-mesh-text-mute">
          Restrict a host to source ranges and/or basic-auth users. Matching uses the TCP peer
          address (forwarded headers are not trusted).
        </p>
        <Button size="sm" onClick={() => setEditing("new")}>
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
                  <Button variant="ghost" size="sm" aria-label={`Edit ${a.name}`} onClick={() => setEditing(a)}>
                    <Pencil className="h-3.5 w-3.5" />
                  </Button>
                  <Button variant="ghost" size="sm" aria-label={`Delete ${a.name}`} onClick={() => remove(a)} disabled={a.host_count > 0}>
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
        onClose={() => setEditing(null)}
        onSaved={(l) => {
          setLists(l);
          setEditing(null);
        }}
      />
    </div>
  );
}

function AccessListDialog({
  value,
  onClose,
  onSaved,
}: {
  value: CaddyAccessList | "new" | null;
  onClose: () => void;
  onSaved: (lists: CaddyAccessList[]) => void;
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

  async function save() {
    const parsedUsers = users
      .split("\n")
      .map((l) => l.trim())
      .filter(Boolean)
      .map((l) => {
        const i = l.indexOf(":");
        return i < 0 ? { username: l, password: "" } : { username: l.slice(0, i), password: l.slice(i + 1) };
      });
    const body = { name, allow_cidrs: lines(allow), deny_cidrs: lines(deny), users: parsedUsers, satisfy_any: satisfyAny };
    try {
      const res = existing ? await updateCaddyAccessList(existing.id, body) : await createCaddyAccessList(body);
      toast.success(`Saved ${name}`);
      onSaved(res);
    } catch (e) {
      setError(e instanceof Error ? e.message : "Save failed");
    }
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
              <Textarea id="acl-allow" rows={4} value={allow} onChange={(e) => setAllow(e.target.value)} placeholder="10.10.0.0/24" />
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
            <Button variant="outline" onClick={onClose}>Cancel</Button>
            <Button onClick={save}>Save</Button>
          </div>
        </div>
      </DialogContent>
    </Dialog>
  );
}
