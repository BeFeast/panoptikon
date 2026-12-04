"use client";

import { useState } from "react";
import { ArrowLeft } from "lucide-react";
import {
  Card,
  CardContent,
  CardHeader,
  CardTitle,
  CardDescription,
} from "@/components/ui/card";
import { PageTransition } from "@/components/PageTransition";
import { SaveButton } from "@/components/settings/SaveButton";
import { Label } from "@/components/ui/label";
import { Skeleton } from "@/components/ui/skeleton";
import { Switch } from "@/components/ui/switch";
import { updateSettings } from "@/lib/api";
import { useModuleConfiguration } from "@/modules/useModuleConfiguration";
import Link from "next/link";

export default function AdvancedSettingsPage() {
  const { data, error, mutate } = useModuleConfiguration();
  const [draft, setDraft] = useState<boolean | null>(null);
  const [saveStatus, setSaveStatus] = useState<"idle" | "loading" | "success" | "error">("idle");
  const enabled = draft ?? data?.ui_lab_enabled ?? false;

  async function save() {
    if (!data) return;
    setSaveStatus("loading");
    try {
      const settings = await updateSettings({ ui_lab_enabled: enabled });
      await mutate({ ...data, ui_lab_enabled: settings.ui_lab_enabled }, { revalidate: false });
      setDraft(null);
      setSaveStatus("success");
    } catch {
      setSaveStatus("error");
    }
  }

  return (
    <PageTransition>
      <div className="mx-auto max-w-lg space-y-8 py-8">
        <div className="flex items-center gap-3">
          <Link
            href="/settings"
            className="flex h-8 w-8 items-center justify-center rounded-md border border-mesh-border text-mesh-text-dim transition-colors hover:bg-mesh-surface-2/55 hover:text-white"
          >
            <ArrowLeft className="h-4 w-4" />
          </Link>
          <h1 className="text-2xl font-semibold tracking-tight text-white">Advanced</h1>
        </div>

        <Card>
          <CardHeader>
            <CardTitle>Lab</CardTitle>
            <CardDescription id="lab-description">
              Show legacy router integrations and experimental tools in the Lab menu for this Controller.
            </CardDescription>
          </CardHeader>
          <CardContent className="space-y-4">
            {data ? (
              <>
                <div className="flex items-center justify-between gap-4">
                  <Label htmlFor="ui-lab-enabled">Enable Lab</Label>
                  <Switch
                    id="ui-lab-enabled"
                    aria-describedby="lab-description"
                    checked={enabled}
                    disabled={saveStatus === "loading"}
                    onCheckedChange={(checked) => {
                      setDraft(checked);
                      setSaveStatus("idle");
                    }}
                  />
                </div>
                {saveStatus === "error" && <p role="alert">Could not save Lab settings.</p>}
                <SaveButton
                  status={saveStatus}
                  disabled={enabled === data.ui_lab_enabled}
                  onClick={save}
                />
              </>
            ) : error ? (
              <p role="alert">Could not load Lab settings.</p>
            ) : (
              <Skeleton className="h-8 w-full" />
            )}
          </CardContent>
        </Card>
      </div>
    </PageTransition>
  );
}
