"use client";

import { useCallback, useEffect, useMemo, useState } from "react";
import { Download, Loader2 } from "lucide-react";
import {
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "@/components/ui/card";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Switch } from "@/components/ui/switch";
import { Skeleton } from "@/components/ui/skeleton";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { toast } from "sonner";
import {
  adoptLiveCaddySettings,
  fetchCaddySettings,
  updateCaddySettings,
} from "@/lib/api";
import type { CaddySettings, CaddySettingsUpdate } from "@/lib/types";

type TextKey = Exclude<
  keyof CaddySettings,
  | "caddy_managed"
  | "caddy_admin_gate_port"
  | "caddy_admin_password_set"
  | "caddy_admin_password_rotation_pending"
>;

interface FieldDef {
  key: TextKey;
  id: string;
  label: string;
  placeholder?: string;
  hint?: string;
}

const CONNECTION: FieldDef[] = [
  { key: "caddy_admin_url", id: "admin-url", label: "Admin URL", placeholder: "http://localhost:2019", hint: "The admin gate, e.g. https://caddy-admin.example.com:2019" },
  { key: "caddy_admin_resolve_ip", id: "caddy-admin-resolve-ip", label: "Resolve admin host to", placeholder: "192.0.2.32", hint: "Pins the admin URL's hostname to this IP (the gate name has no DNS record)" },
  { key: "caddy_admin_user", id: "caddy-admin-user", label: "Admin user", placeholder: "panoptikon" },
];

const GATE: FieldDef[] = [
  { key: "caddy_lan_ip", id: "caddy-lan-ip", label: "Caddy LAN IP", placeholder: "192.0.2.32" },
  { key: "caddy_admin_gate_host", id: "caddy-admin-gate-host", label: "Gate TLS name", placeholder: "caddy-admin.example.com", hint: "Empty = plain-HTTP gate without a host matcher (lab only)" },
  { key: "caddy_admin_allowed_ranges", id: "caddy-admin-allowed-ranges", label: "Allowed source ranges", placeholder: "192.0.2.22/32,127.0.0.1/32" },
  { key: "caddy_admin_listen", id: "caddy-admin-listen", label: "Raw admin listener", placeholder: "127.0.0.1:2019" },
];

const TLS: FieldDef[] = [
  { key: "caddy_acme_email", id: "caddy-acme-email", label: "ACME email", placeholder: "ops@example.com" },
  { key: "caddy_acme_zones", id: "caddy-acme-zones", label: "Zones the DNS token owns", placeholder: "example.com,example.org", hint: "A TLS host outside these zones is refused before it reaches Caddy" },
  { key: "caddy_dns_token_placeholder", id: "caddy-dns-token-placeholder", label: "DNS token placeholder", placeholder: "{file./etc/caddy/cf_token}", hint: "A Caddy placeholder; the token itself never leaves the Caddy host" },
  { key: "caddy_dns_resolvers", id: "caddy-dns-resolvers", label: "DNS-01 resolvers", placeholder: "1.1.1.1:53,8.8.8.8:53", hint: "Public resolvers: the LAN is split-horizon" },
  { key: "caddy_dns_propagation_delay", id: "caddy-dns-propagation-delay", label: "Propagation delay", placeholder: "20s" },
  { key: "caddy_dns_propagation_timeout", id: "caddy-dns-propagation-timeout", label: "Propagation timeout", placeholder: "-1" },
  { key: "caddy_acme_ca", id: "caddy-acme-ca", label: "ACME directory (optional)", placeholder: "Let's Encrypt production" },
  { key: "caddy_cert_probe_host", id: "cert-probe-host", label: "Certificate probe host (override)", placeholder: "Caddy LAN IP", hint: "Where the certificate probe connects (default: the Caddy LAN IP)" },
  { key: "caddy_cert_probe_interval_secs", id: "cert-probe-interval", label: "Certificate probe interval (seconds)", placeholder: "21600", hint: "0 turns the periodic probe off; minimum 300" },
  { key: "caddy_cert_expiry_threshold_days", id: "cert-expiry-threshold", label: "Certificate expiry alert threshold (days)", placeholder: "14", hint: "0 turns expiry alerts off" },
  { key: "caddy_access_log_target", id: "caddy-access-log-target", label: "Access logs → Panoptikon (Caddy side)", placeholder: "udp/192.0.2.22:5514", hint: "Caddy streams JSON access logs here (nothing written to the Caddy host's disk)" },
  { key: "caddy_access_log_listen", id: "caddy-access-log-listen", label: "Access-log listener (Panoptikon side)", placeholder: "0.0.0.0:5514" },
  { key: "caddy_lane_zone", id: "caddy-lane-zone", label: "Verification lane zone", placeholder: "c.example.com", hint: "Every enabled host also answers on <name>.<lane> over TLS, so it can be checked before DNS moves" },
];

const ALL_TEXT = [...CONNECTION, ...GATE, ...TLS];

function emptySettings(): CaddySettings {
  return {
    caddy_managed: false,
    caddy_admin_url: "http://localhost:2019",
    caddy_admin_resolve_ip: "",
    caddy_admin_user: "",
    caddy_admin_password_set: false,
    caddy_admin_password_rotation_pending: false,
    caddy_admin_listen: "127.0.0.1:2019",
    caddy_lan_ip: "",
    caddy_admin_gate_port: 2019,
    caddy_admin_gate_host: "",
    caddy_admin_allowed_ranges: "",
    caddy_acme_email: "",
    caddy_acme_ca: "",
    caddy_acme_zones: "",
    caddy_dns_provider: "cloudflare",
    caddy_dns_token_placeholder: "{env.CLOUDFLARE_API_TOKEN}",
    caddy_dns_resolvers: "1.1.1.1:53,8.8.8.8:53",
    caddy_dns_propagation_delay: "20s",
    caddy_dns_propagation_timeout: "-1",
    caddy_lane_zone: "",
    caddy_cert_probe_host: "",
    caddy_cert_probe_port: "",
    caddy_cert_probe_interval_secs: "",
    caddy_cert_expiry_threshold_days: "",
    caddy_access_log_target: "",
    caddy_access_log_listen: "",
  };
}

/**
 * Caddy ownership settings: connection, admin gate, DNS-01 certificates and
 * the verification lane. One Save sends only the changed keys; saving never
 * pushes to Caddy.
 */
export function CaddySettingsCard({ onSaved }: { onSaved?: () => void }) {
  const [saved, setSaved] = useState<CaddySettings | null>(null);
  const [form, setForm] = useState<CaddySettings>(emptySettings());
  const [gatePort, setGatePort] = useState("2019");
  const [password, setPassword] = useState("");
  const [saving, setSaving] = useState(false);
  const [adopting, setAdopting] = useState(false);

  const load = useCallback(async () => {
    try {
      const s = await fetchCaddySettings();
      setSaved(s);
      setForm(s);
      setGatePort(String(s.caddy_admin_gate_port));
      setPassword("");
    } catch {
      toast.error("Failed to load Caddy settings");
    }
  }, []);

  useEffect(() => {
    load();
  }, [load]);

  const dirty = useMemo<CaddySettingsUpdate>(() => {
    if (!saved) return {};
    const out: CaddySettingsUpdate = {};
    for (const f of ALL_TEXT) {
      if (form[f.key].trim() !== saved[f.key]) out[f.key] = form[f.key].trim();
    }
    if (form.caddy_managed !== saved.caddy_managed) out.caddy_managed = form.caddy_managed;
    if (form.caddy_dns_provider !== saved.caddy_dns_provider)
      out.caddy_dns_provider = form.caddy_dns_provider;
    const port = parseInt(gatePort, 10);
    if (!isNaN(port) && port !== saved.caddy_admin_gate_port) out.caddy_admin_gate_port = port;
    if (password) out.caddy_admin_password = password;
    return out;
  }, [form, saved, gatePort, password]);

  const isDirty = Object.keys(dirty).length > 0;

  async function save() {
    setSaving(true);
    try {
      const s = await updateCaddySettings(dirty);
      setSaved(s);
      setForm(s);
      setGatePort(String(s.caddy_admin_gate_port));
      setPassword("");
      toast.success("Caddy settings saved");
      onSaved?.();
    } catch (e) {
      toast.error(e instanceof Error ? e.message : "Failed to save Caddy settings");
    } finally {
      setSaving(false);
    }
  }

  async function adopt() {
    setAdopting(true);
    try {
      const r = await adoptLiveCaddySettings();
      toast.success(r.message);
      await load();
      onSaved?.();
    } catch (e) {
      toast.error(e instanceof Error ? e.message : "Failed to read the live Caddy config");
    } finally {
      setAdopting(false);
    }
  }

  function field(f: FieldDef) {
    return (
      <div key={f.key} className="space-y-1.5">
        <Label htmlFor={f.id} className="text-xs text-mesh-text-dim">
          {f.label}
        </Label>
        <Input
          id={f.id}
          value={form[f.key]}
          placeholder={f.placeholder}
          onChange={(e) => setForm((prev) => ({ ...prev, [f.key]: e.target.value }))}
        />
        {f.hint && <p className="text-[11px] text-mesh-text-mute">{f.hint}</p>}
      </div>
    );
  }

  return (
    <Card>
      <CardHeader className="pb-3">
        <CardTitle className="text-sm font-medium text-white">Caddy Admin API</CardTitle>
        <CardDescription className="text-xs text-mesh-text-mute">
          Panoptikon owns the whole Caddy config: hosts, the authenticated admin
          gate and DNS-01 certificates. Saving never pushes; use Sync to review
          the diff and push.
        </CardDescription>
      </CardHeader>
      <CardContent>
        {!saved ? (
          <div className="space-y-2">
            <Skeleton className="h-9 w-full bg-mesh-surface-1" />
            <Skeleton className="h-9 w-2/3 bg-mesh-surface-1" />
          </div>
        ) : (
          <div className="space-y-5">
            <div className="flex items-center gap-3">
              <Switch
                id="caddy-managed"
                checked={form.caddy_managed}
                onCheckedChange={(v) => setForm((p) => ({ ...p, caddy_managed: v }))}
              />
              <Label htmlFor="caddy-managed" className="text-sm text-mesh-text">
                Panoptikon manages this Caddy (pushes on change)
              </Label>
            </div>

            <section className="space-y-2">
              <h3 className="t-micro uppercase tracking-wide text-mesh-text-mute">Connection</h3>
              <div className="grid gap-3 sm:grid-cols-2">
                {CONNECTION.map(field)}
                <div className="space-y-1.5">
                  <Label htmlFor="caddy-admin-password" className="text-xs text-mesh-text-dim">
                    Admin password
                  </Label>
                  <Input
                    id="caddy-admin-password"
                    type="password"
                    autoComplete="new-password"
                    value={password}
                    placeholder={saved.caddy_admin_password_set ? "•••••• (set)" : ""}
                    onChange={(e) => setPassword(e.target.value)}
                  />
                  <p className="text-[11px] text-mesh-text-mute">
                    {saved.caddy_admin_password_rotation_pending
                      ? "New password pending: it takes effect after the next confirmed sync."
                      : "Empty keeps the current one. A new password is pushed with the next confirmed sync."}
                  </p>
                </div>
              </div>
            </section>

            <section className="space-y-2">
              <h3 className="t-micro uppercase tracking-wide text-mesh-text-mute">Admin gate</h3>
              <div className="grid gap-3 sm:grid-cols-2">
                {GATE.map(field)}
                <div className="space-y-1.5">
                  <Label htmlFor="caddy-admin-gate-port" className="text-xs text-mesh-text-dim">
                    Gate port
                  </Label>
                  <Input
                    id="caddy-admin-gate-port"
                    type="number"
                    min={1}
                    max={65535}
                    value={gatePort}
                    onChange={(e) => setGatePort(e.target.value)}
                  />
                </div>
              </div>
            </section>

            <section className="space-y-2">
              <h3 className="t-micro uppercase tracking-wide text-mesh-text-mute">Certificates (DNS-01)</h3>
              <div className="grid gap-3 sm:grid-cols-2">
                <div className="space-y-1.5">
                  <Label htmlFor="caddy-dns-provider" className="text-xs text-mesh-text-dim">
                    DNS provider
                  </Label>
                  <Select
                    value={form.caddy_dns_provider}
                    onValueChange={(v) => setForm((p) => ({ ...p, caddy_dns_provider: v }))}
                  >
                    <SelectTrigger id="caddy-dns-provider" className="h-9">
                      <SelectValue />
                    </SelectTrigger>
                    <SelectContent>
                      <SelectItem value="cloudflare">cloudflare</SelectItem>
                    </SelectContent>
                  </Select>
                </div>
                {TLS.map(field)}
              </div>
            </section>

            <div className="flex flex-wrap items-center justify-end gap-2">
              <Button variant="outline" size="sm" onClick={adopt} disabled={adopting}>
                {adopting ? (
                  <Loader2 className="mr-1.5 h-3.5 w-3.5 animate-spin" />
                ) : (
                  <Download className="mr-1.5 h-3.5 w-3.5" />
                )}
                Adopt from live Caddy
              </Button>
              <Button size="sm" onClick={save} disabled={saving || !isDirty}>
                {saving && <Loader2 className="mr-1.5 h-3.5 w-3.5 animate-spin" />}
                Save
              </Button>
            </div>
          </div>
        )}
      </CardContent>
    </Card>
  );
}
