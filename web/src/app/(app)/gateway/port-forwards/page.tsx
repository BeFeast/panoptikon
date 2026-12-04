"use client";

import { useEffect, useMemo, useState } from "react";
import { ArrowRightLeft } from "lucide-react";
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "@/components/ui/card";
import { Input } from "@/components/ui/input";
import { Badge } from "@/components/ui/badge";
import { Table, TableBody, TableCell, TableEmptyRow, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { PageTransition } from "@/components/PageTransition";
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
  useLan,
  useResourceEditor,
  useTableView,
} from "@/components/gateway/GatewayUi";
import { gwPaths } from "@/lib/gateway/api";
import type { ForwardProtocol, OutboundNat, PortForward } from "@/lib/gateway/types";
import { forwardId, validatePortForward, type LanInfo } from "@/lib/gateway/validate";

const PROTO_LABEL: Record<ForwardProtocol, string> = { tcp: "TCP", udp: "UDP", "tcp/udp": "TCP+UDP" };

type FwdSort = "protocol" | "external_port" | "target" | "target_port" | "description";

export default function GatewayPortForwardsPage() {
  const forwards = useGw<PortForward[]>(gwPaths.natForwards);
  const outbound = useGw<OutboundNat>(gwPaths.natOutbound);
  const lan = useLan();
  const editor = useResourceEditor<PortForward>("port_forward", forwardId);
  const [deleting, setDeleting] = useState<PortForward | null>(null);
  const view = useTableView<PortForward, FwdSort>(
    forwards.data,
    (f) => [PROTO_LABEL[f.protocol], f.external_port, f.target, f.target_port, f.description ?? ""].join(" "),
    (f, k) => f[k],
    { key: "external_port", dir: "asc" },
  );

  return (
    <PageTransition>
      <div className="space-y-6">
        <GatewayPageHeader
          icon={ArrowRightLeft}
          title="Port Forwards"
          subtitle="Inbound NAT from the WAN address to LAN hosts, and outbound static-port mappings."
          help="Every save is applied at once and rolled back automatically unless you confirm it in the banner."
          onRefresh={() => {
            void forwards.mutate();
            void outbound.mutate();
          }}
        />
        <StagedChangesPanel />
        {forwards.error ? (
          <GatewayLoadError error={forwards.error} onRetry={() => void forwards.mutate()} />
        ) : (
          <Card className="overflow-hidden">
            <CardHeader className="flex flex-col gap-3 pb-3 md:flex-row md:items-center md:justify-between md:space-y-0">
              <div>
                <CardTitle className="t-h3">Port forwards</CardTitle>
                <CardDescription className="t-small">WAN port → LAN host and port. NAT reflection is off.</CardDescription>
              </div>
              <div className="flex items-center gap-2">
                <SearchBox value={view.query} onChange={view.setQuery} placeholder="Filter port forwards…" />
                <AddButton label="Add forward" testId="add-port-forward" onClick={() => editor.openCreate()} />
              </div>
            </CardHeader>
            <CardContent className="p-0">
              <Table wrapperClassName="rounded-none border-x-0 border-b-0" data-testid="port-forwards-table">
                <TableHeader>
                  <TableRow className="border-mesh-border-strong hover:bg-transparent">
                    <SortHead label="Protocol" sortKey="protocol" sort={view.sort} onToggle={view.toggle} />
                    <SortHead label="External port" sortKey="external_port" sort={view.sort} onToggle={view.toggle} />
                    <SortHead label="Target IP" sortKey="target" sort={view.sort} onToggle={view.toggle} />
                    <SortHead label="Target port" sortKey="target_port" sort={view.sort} onToggle={view.toggle} />
                    <SortHead label="Description" sortKey="description" sort={view.sort} onToggle={view.toggle} />
                    <TableHead className="t-micro text-right">Actions</TableHead>
                  </TableRow>
                </TableHeader>
                <TableBody>
                  {!view.rows ? (
                    <TableSkeletonRows cols={6} />
                  ) : view.rows.length === 0 ? (
                    <TableEmptyRow colSpan={6} title={view.query ? "No matching forwards" : "No port forwards"} description="Nothing on the WAN side reaches the LAN." />
                  ) : (
                    view.rows.map((f) => {
                      const id = forwardId(f);
                      return (
                        <TableRow key={id} data-testid={`forward-row-${id}`} className="border-mesh-border hover:bg-mesh-surface-2/55">
                          <TableCell>
                            <Badge variant="outline" className="rounded-md border-mesh-border text-[11px] text-mesh-accent">
                              {PROTO_LABEL[f.protocol]}
                            </Badge>
                          </TableCell>
                          <TableCell className="mono text-mesh-text">{f.external_port}</TableCell>
                          <TableCell className="mono text-mesh-text">{f.target}</TableCell>
                          <TableCell className="mono text-mesh-text">{f.target_port}</TableCell>
                          <TableCell className="text-mesh-text-dim">{f.description || "—"}</TableCell>
                          <TableCell>
                            <RowActions label={`${PROTO_LABEL[f.protocol]} ${f.external_port}`} onEdit={() => editor.openEdit(f)} onDelete={() => setDeleting(f)} />
                          </TableCell>
                        </TableRow>
                      );
                    })
                  )}
                </TableBody>
              </Table>
            </CardContent>
          </Card>
        )}
        <OutboundCard data={outbound.data} error={outbound.error} />
        <PortForwardSheet editor={editor} existing={forwards.data ?? []} lan={lan} />
        <DeleteDialog
          target={deleting ? forwardId(deleting) : null}
          title="Delete port forward?"
          description={
            <>
              {deleting ? `${PROTO_LABEL[deleting.protocol]} ${deleting.external_port}` : ""} stops reaching{" "}
              <span className="mono">{deleting ? `${deleting.target}:${deleting.target_port}` : ""}</span>.
            </>
          }
          onCancel={() => setDeleting(null)}
          onDelete={(staged) => {
            const d = deleting;
            setDeleting(null);
            if (d) void editor.remove(d, staged);
          }}
        />
      </div>
    </PageTransition>
  );
}

function OutboundCard({ data, error }: { data?: OutboundNat; error?: unknown }) {
  const rows = useMemo(() => data?.mappings ?? [], [data]);
  return (
    <Card className="overflow-hidden" data-testid="outbound-nat">
      <CardHeader className="pb-3">
        <CardTitle className="t-h3">Outbound NAT</CardTitle>
        <CardDescription className="t-small">
          {data ? `Mode: ${data.outbound_mode}. ` : ""}Static-port mappings, in rule order (read-only here).
        </CardDescription>
      </CardHeader>
      <CardContent className="p-0">
        {error ? (
          <p className="t-small px-4 pb-4 text-mesh-text-dim">Unavailable: {error instanceof Error ? error.message : String(error)}</p>
        ) : (
          <Table wrapperClassName="rounded-none border-x-0 border-b-0">
            <TableHeader>
              <TableRow className="border-mesh-border-strong hover:bg-transparent">
                <TableHead className="t-micro">#</TableHead>
                <TableHead className="t-micro">Source</TableHead>
                <TableHead className="t-micro">Protocol</TableHead>
                <TableHead className="t-micro">Source port</TableHead>
                <TableHead className="t-micro">Static port</TableHead>
                <TableHead className="t-micro">Description</TableHead>
              </TableRow>
            </TableHeader>
            <TableBody>
              {!data ? (
                <TableSkeletonRows cols={6} rows={2} />
              ) : rows.length === 0 ? (
                <TableEmptyRow colSpan={6} title="No outbound mappings" description="Automatic outbound NAT for the LAN." />
              ) : (
                rows.map((m, i) => (
                  <TableRow key={i} className="border-mesh-border">
                    <TableCell className="text-mesh-text-mute">{i + 1}</TableCell>
                    <TableCell className="mono text-mesh-text">{m.source}</TableCell>
                    <TableCell className="text-mesh-text">{m.protocol ? m.protocol.toUpperCase() : "any"}</TableCell>
                    <TableCell className="mono text-mesh-text">{m.source_port ?? "any"}</TableCell>
                    <TableCell className={m.static_port ? "text-status-online" : "text-mesh-text-mute"}>{m.static_port ? "Yes" : "No"}</TableCell>
                    <TableCell className="text-mesh-text-dim">{m.description || "—"}</TableCell>
                  </TableRow>
                ))
              )}
            </TableBody>
          </Table>
        )}
      </CardContent>
    </Card>
  );
}

function PortForwardSheet({
  editor,
  existing,
  lan,
}: {
  editor: ReturnType<typeof useResourceEditor<PortForward>>;
  existing: PortForward[];
  lan: LanInfo | null;
}) {
  const [protocol, setProtocol] = useState<ForwardProtocol>("tcp");
  const [ext, setExt] = useState("");
  const [target, setTarget] = useState("");
  const [targetPort, setTargetPort] = useState("");
  const [targetPortEdited, setTargetPortEdited] = useState(false);
  const [description, setDescription] = useState("");
  const [touched, setTouched] = useState(false);

  useEffect(() => {
    if (!editor.open) return;
    const src = editor.original ?? editor.prefill ?? {};
    setProtocol(src.protocol ?? "tcp");
    setExt(src.external_port ? String(src.external_port) : "");
    setTarget(src.target ?? "");
    setTargetPort(src.target_port ? String(src.target_port) : "");
    setTargetPortEdited(!!editor.original);
    setDescription(src.description ?? "");
    setTouched(false);
  }, [editor.open, editor.original, editor.prefill]);

  const { errors, warnings } = validatePortForward(
    { protocol, external_port: ext.trim(), target: target.trim(), target_port: targetPort.trim() },
    existing,
    editor.original ? forwardId(editor.original) : null,
    lan,
  );
  const shown = touched ? errors : {};

  const go = (staged: boolean) => {
    setTouched(true);
    if (Object.keys(errors).length) return;
    void editor.submit(
      {
        protocol,
        external_port: Number(ext),
        target: target.trim(),
        target_port: Number(targetPort),
        description: description.trim() || null,
      },
      staged,
    );
  };

  return (
    <EditSheet
      open={editor.open}
      onOpenChange={(o) => !o && editor.close()}
      title={editor.mode === "create" ? "Add port forward" : "Edit port forward"}
      description="Traffic to this port on the WAN address goes to the LAN target."
      testId="port-forward-sheet"
    >
      <Field id="pf-protocol" label="Protocol">
        <Select value={protocol} onValueChange={(v) => setProtocol(v as ForwardProtocol)}>
          <SelectTrigger id="pf-protocol" aria-label="Protocol">
            <SelectValue />
          </SelectTrigger>
          <SelectContent className="border-mesh-border bg-mesh-surface-1 text-mesh-text">
            <SelectItem value="tcp">TCP</SelectItem>
            <SelectItem value="udp">UDP</SelectItem>
            <SelectItem value="tcp/udp">TCP+UDP</SelectItem>
          </SelectContent>
        </Select>
      </Field>
      <Field id="pf-ext" label="External port" error={shown.external_port}>
        <Input
          id="pf-ext"
          inputMode="numeric"
          value={ext}
          onChange={(e) => {
            setExt(e.target.value);
            if (!targetPortEdited) setTargetPort(e.target.value);
          }}
          placeholder="443"
          aria-invalid={!!shown.external_port}
        />
      </Field>
      <Field id="pf-target" label="Target IP" error={shown.target} warning={warnings.target}>
        <Input id="pf-target" value={target} onChange={(e) => setTarget(e.target.value)} placeholder="192.0.2.30" aria-invalid={!!shown.target} />
      </Field>
      <Field id="pf-target-port" label="Target port" error={shown.target_port} hint="Defaults to the external port.">
        <Input
          id="pf-target-port"
          inputMode="numeric"
          value={targetPort}
          onChange={(e) => {
            setTargetPort(e.target.value);
            setTargetPortEdited(true);
          }}
          aria-invalid={!!shown.target_port}
        />
      </Field>
      <Field id="pf-description" label="Description">
        <Input id="pf-description" value={description} onChange={(e) => setDescription(e.target.value)} />
      </Field>
      <FormError error={editor.error} />
      <SaveFooter saving={editor.saving} onCancel={editor.close} onSave={() => go(false)} onStage={() => go(true)} />
    </EditSheet>
  );
}
