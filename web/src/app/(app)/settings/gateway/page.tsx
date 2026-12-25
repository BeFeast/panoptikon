"use client";

import Link from "next/link";
import { useState } from "react";
import { Lock } from "lucide-react";
import { PageTransition } from "@/components/PageTransition";
import { SettingsSection } from "@/components/settings/SettingsSection";
import { StoredSettingsGate } from "@/components/settings/StoredSettingsGate";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Textarea } from "@/components/ui/textarea";
import { useStoredSettings } from "@/hooks/useStoredSettings";
import { fetchSettings, updateSettings } from "@/lib/api";
import type { GatewayConnectionSettings } from "@/lib/types";

const fields = [
  { key: "gateway_api_url", label: "Gateway API URL" },
  { key: "gateway_api_client_cert_path", label: "Client certificate path" },
  { key: "gateway_api_client_key_path", label: "Client key path" },
  { key: "gateway_api_ca_cert_path", label: "API CA certificate path" },
  { key: "gateway_api_server_pins", label: "Gateway server SPKI pins" },
] as const;

type Field = keyof GatewayConnectionSettings;

export default function GatewaySettingsPage() {
  const [saved, setSaved] = useState<GatewayConnectionSettings | null>(null);
  const [edits, setEdits] = useState<Partial<Record<Field, string>>>({});
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState("");
  const [status, setStatus] = useState("");

  const stored = useStoredSettings<GatewayConnectionSettings>(fetchSettings, setSaved);

  function edit(key: Field, value: string) {
    setEdits((previous) => ({ ...previous, [key]: value }));
    setError("");
    setStatus("");
  }

  async function save() {
    setSaving(true);
    setError("");
    setStatus("");
    try {
      setSaved(await updateSettings(edits));
      setEdits({});
      setStatus("Gateway API settings saved.");
    } catch (err) {
      setError(err instanceof Error ? err.message : "Could not save Gateway API settings.");
    } finally {
      setSaving(false);
    }
  }

  return (
    <PageTransition>
      <div className="mx-auto max-w-lg space-y-6 py-8">
        <Link href="/settings" className="text-sm text-mesh-text-dim hover:text-white">
          Back to settings
        </Link>
        <h1 className="text-2xl font-semibold text-white">Gateway API</h1>
        <SettingsSection
          icon={<Lock className="size-4 text-mesh-text-dim" />}
          iconBg="bg-mesh-surface-2"
          title="Connection"
          description="Certificate and key paths are on the Controller host."
        >
          <StoredSettingsGate status={stored.status} onRetry={stored.retry} rows={5}>
            <form className="space-y-4" onSubmit={(event) => { event.preventDefault(); void save(); }}>
              {fields.map(({ key, label }) => {
                const props = {
                  id: key,
                  value: edits[key] ?? saved?.[key] ?? "",
                  onChange: (event: React.ChangeEvent<HTMLInputElement | HTMLTextAreaElement>) =>
                    edit(key, event.target.value),
                  disabled: saving,
                  spellCheck: false,
                };
                return (
                  <div key={key} className="space-y-2">
                    <Label htmlFor={key}>{label}</Label>
                    {key === "gateway_api_server_pins" ? (
                      <>
                        <Textarea {...props} rows={3} aria-describedby="gateway-pin-help" />
                        <p id="gateway-pin-help" className="text-pretty text-sm text-mesh-text-dim">
                          Optional. Enter one <code>sha256/&lt;base64&gt;</code> pin per line.
                          Leave blank to use CA and hostname verification alone.
                        </p>
                      </>
                    ) : (
                      <Input {...props} />
                    )}
                  </div>
                );
              })}
              <Button type="submit" disabled={saving || !Object.keys(edits).length}>
                {saving ? "Saving…" : "Save"}
              </Button>
            </form>
          </StoredSettingsGate>
          {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
          {status && <p role="status" className="text-sm text-mesh-text-dim">{status}</p>}
        </SettingsSection>
      </div>
    </PageTransition>
  );
}
