"use client";

import { useState } from "react";
import {
  Mail,
  Send,
  Loader2,
  CheckCircle,
  AlertCircle,
  ArrowLeft,
} from "lucide-react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { PageTransition } from "@/components/PageTransition";
import { SettingsSection } from "@/components/settings/SettingsSection";
import { SaveButton } from "@/components/settings/SaveButton";
import { StoredSettingsGate } from "@/components/settings/StoredSettingsGate";
import { useStoredSettings } from "@/hooks/useStoredSettings";
import { fetchSettings } from "@/lib/api";
import Link from "next/link";

type Status = "idle" | "loading" | "success" | "error";

export default function EmailSettingsPage() {
  const [smtpHost, setSmtpHost] = useState("");
  const [smtpPort, setSmtpPort] = useState("587");
  const [smtpUsername, setSmtpUsername] = useState("");
  const [smtpPassword, setSmtpPassword] = useState("");
  const [smtpFromEmail, setSmtpFromEmail] = useState("");
  const [smtpToEmail, setSmtpToEmail] = useState("");
  const [smtpTlsEnabled, setSmtpTlsEnabled] = useState(true);

  const [savedHost, setSavedHost] = useState<string | null>(null);
  const [savedPasswordSet, setSavedPasswordSet] = useState(false);

  const [saveStatus, setSaveStatus] = useState<Status>("idle");
  const [saveMsg, setSaveMsg] = useState("");
  const [testStatus, setTestStatus] = useState<Status>("idle");
  const [testMsg, setTestMsg] = useState("");

  const stored = useStoredSettings(fetchSettings, (data) => {
    setSmtpHost(data.smtp_host ?? "");
    setSmtpPort(String(data.smtp_port ?? 587));
    setSmtpUsername(data.smtp_username ?? "");
    setSmtpFromEmail(data.smtp_from_email ?? "");
    setSmtpToEmail(data.smtp_to_email ?? "");
    setSmtpTlsEnabled(data.smtp_tls_enabled ?? true);
    setSavedHost(data.smtp_host ?? null);
    setSavedPasswordSet(data.smtp_password_set ?? false);
  });

  const dirty =
    smtpHost !== (savedHost ?? "") ||
    smtpPassword.length > 0 ||
    true; // Always allow save to update all fields

  async function handleSave() {
    setSaveStatus("loading");
    setSaveMsg("");
    try {
      const body: Record<string, unknown> = {
        smtp_host: smtpHost,
        smtp_port: parseInt(smtpPort) || 587,
        smtp_username: smtpUsername,
        smtp_from_email: smtpFromEmail,
        smtp_to_email: smtpToEmail,
        smtp_tls_enabled: smtpTlsEnabled,
      };
      if (smtpPassword) {
        body.smtp_password = smtpPassword;
      }
      const res = await fetch("/api/v1/settings", {
        method: "PATCH",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(body),
        credentials: "include",
      });
      if (res.ok) {
        const data = await res.json();
        setSavedHost(data.smtp_host ?? null);
        setSavedPasswordSet(data.smtp_password_set ?? false);
        setSmtpPassword("");
        setSaveStatus("success");
        setSaveMsg("SMTP settings saved.");
        setTimeout(() => setSaveStatus("idle"), 3000);
      } else {
        setSaveStatus("error");
        setSaveMsg(`Failed to save (${res.status}).`);
      }
    } catch {
      setSaveStatus("error");
      setSaveMsg("Network error.");
    }
  }

  async function handleTestEmail() {
    setTestStatus("loading");
    setTestMsg("");
    try {
      const res = await fetch("/api/v1/settings/test-email", {
        method: "POST",
        credentials: "include",
      });
      if (res.status === 204) {
        setTestStatus("success");
        setTestMsg("Test email sent!");
        setTimeout(() => setTestStatus("idle"), 3000);
      } else if (res.status === 400) {
        setTestStatus("error");
        const text = await res.text();
        setTestMsg(text || "SMTP not configured. Save settings first.");
      } else {
        setTestStatus("error");
        setTestMsg(`Failed (${res.status}).`);
      }
    } catch {
      setTestStatus("error");
      setTestMsg("Network error.");
    }
  }

  return (
    <PageTransition>
      <div className="mx-auto max-w-lg space-y-6 py-8">
        <div className="flex items-center gap-3">
          <Link
            href="/settings"
            className="flex h-8 w-8 items-center justify-center rounded-md border border-mesh-border text-mesh-text-dim transition-colors hover:bg-mesh-surface-2/55 hover:text-white"
          >
            <ArrowLeft className="h-4 w-4" />
          </Link>
          <h1 className="text-2xl font-semibold tracking-tight text-white">Email Notifications</h1>
        </div>

        <SettingsSection
          icon={<Mail className="h-4 w-4 text-[#4ade80]" />}
          iconBg="bg-[#4ade80]/10"
          title="SMTP Configuration"
          description="Configure SMTP to receive email alerts alongside webhook notifications."
        >
          <StoredSettingsGate status={stored.status} onRetry={stored.retry} rows={4}>
            <div className="grid grid-cols-2 gap-3">
              <div className="col-span-2 space-y-1.5">
                <Label htmlFor="smtp-host" className="text-xs text-mesh-text-dim">
                  SMTP Host
                </Label>
                <Input
                  id="smtp-host"
                  value={smtpHost}
                  onChange={(e) => setSmtpHost(e.target.value)}
                  className="border-mesh-border bg-mesh-surface-1 text-white placeholder:text-mesh-text-mute"
                  placeholder="smtp.gmail.com"
                />
              </div>
              <div className="space-y-1.5">
                <Label htmlFor="smtp-port" className="text-xs text-mesh-text-dim">
                  Port
                </Label>
                <Input
                  id="smtp-port"
                  value={smtpPort}
                  onChange={(e) => setSmtpPort(e.target.value)}
                  className="border-mesh-border bg-mesh-surface-1 text-white placeholder:text-mesh-text-mute"
                  placeholder="587"
                />
              </div>
              <div className="flex items-end space-y-1.5">
                <label className="flex items-center gap-2 text-sm text-mesh-text">
                  <input
                    type="checkbox"
                    checked={smtpTlsEnabled}
                    onChange={(e) => setSmtpTlsEnabled(e.target.checked)}
                    className="rounded border-mesh-border-strong"
                  />
                  TLS / STARTTLS
                </label>
              </div>
              <div className="space-y-1.5">
                <Label htmlFor="smtp-username" className="text-xs text-mesh-text-dim">
                  Username
                </Label>
                <Input
                  id="smtp-username"
                  value={smtpUsername}
                  onChange={(e) => setSmtpUsername(e.target.value)}
                  className="border-mesh-border bg-mesh-surface-1 text-white placeholder:text-mesh-text-mute"
                  placeholder="user@gmail.com"
                />
              </div>
              <div className="space-y-1.5">
                <Label htmlFor="smtp-password" className="text-xs text-mesh-text-dim">
                  Password {savedPasswordSet && "(set)"}
                </Label>
                <Input
                  id="smtp-password"
                  type="password"
                  value={smtpPassword}
                  onChange={(e) => setSmtpPassword(e.target.value)}
                  className="border-mesh-border bg-mesh-surface-1 text-white placeholder:text-mesh-text-mute"
                  placeholder={savedPasswordSet ? "Leave blank to keep" : "App password"}
                />
              </div>
              <div className="space-y-1.5">
                <Label htmlFor="smtp-from" className="text-xs text-mesh-text-dim">
                  From Email
                </Label>
                <Input
                  id="smtp-from"
                  type="email"
                  value={smtpFromEmail}
                  onChange={(e) => setSmtpFromEmail(e.target.value)}
                  className="border-mesh-border bg-mesh-surface-1 text-white placeholder:text-mesh-text-mute"
                  placeholder="panoptikon@example.com"
                />
              </div>
              <div className="space-y-1.5">
                <Label htmlFor="smtp-to" className="text-xs text-mesh-text-dim">
                  To Email
                </Label>
                <Input
                  id="smtp-to"
                  type="email"
                  value={smtpToEmail}
                  onChange={(e) => setSmtpToEmail(e.target.value)}
                  className="border-mesh-border bg-mesh-surface-1 text-white placeholder:text-mesh-text-mute"
                  placeholder="admin@example.com"
                />
              </div>
            </div>

            {saveStatus === "success" && saveMsg && (
              <div className="flex items-center gap-2 rounded-md border border-[#4ade80]/30 bg-[#4ade80]/10 px-3 py-2">
                <CheckCircle className="h-4 w-4 shrink-0 text-[#4ade80]" />
                <p className="text-xs text-[#4ade80]">{saveMsg}</p>
              </div>
            )}
            {saveStatus === "error" && saveMsg && (
              <div className="flex items-center gap-2 rounded-md border border-[#fb7185]/30 bg-[#fb7185]/10 px-3 py-2">
                <AlertCircle className="h-4 w-4 shrink-0 text-[#fb7185]" />
                <p className="text-xs text-[#fb7185]">{saveMsg}</p>
              </div>
            )}
            {testStatus === "success" && testMsg && (
              <div className="flex items-center gap-2 rounded-md border border-[#4ade80]/30 bg-[#4ade80]/10 px-3 py-2">
                <CheckCircle className="h-4 w-4 shrink-0 text-[#4ade80]" />
                <p className="text-xs text-[#4ade80]">{testMsg}</p>
              </div>
            )}
            {testStatus === "error" && testMsg && (
              <div className="flex items-center gap-2 rounded-md border border-[#fb7185]/30 bg-[#fb7185]/10 px-3 py-2">
                <AlertCircle className="h-4 w-4 shrink-0 text-[#fb7185]" />
                <p className="text-xs text-[#fb7185]">{testMsg}</p>
              </div>
            )}

            <div className="flex gap-2">
              <SaveButton
                status={saveStatus}
                disabled={false}
                onClick={handleSave}
              />
              <Button
                variant="outline"
                onClick={handleTestEmail}
                disabled={!savedHost || testStatus === "loading"}
                className="border-mesh-border text-mesh-text hover:bg-mesh-surface-2/55 disabled:opacity-40"
              >
                {testStatus === "loading" ? (
                  <Loader2 className="mr-1.5 h-3.5 w-3.5 animate-spin" />
                ) : (
                  <Send className="mr-1.5 h-3.5 w-3.5" />
                )}
                Test Email
              </Button>
            </div>
          </StoredSettingsGate>
        </SettingsSection>
      </div>
    </PageTransition>
  );
}
