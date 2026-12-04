"use client";

import { useEffect, useState } from "react";
import { Globe } from "lucide-react";
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "@/components/ui/card";
import { Input } from "@/components/ui/input";
import { Badge } from "@/components/ui/badge";
import { Skeleton } from "@/components/ui/skeleton";
import { Table, TableBody, TableCell, TableEmptyRow, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { PageTransition } from "@/components/PageTransition";
import { useHashTab } from "@/hooks/useHashTab";
import {
  AddButton,
  DeleteDialog,
  EditSheet,
  Field,
  FormError,
  GatewayLoadError,
  GatewayPageHeader,
  RowActions,
  SaveFooter,
  SearchBox,
  SortHead,
  StagedChangesPanel,
  TableSkeletonRows,
  useGw,
  useResourceEditor,
  useTableView,
} from "@/components/gateway/GatewayUi";
import { gwPaths } from "@/lib/gateway/api";
import type { DnsSettings, DnsZone, DnsZoneKind, DnsZonesResponse, DomainOverride, HostOverride } from "@/lib/gateway/types";
import {
  formatServers,
  hostFqdn,
  parseServers,
  splitList,
  validateDomainOverride,
  validateHostOverride,
  validateZone,
  type FieldErrors,
} from "@/lib/gateway/validate";

type DnsTab = "hosts" | "zones" | "domains" | "settings";

const TAB_CLASS = "rounded-lg px-4 data-[state=active]:bg-mesh-surface-1 data-[state=active]:text-mesh-text";

export default function GatewayDnsPage() {
  const [tab, setTab] = useHashTab<DnsTab>("hosts", ["hosts", "zones", "domains", "settings"]);
  const hosts = useGw<HostOverride[]>(gwPaths.dnsHosts);
  const zones = useGw<DnsZonesResponse>(gwPaths.dnsZones);
  const domains = useGw<DomainOverride[]>(gwPaths.domainOverrides);
  const settings = useGw<DnsSettings>(gwPaths.dnsSettings);

  const refreshAll = () => {
    void hosts.mutate();
    void zones.mutate();
    void domains.mutate();
    void settings.mutate();
  };

  return (
    <PageTransition>
      <div className="space-y-6">
        <GatewayPageHeader
          icon={Globe}
          title="DNS Resolver"
          subtitle="Host overrides, split-horizon zones and domain overrides served by the gateway's unbound."
          help="Every save is applied at once and rolled back automatically unless you confirm it in the banner."
          onRefresh={refreshAll}
        />
        <StagedChangesPanel />
        <Tabs value={tab} onValueChange={setTab}>
          <TabsList className="mesh-card h-auto flex-wrap p-1">
            <TabsTrigger value="hosts" className={TAB_CLASS}>
              Host overrides
            </TabsTrigger>
            <TabsTrigger value="zones" className={TAB_CLASS}>
              Zones
            </TabsTrigger>
            <TabsTrigger value="domains" className={TAB_CLASS}>
              Domain overrides
            </TabsTrigger>
            <TabsTrigger value="settings" className={TAB_CLASS}>
              Settings
            </TabsTrigger>
          </TabsList>
          <TabsContent value="hosts" className="mt-4">
            <HostOverridesSection data={hosts.data} error={hosts.error} retry={() => void hosts.mutate()} />
          </TabsContent>
          <TabsContent value="zones" className="mt-4">
            <ZonesSection data={zones.data} error={zones.error} retry={() => void zones.mutate()} />
          </TabsContent>
          <TabsContent value="domains" className="mt-4">
            <DomainOverridesSection data={domains.data} error={domains.error} retry={() => void domains.mutate()} />
          </TabsContent>
          <TabsContent value="settings" className="mt-4">
            <SettingsSection data={settings.data} error={settings.error} retry={() => void settings.mutate()} />
          </TabsContent>
        </Tabs>
      </div>
    </PageTransition>
  );
}

// ─── Host overrides ────────────────────────────────────

type HostSort = "host" | "domain" | "ips" | "description";

function HostOverridesSection({ data, error, retry }: { data?: HostOverride[]; error?: unknown; retry: () => void }) {
  const editor = useResourceEditor<HostOverride>("dns_host", hostFqdn);
  const [deleting, setDeleting] = useState<HostOverride | null>(null);
  const view = useTableView<HostOverride, HostSort>(
    data,
    (h) => [hostFqdn(h), ...h.ips, h.description ?? "", ...(h.aliases ?? []).map(hostFqdn)].join(" "),
    (h, k) => (k === "ips" ? h.ips[0] : k === "description" ? h.description : h[k]),
    { key: "host", dir: "asc" },
  );

  if (error) return <GatewayLoadError error={error} onRetry={retry} />;

  return (
    <Card className="overflow-hidden">
      <CardHeader className="flex flex-col gap-3 pb-3 md:flex-row md:items-center md:justify-between md:space-y-0">
        <div>
          <CardTitle className="t-h3">Host overrides</CardTitle>
          <CardDescription className="t-small">Names the resolver answers itself (A/AAAA and PTR).</CardDescription>
        </div>
        <div className="flex items-center gap-2">
          <SearchBox value={view.query} onChange={view.setQuery} placeholder="Filter host overrides…" />
          <AddButton label="Add override" testId="add-host-override" onClick={() => editor.openCreate()} />
        </div>
      </CardHeader>
      <CardContent className="p-0">
        <Table wrapperClassName="rounded-none border-x-0 border-b-0" data-testid="host-overrides-table">
          <TableHeader>
            <TableRow className="border-mesh-border-strong hover:bg-transparent">
              <SortHead label="Host" sortKey="host" sort={view.sort} onToggle={view.toggle} />
              <SortHead label="Domain" sortKey="domain" sort={view.sort} onToggle={view.toggle} />
              <SortHead label="IP addresses" sortKey="ips" sort={view.sort} onToggle={view.toggle} />
              <SortHead label="Description" sortKey="description" sort={view.sort} onToggle={view.toggle} />
              <TableHead className="t-micro text-right">Actions</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            {!view.rows ? (
              <TableSkeletonRows cols={5} />
            ) : view.rows.length === 0 ? (
              <TableEmptyRow
                colSpan={5}
                title={view.query ? "No matching overrides" : "No host overrides"}
                description={view.query ? "Change the filter." : "Add one to answer a name locally."}
              />
            ) : (
              view.rows.map((h) => {
                const fqdn = hostFqdn(h);
                return (
                  <TableRow key={fqdn} data-testid={`host-row-${fqdn}`} className="border-mesh-border hover:bg-mesh-surface-2/55">
                    <TableCell className="mono text-mesh-text">{h.host || <span className="text-mesh-text-mute">(apex)</span>}</TableCell>
                    <TableCell className="mono text-mesh-text-dim">{h.domain}</TableCell>
                    <TableCell className="mono text-mesh-text">
                      {h.ips.join(", ")}
                      {(h.aliases?.length ?? 0) > 0 && (
                        <Badge variant="outline" className="ml-2 border-mesh-border text-[10px] text-mesh-text-dim">
                          +{h.aliases!.length} alias{h.aliases!.length > 1 ? "es" : ""}
                        </Badge>
                      )}
                    </TableCell>
                    <TableCell className="text-mesh-text-dim">{h.description || "—"}</TableCell>
                    <TableCell>
                      <RowActions label={fqdn} onEdit={() => editor.openEdit(h)} onDelete={() => setDeleting(h)} />
                    </TableCell>
                  </TableRow>
                );
              })
            )}
          </TableBody>
        </Table>
      </CardContent>
      <HostOverrideSheet editor={editor} existing={data ?? []} />
      <DeleteDialog
        target={deleting ? hostFqdn(deleting) : null}
        title="Delete host override?"
        description={<>The resolver stops answering <span className="mono">{deleting ? hostFqdn(deleting) : ""}</span> locally.</>}
        onCancel={() => setDeleting(null)}
        onDelete={(staged) => {
          const d = deleting;
          setDeleting(null);
          if (d) void editor.remove(d, staged);
        }}
      />
    </Card>
  );
}

function HostOverrideSheet({ editor, existing }: { editor: ReturnType<typeof useResourceEditor<HostOverride>>; existing: HostOverride[] }) {
  const [host, setHost] = useState("");
  const [domain, setDomain] = useState("");
  const [ips, setIps] = useState("");
  const [description, setDescription] = useState("");
  const [errors, setErrors] = useState<FieldErrors>({});

  useEffect(() => {
    if (!editor.open) return;
    const src = editor.original ?? editor.prefill ?? {};
    setHost(src.host ?? "");
    setDomain(src.domain ?? existing[0]?.domain ?? "");
    setIps((src.ips ?? []).join(", "));
    setDescription(src.description ?? "");
    setErrors({});
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [editor.open, editor.original, editor.prefill]);

  // Default the domain of a new override once the list has loaded.
  const defaultDomain = existing[0]?.domain;
  useEffect(() => {
    if (editor.open && editor.mode === "create" && !editor.prefill?.domain && defaultDomain) {
      setDomain((d) => d || defaultDomain);
    }
  }, [editor.open, editor.mode, editor.prefill, defaultDomain]);

  const build = (): HostOverride => ({
    host: host.trim(),
    domain: domain.trim().replace(/\.$/, ""),
    ips: splitList(ips),
    description: description.trim() || null,
    aliases: editor.original?.aliases ?? [],
  });

  const go = (staged: boolean) => {
    const v = build();
    const errs = validateHostOverride(v, existing, editor.original ? hostFqdn(editor.original) : null);
    setErrors(errs);
    if (Object.keys(errs).length) return;
    void editor.submit(v, staged);
  };

  return (
    <EditSheet
      open={editor.open}
      onOpenChange={(o) => !o && editor.close()}
      title={editor.mode === "create" ? "Add host override" : "Edit host override"}
      description="The gateway answers this name with the given addresses."
      testId="host-override-sheet"
    >
      <Field id="ho-host" label="Host" error={errors.host} hint="Leave empty for the domain itself.">
        <Input id="ho-host" value={host} onChange={(e) => setHost(e.target.value)} placeholder="nas" aria-invalid={!!errors.host} />
      </Field>
      <Field id="ho-domain" label="Domain" error={errors.domain}>
        <Input id="ho-domain" value={domain} onChange={(e) => setDomain(e.target.value)} placeholder="home.example" aria-invalid={!!errors.domain} />
      </Field>
      <Field id="ho-ips" label="IP addresses" error={errors.ips} hint="One or more, separated by commas or spaces.">
        <Input id="ho-ips" value={ips} onChange={(e) => setIps(e.target.value)} placeholder="192.0.2.10" aria-invalid={!!errors.ips} />
      </Field>
      <Field id="ho-description" label="Description">
        <Input id="ho-description" value={description} onChange={(e) => setDescription(e.target.value)} />
      </Field>
      {(editor.original?.aliases?.length ?? 0) > 0 && (
        <p className="t-small text-mesh-text-mute">
          Aliases kept as they are: {editor.original!.aliases!.map(hostFqdn).join(", ")}
        </p>
      )}
      <FormError error={editor.error} />
      <SaveFooter saving={editor.saving} onCancel={editor.close} onSave={() => go(false)} onStage={() => go(true)} />
    </EditSheet>
  );
}

// ─── Zones ─────────────────────────────────────────────

const ZONE_KIND_LABEL: Record<DnsZoneKind, string> = {
  redirect: "Redirect zone",
  carve_out: "Transparent carve-out",
  single_name: "Single-name redirect",
};

const ZONE_KIND_HELP: Record<DnsZoneKind, string> = {
  redirect: "The name and every name below it answer with these addresses (e.g. a whole lab domain to an ingress proxy).",
  carve_out: "A name below a redirect zone that resolves on its own: with its addresses when given, upstream otherwise.",
  single_name: "Only this exact name answers with these addresses; other names and record types resolve normally.",
};

type ZoneSort = "name" | "kind" | "ips" | "description";

function ZonesSection({ data, error, retry }: { data?: DnsZonesResponse; error?: unknown; retry: () => void }) {
  const editor = useResourceEditor<DnsZone>("dns_zone", (z) => z.name);
  const [deleting, setDeleting] = useState<DnsZone | null>(null);
  const view = useTableView<DnsZone, ZoneSort>(
    data?.zones,
    (z) => [z.name, ZONE_KIND_LABEL[z.kind], ...z.ips, z.description ?? ""].join(" "),
    (z, k) => (k === "ips" ? z.ips[0] : k === "description" ? z.description : z[k]),
    { key: "name", dir: "asc" },
  );

  if (error) return <GatewayLoadError error={error} onRetry={retry} />;

  return (
    <div className="space-y-4">
      <Card className="overflow-hidden">
        <CardHeader className="flex flex-col gap-3 pb-3 md:flex-row md:items-center md:justify-between md:space-y-0">
          <div>
            <CardTitle className="t-h3">Split-horizon zones</CardTitle>
            <CardDescription className="t-small">Redirect zones, transparent carve-outs and single-name redirects.</CardDescription>
          </div>
          <div className="flex items-center gap-2">
            <SearchBox value={view.query} onChange={view.setQuery} placeholder="Filter zones…" />
            <AddButton label="Add zone" testId="add-zone" onClick={() => editor.openCreate()} />
          </div>
        </CardHeader>
        <CardContent className="p-0">
          <Table wrapperClassName="rounded-none border-x-0 border-b-0" data-testid="zones-table">
            <TableHeader>
              <TableRow className="border-mesh-border-strong hover:bg-transparent">
                <SortHead label="Zone" sortKey="name" sort={view.sort} onToggle={view.toggle} />
                <SortHead label="Type" sortKey="kind" sort={view.sort} onToggle={view.toggle} />
                <SortHead label="Answers with" sortKey="ips" sort={view.sort} onToggle={view.toggle} />
                <SortHead label="Description" sortKey="description" sort={view.sort} onToggle={view.toggle} />
                <TableHead className="t-micro text-right">Actions</TableHead>
              </TableRow>
            </TableHeader>
            <TableBody>
              {!view.rows ? (
                <TableSkeletonRows cols={5} />
              ) : view.rows.length === 0 ? (
                <TableEmptyRow colSpan={5} title={view.query ? "No matching zones" : "No zones"} description="Add a redirect zone to send a whole domain to one address." />
              ) : (
                view.rows.map((z) => (
                  <TableRow key={z.name} data-testid={`zone-row-${z.name}`} className="border-mesh-border hover:bg-mesh-surface-2/55">
                    <TableCell className="mono text-mesh-text">{z.name}</TableCell>
                    <TableCell>
                      <Badge variant="outline" className="rounded-md border-mesh-border text-[11px] text-mesh-accent">
                        {ZONE_KIND_LABEL[z.kind]}
                      </Badge>
                    </TableCell>
                    <TableCell className="mono text-mesh-text">{z.ips.length ? z.ips.join(", ") : <span className="text-mesh-text-mute">upstream</span>}</TableCell>
                    <TableCell className="text-mesh-text-dim">{z.description || "—"}</TableCell>
                    <TableCell>
                      <RowActions label={z.name} onEdit={() => editor.openEdit(z)} onDelete={() => setDeleting(z)} />
                    </TableCell>
                  </TableRow>
                ))
              )}
            </TableBody>
          </Table>
        </CardContent>
      </Card>
      {(data?.custom_options.length ?? 0) > 0 && (
        <Card className="overflow-hidden">
          <CardHeader className="pb-3">
            <CardTitle className="t-h3">Zones from custom options (read-only)</CardTitle>
            <CardDescription className="t-small">Written in the unbound custom options; change them with the gateway CLI.</CardDescription>
          </CardHeader>
          <CardContent className="p-0">
            <Table wrapperClassName="rounded-none border-x-0 border-b-0">
              <TableHeader>
                <TableRow className="border-mesh-border-strong hover:bg-transparent">
                  <TableHead className="t-micro">Zone</TableHead>
                  <TableHead className="t-micro">local-zone type</TableHead>
                </TableRow>
              </TableHeader>
              <TableBody>
                {data!.custom_options.map((z) => (
                  <TableRow key={`${z.name}-${z.type}`} className="border-mesh-border">
                    <TableCell className="mono text-mesh-text">{z.name}</TableCell>
                    <TableCell className="mono text-mesh-text-dim">{z.type}</TableCell>
                  </TableRow>
                ))}
              </TableBody>
            </Table>
          </CardContent>
        </Card>
      )}
      <ZoneSheet editor={editor} existing={data?.zones ?? []} />
      <DeleteDialog
        target={deleting?.name ?? null}
        title="Delete zone?"
        description={<>Names in <span className="mono">{deleting?.name}</span> resolve upstream again.</>}
        onCancel={() => setDeleting(null)}
        onDelete={(staged) => {
          const d = deleting;
          setDeleting(null);
          if (d) void editor.remove(d, staged);
        }}
      />
    </div>
  );
}

function ZoneSheet({ editor, existing }: { editor: ReturnType<typeof useResourceEditor<DnsZone>>; existing: DnsZone[] }) {
  const [name, setName] = useState("");
  const [kind, setKind] = useState<DnsZoneKind>("redirect");
  const [ips, setIps] = useState("");
  const [description, setDescription] = useState("");
  const [errors, setErrors] = useState<FieldErrors>({});

  useEffect(() => {
    if (!editor.open) return;
    const src = editor.original ?? editor.prefill ?? {};
    setName(src.name ?? "");
    setKind(src.kind ?? "redirect");
    setIps((src.ips ?? []).join(", "));
    setDescription(src.description ?? "");
    setErrors({});
  }, [editor.open, editor.original, editor.prefill]);

  const go = (staged: boolean) => {
    const v: DnsZone = { name: name.trim().replace(/\.$/, ""), kind, ips: splitList(ips), description: description.trim() || null };
    const errs = validateZone(v, existing, editor.original?.name ?? null);
    setErrors(errs);
    if (Object.keys(errs).length) return;
    void editor.submit(v, staged);
  };

  return (
    <EditSheet
      open={editor.open}
      onOpenChange={(o) => !o && editor.close()}
      title={editor.mode === "create" ? "Add zone" : "Edit zone"}
      testId="zone-sheet"
    >
      <Field id="zone-name" label="Zone name" error={errors.name}>
        <Input id="zone-name" value={name} onChange={(e) => setName(e.target.value)} placeholder="lab.example" aria-invalid={!!errors.name} />
      </Field>
      <Field id="zone-kind" label="Type" hint={ZONE_KIND_HELP[kind]}>
        <Select value={kind} onValueChange={(v) => setKind(v as DnsZoneKind)}>
          <SelectTrigger id="zone-kind" aria-label="Zone type">
            <SelectValue />
          </SelectTrigger>
          <SelectContent className="border-mesh-border bg-mesh-surface-1 text-mesh-text">
            <SelectItem value="redirect">{ZONE_KIND_LABEL.redirect}</SelectItem>
            <SelectItem value="carve_out">{ZONE_KIND_LABEL.carve_out}</SelectItem>
            <SelectItem value="single_name">{ZONE_KIND_LABEL.single_name}</SelectItem>
          </SelectContent>
        </Select>
      </Field>
      <Field
        id="zone-ips"
        label={kind === "carve_out" ? "IPv4 addresses (optional)" : "IPv4 addresses"}
        error={errors.ips}
        hint={kind === "carve_out" ? "Empty: the name resolves upstream." : "One or more, separated by commas."}
      >
        <Input id="zone-ips" value={ips} onChange={(e) => setIps(e.target.value)} placeholder="192.0.2.20" aria-invalid={!!errors.ips} />
      </Field>
      <Field id="zone-description" label="Description">
        <Input id="zone-description" value={description} onChange={(e) => setDescription(e.target.value)} />
      </Field>
      <FormError error={editor.error} />
      <SaveFooter saving={editor.saving} onCancel={editor.close} onSave={() => go(false)} onStage={() => go(true)} />
    </EditSheet>
  );
}

// ─── Domain overrides ──────────────────────────────────

type DomainSort = "domain" | "servers" | "description";

function DomainOverridesSection({ data, error, retry }: { data?: DomainOverride[]; error?: unknown; retry: () => void }) {
  const editor = useResourceEditor<DomainOverride>("domain_override", (d) => d.domain);
  const [deleting, setDeleting] = useState<DomainOverride | null>(null);
  const view = useTableView<DomainOverride, DomainSort>(
    data,
    (d) => [d.domain, formatServers(d.servers), d.description ?? ""].join(" "),
    (d, k) => (k === "servers" ? d.servers[0]?.ip : k === "description" ? d.description : d.domain),
    { key: "domain", dir: "asc" },
  );

  if (error) return <GatewayLoadError error={error} onRetry={retry} />;

  return (
    <Card className="overflow-hidden">
      <CardHeader className="flex flex-col gap-3 pb-3 md:flex-row md:items-center md:justify-between md:space-y-0">
        <div>
          <CardTitle className="t-h3">Domain overrides</CardTitle>
          <CardDescription className="t-small">Send queries for a domain to other DNS servers (private answers allowed).</CardDescription>
        </div>
        <div className="flex items-center gap-2">
          <SearchBox value={view.query} onChange={view.setQuery} placeholder="Filter domain overrides…" />
          <AddButton label="Add override" testId="add-domain-override" onClick={() => editor.openCreate()} />
        </div>
      </CardHeader>
      <CardContent className="p-0">
        <Table wrapperClassName="rounded-none border-x-0 border-b-0" data-testid="domain-overrides-table">
          <TableHeader>
            <TableRow className="border-mesh-border-strong hover:bg-transparent">
              <SortHead label="Domain" sortKey="domain" sort={view.sort} onToggle={view.toggle} />
              <SortHead label="DNS servers" sortKey="servers" sort={view.sort} onToggle={view.toggle} />
              <SortHead label="Description" sortKey="description" sort={view.sort} onToggle={view.toggle} />
              <TableHead className="t-micro text-right">Actions</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            {!view.rows ? (
              <TableSkeletonRows cols={4} />
            ) : view.rows.length === 0 ? (
              <TableEmptyRow colSpan={4} title={view.query ? "No matching overrides" : "No domain overrides"} />
            ) : (
              view.rows.map((d) => (
                <TableRow key={d.domain} data-testid={`domain-row-${d.domain}`} className="border-mesh-border hover:bg-mesh-surface-2/55">
                  <TableCell className="mono text-mesh-text">{d.domain}</TableCell>
                  <TableCell className="mono text-mesh-text">{formatServers(d.servers)}</TableCell>
                  <TableCell className="text-mesh-text-dim">{d.description || "—"}</TableCell>
                  <TableCell>
                    <RowActions label={d.domain} onEdit={() => editor.openEdit(d)} onDelete={() => setDeleting(d)} />
                  </TableCell>
                </TableRow>
              ))
            )}
          </TableBody>
        </Table>
      </CardContent>
      <DomainOverrideSheet editor={editor} existing={data ?? []} />
      <DeleteDialog
        target={deleting?.domain ?? null}
        title="Delete domain override?"
        description={<>Queries for <span className="mono">{deleting?.domain}</span> go to the normal upstream again.</>}
        onCancel={() => setDeleting(null)}
        onDelete={(staged) => {
          const d = deleting;
          setDeleting(null);
          if (d) void editor.remove(d, staged);
        }}
      />
    </Card>
  );
}

function DomainOverrideSheet({ editor, existing }: { editor: ReturnType<typeof useResourceEditor<DomainOverride>>; existing: DomainOverride[] }) {
  const [domain, setDomain] = useState("");
  const [servers, setServers] = useState("");
  const [description, setDescription] = useState("");
  const [errors, setErrors] = useState<FieldErrors>({});

  useEffect(() => {
    if (!editor.open) return;
    const src = editor.original ?? editor.prefill ?? {};
    setDomain(src.domain ?? "");
    setServers(formatServers(src.servers ?? []));
    setDescription(src.description ?? "");
    setErrors({});
  }, [editor.open, editor.original, editor.prefill]);

  const go = (staged: boolean) => {
    const v: DomainOverride = { domain: domain.trim().replace(/\.$/, ""), servers: parseServers(servers).servers, description: description.trim() || null };
    const errs = validateDomainOverride(v, servers, existing, editor.original?.domain ?? null);
    setErrors(errs);
    if (Object.keys(errs).length) return;
    void editor.submit(v, staged);
  };

  return (
    <EditSheet
      open={editor.open}
      onOpenChange={(o) => !o && editor.close()}
      title={editor.mode === "create" ? "Add domain override" : "Edit domain override"}
      testId="domain-override-sheet"
    >
      <Field id="do-domain" label="Domain" error={errors.domain}>
        <Input id="do-domain" value={domain} onChange={(e) => setDomain(e.target.value)} placeholder="corp.example" aria-invalid={!!errors.domain} />
      </Field>
      <Field id="do-servers" label="DNS servers" error={errors.servers} hint="IPv4 or IPv4@port, separated by commas.">
        <Input id="do-servers" value={servers} onChange={(e) => setServers(e.target.value)} placeholder="192.0.2.53" aria-invalid={!!errors.servers} />
      </Field>
      <Field id="do-description" label="Description">
        <Input id="do-description" value={description} onChange={(e) => setDescription(e.target.value)} />
      </Field>
      <FormError error={editor.error} />
      <SaveFooter saving={editor.saving} onCancel={editor.close} onSave={() => go(false)} onStage={() => go(true)} />
    </EditSheet>
  );
}

// ─── Settings (read-only) ──────────────────────────────

function SettingRow({ label, value }: { label: string; value: React.ReactNode }) {
  return (
    <div className="flex items-center justify-between gap-4 border-b border-mesh-border py-2 last:border-0">
      <span className="text-xs text-mesh-text-dim">{label}</span>
      <span className="text-xs text-mesh-text">{value}</span>
    </div>
  );
}

function OnOff({ on }: { on: boolean }) {
  return <span className={on ? "text-status-online" : "text-mesh-text-mute"}>{on ? "On" : "Off"}</span>;
}

function SettingsSection({ data, error, retry }: { data?: DnsSettings; error?: unknown; retry: () => void }) {
  if (error) return <GatewayLoadError error={error} onRetry={retry} />;
  return (
    <div className="grid gap-4 lg:grid-cols-2">
      <Card>
        <CardHeader className="pb-2">
          <CardTitle className="t-h3">Upstream</CardTitle>
          <CardDescription className="t-small">Read-only here; change with the gateway CLI for now.</CardDescription>
        </CardHeader>
        <CardContent>
          {!data ? (
            <div className="space-y-2">
              {Array.from({ length: 4 }).map((_, i) => (
                <Skeleton key={i} className="h-5 w-full bg-mesh-surface-1" />
              ))}
            </div>
          ) : (
            <>
              <SettingRow label="Forwarding mode" value={<OnOff on={data.forwarding} />} />
              <SettingRow label="DNS over TLS to upstream" value={<OnOff on={data.forward_tls_upstream} />} />
              <SettingRow
                label="Upstream servers"
                value={<span className="mono">{data.upstream_servers.length ? data.upstream_servers.join(", ") : "root servers"}</span>}
              />
            </>
          )}
        </CardContent>
      </Card>
      <Card>
        <CardHeader className="pb-2">
          <CardTitle className="t-h3">Security and registration</CardTitle>
          <CardDescription className="t-small">DNSSEC, rebinding protection and DHCP registration.</CardDescription>
        </CardHeader>
        <CardContent>
          {!data ? (
            <div className="space-y-2">
              {Array.from({ length: 6 }).map((_, i) => (
                <Skeleton key={i} className="h-5 w-full bg-mesh-surface-1" />
              ))}
            </div>
          ) : (
            <>
              <SettingRow label="DNSSEC" value={<OnOff on={data.dnssec} />} />
              <SettingRow label="Harden DNSSEC-stripped" value={<OnOff on={data.harden_dnssec_stripped} />} />
              <SettingRow label="DNS rebinding protection" value={<OnOff on={data.rebind_protection} />} />
              <SettingRow label="Hide identity / version" value={<><OnOff on={data.hide_identity} /> / <OnOff on={data.hide_version} /></>} />
              <SettingRow label="Register DHCP leases" value={<OnOff on={data.register_dhcp} />} />
              <SettingRow label="Register static mappings" value={<OnOff on={data.register_dhcp_static} />} />
              <SettingRow label="Register the gateway itself" value={<OnOff on={data.register_system_host} />} />
              <SettingRow label="System domain zone type" value={<span className="mono">{data.system_domain_local_zone_type}</span>} />
            </>
          )}
        </CardContent>
      </Card>
    </div>
  );
}
