"use client";

import { useCallback, useState } from "react";
import { AlertCircle, Pencil } from "lucide-react";
import { toast } from "sonner";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Card, CardContent, CardHeader, CardTitle } from "@/components/ui/card";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Skeleton } from "@/components/ui/skeleton";
import { Switch } from "@/components/ui/switch";
import { useData } from "@/hooks/useData";
import { fetchOvpnServers, updateOvpnServer } from "@/lib/api";
import { EntryEdit } from "@/lib/mikrotik-edit";
import type { OvpnServer } from "@/lib/types";

type TextField = "mode" | "protocol" | "certificate" | "auth" | "cipher" | "default_profile";
type Form = Record<TextField | "port", string> & { enabled: boolean };

const FIELDS: { name: TextField; label: string; options?: string[] }[] = [
  { name: "protocol", label: "Protocol", options: ["tcp", "udp"] },
  { name: "mode", label: "Mode", options: ["ip", "ethernet"] },
  { name: "certificate", label: "Certificate" },
  { name: "default_profile", label: "Default profile" },
  { name: "auth", label: "Auth" },
  { name: "cipher", label: "Cipher" },
];

const toForm = (server: OvpnServer): Form => ({
  enabled: server.enabled,
  port: server.port?.toString() ?? "",
  mode: server.mode ?? "",
  protocol: server.protocol ?? "",
  certificate: server.certificate ?? "",
  auth: server.auth ?? "",
  cipher: server.cipher ?? "",
  default_profile: server.default_profile ?? "",
});

interface OpenEdit {
  id: string;
  name: string;
  /** The port when the dialog opened. */
  port: string;
  form: Form;
  edit: EntryEdit<Form>;
}

/** The OpenVPN servers of the router. One server is changed by its ID. */
export function MikrotikOpenVpnServers() {
  const { data, loading, error, reload } = useData(useCallback(() => fetchOvpnServers(), []));
  const [open, setOpen] = useState<OpenEdit | null>(null);
  const [saving, setSaving] = useState(false);

  const openEdit = (id: string, server: OvpnServer) => {
    const form = toForm(server);
    setOpen({ id, name: server.name ?? id, port: form.port, form, edit: new EntryEdit(form) });
  };
  const change = (part: Partial<Form>) => setOpen((now) => now && { ...now, form: { ...now.form, ...part } });

  const save = async () => {
    if (!open) return;
    const port = Number(open.form.port);
    // Checked before changes(), which counts its fields as sent.
    if (open.form.port !== open.port && !(Number.isInteger(port) && port >= 1 && port <= 65535)) {
      toast.error("Port must be a number between 1 and 65535.");
      return;
    }
    setSaving(true);
    try {
      const changed = open.edit.changes(open.form);
      if (!changed) {
        toast.info("Nothing was changed.");
        setOpen(null);
        return;
      }
      const { port: portText, ...rest } = changed;
      await updateOvpnServer(open.id, portText === undefined ? rest : { ...rest, port });
      toast.success(`OpenVPN server ${open.name} updated.`);
      setOpen(null);
      await reload();
    } catch (e) {
      toast.error(e instanceof Error ? e.message : "Save failed.");
      // The router can have applied the update.
      await reload();
    } finally {
      setSaving(false);
    }
  };

  return (
    <Card className="mt-4">
      <CardHeader>
        <CardTitle className="text-base text-white">OpenVPN Servers</CardTitle>
      </CardHeader>
      <CardContent className="space-y-3">
        {loading && !data ? (
          <Skeleton className="h-24 w-full" />
        ) : error ? (
          <div className="flex items-center gap-2 rounded-md border border-[#fb7185]/30 bg-[#fb7185]/10 px-3 py-2">
            <AlertCircle className="h-4 w-4 shrink-0 text-[#fb7185]" />
            <p className="text-xs text-[#fb7185]">{error}</p>
          </div>
        ) : !data?.servers.length ? (
          <p className="py-4 text-sm text-mesh-text-mute">No OpenVPN servers on this router.</p>
        ) : (
          <>
            {!data.editable && (
              <p className="text-sm text-mesh-text-dim">
                This RouterOS version has a single OpenVPN server. It is shown here, but changing it is not supported on
                this version.
              </p>
            )}
            <div className="overflow-x-auto rounded-md border border-mesh-border-strong">
              <table className="w-full text-sm">
                <thead>
                  <tr className="border-b border-mesh-border bg-mesh-surface-1 text-left">
                    {["Name", "Status", "Port", "Protocol", "Mode", "Certificate", "Default profile", ""].map((head) => (
                      <th key={head} className="px-4 py-3 font-medium text-mesh-text-dim">{head}</th>
                    ))}
                  </tr>
                </thead>
                <tbody>
                  {data.servers.map((server, i) => {
                    const { id } = server;
                    return (
                      <tr key={id ?? i} className="border-b border-mesh-border last:border-b-0">
                        <td className="px-4 py-3 font-medium text-white">{server.name ?? "—"}</td>
                        <td className="px-4 py-3">
                          <Badge
                            variant="outline"
                            className={server.enabled
                              ? "border-[#4ade80]/30 bg-[#4ade80]/10 text-[#4ade80] text-xs"
                              : "border-mesh-border-strong text-mesh-text-mute text-xs"}
                          >
                            {server.enabled ? "enabled" : "disabled"}
                          </Badge>
                        </td>
                        {[server.port, server.protocol, server.mode, server.certificate, server.default_profile].map(
                          (value, column) => (
                            <td key={column} className="px-4 py-3 font-mono text-xs text-mesh-text">{value ?? "—"}</td>
                          ),
                        )}
                        <td className="px-4 py-3">
                          {data.editable && id && (
                            <Button
                              variant="ghost"
                              size="icon"
                              className="h-7 w-7 text-mesh-text-dim hover:text-white"
                              aria-label={`Edit OpenVPN server ${server.name ?? id}`}
                              onClick={() => openEdit(id, server)}
                            >
                              <Pencil className="h-3.5 w-3.5" />
                            </Button>
                          )}
                        </td>
                      </tr>
                    );
                  })}
                </tbody>
              </table>
            </div>
          </>
        )}
      </CardContent>

      <Dialog open={open !== null} onOpenChange={(next) => { if (!next) setOpen(null); }}>
        <DialogContent className="border-mesh-border bg-mesh-surface-1 text-mesh-text sm:max-w-lg">
          <DialogHeader>
            <DialogTitle className="text-white">Edit OpenVPN Server</DialogTitle>
            <DialogDescription className="text-mesh-text-dim">
              {open?.name}. Only the fields that you change are sent to the router.
            </DialogDescription>
          </DialogHeader>
          {open && (
            <div className="grid grid-cols-2 gap-4 py-2">
              <div className="col-span-2 flex items-center gap-2">
                <Switch
                  id="ovpn-enabled"
                  checked={open.form.enabled}
                  onCheckedChange={(enabled) => change({ enabled })}
                />
                <Label htmlFor="ovpn-enabled">Enabled</Label>
              </div>
              <div className="space-y-2">
                <Label htmlFor="ovpn-port">Port</Label>
                <Input
                  id="ovpn-port"
                  inputMode="numeric"
                  value={open.form.port}
                  onChange={(e) => change({ port: e.target.value })}
                  className="border-mesh-border bg-mesh-surface-1"
                />
              </div>
              {FIELDS.map(({ name, label, options }) => (
                <div key={name} className="space-y-2">
                  <Label htmlFor={`ovpn-${name}`}>{label}</Label>
                  {options ? (
                    <select
                      id={`ovpn-${name}`}
                      value={open.form[name]}
                      onChange={(e) => change({ [name]: e.target.value })}
                      className="w-full mesh-card px-3 py-2 text-sm text-white"
                    >
                      {[...new Set([open.form[name], ...options])].map((option) => (
                        <option key={option} value={option}>{option || "—"}</option>
                      ))}
                    </select>
                  ) : (
                    <Input
                      id={`ovpn-${name}`}
                      value={open.form[name]}
                      onChange={(e) => change({ [name]: e.target.value })}
                      className="border-mesh-border bg-mesh-surface-1"
                    />
                  )}
                </div>
              ))}
            </div>
          )}
          <DialogFooter>
            <Button variant="ghost" onClick={() => setOpen(null)} disabled={saving}>Cancel</Button>
            <Button onClick={save} disabled={saving} className="bg-[#f472b6] text-white hover:bg-[#f472b6]">
              {saving ? "Saving…" : "Update"}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </Card>
  );
}
