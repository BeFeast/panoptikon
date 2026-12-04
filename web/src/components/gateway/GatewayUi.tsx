"use client";

/** Shared building blocks of the Gateway screens. */

import { useMemo, useState, type ReactNode } from "react";
import useSWR from "swr";
import type { LucideIcon } from "lucide-react";
import { ArrowDown, ArrowUp, ChevronsUpDown, Pencil, Plus, RefreshCw, Search, Trash2, X } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Card } from "@/components/ui/card";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Skeleton } from "@/components/ui/skeleton";
import { TableCell, TableHead, TableRow } from "@/components/ui/table";
import { Sheet, SheetContent, SheetDescription, SheetHeader, SheetTitle } from "@/components/ui/sheet";
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog";
import { ErrorState } from "@/components/ErrorState";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { HelpTooltip } from "@/components/HelpTooltip";
import { gatewayKey, gwFetcher, gwPaths } from "@/lib/gateway/api";
import type { ApiErrorBody } from "@/lib/api";
import type { DesiredState } from "@/lib/gateway/types";
import type { LanInfo } from "@/lib/gateway/validate";
import { RESOURCE_LABEL, type GatewayResource } from "@/lib/gateway/staging";
import { cn } from "@/lib/utils";
import { describeError, useGatewayTx } from "./GatewayTxProvider";

// ─── Page header ───────────────────────────────────────

export function GatewayPageHeader({
  icon: Icon,
  title,
  subtitle,
  help,
  onRefresh,
}: {
  icon: LucideIcon;
  title: string;
  subtitle: string;
  help?: string;
  onRefresh?: () => void;
}) {
  const { confirmTimeout, setConfirmTimeout, canWrite, editLock } = useGatewayTx();
  return (
    <Card className="flex flex-col gap-5 p-4 md:flex-row md:items-center md:justify-between">
      <div className="flex items-center gap-5">
        <div
          className="flex h-12 w-12 items-center justify-center"
          style={{
            borderRadius: "var(--radius-lg)",
            border: "1px solid rgba(96,144,212,0.20)",
            background: "var(--surface-2)",
            color: "#38bdf8",
          }}
        >
          <Icon className="h-6 w-6" />
        </div>
        <div>
          <div className="t-micro">Panoptikon Gateway</div>
          <div className="flex items-center gap-2" style={{ marginTop: 4 }}>
            <h1 className="t-display" style={{ margin: 0 }}>
              {title}
            </h1>
            {help && <HelpTooltip text={help} />}
          </div>
          <p className="t-small" style={{ marginTop: 4 }}>
            {subtitle}
          </p>
        </div>
      </div>
      <div className="flex flex-wrap items-center gap-2">
        {canWrite && (
          <div className="flex items-center gap-2">
            <Label htmlFor="gw-confirm-timeout" className="text-xs text-mesh-text-dim">
              Confirm within
            </Label>
            <Select value={String(confirmTimeout)} onValueChange={(v) => setConfirmTimeout(Number(v))} disabled={!!editLock}>
              <SelectTrigger id="gw-confirm-timeout" className="h-8 w-32">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                <SelectItem value="10">10 seconds</SelectItem>
                <SelectItem value="60">1 minute</SelectItem>
                <SelectItem value="300">5 minutes</SelectItem>
                <SelectItem value="600">10 minutes</SelectItem>
              </SelectContent>
            </Select>
          </div>
        )}
        {onRefresh && (
          <button type="button" className="btn" onClick={onRefresh}>
            <RefreshCw className="h-3 w-3" />
            <span>Refresh</span>
          </button>
        )}
      </div>
    </Card>
  );
}

// ─── Edit-guarded buttons ──────────────────────────────

/**
 * A button that is disabled with an explanatory tooltip while a gateway
 * transaction is pending or the user is read-only.
 */
export function GuardedButton({
  children,
  onClick,
  className,
  ariaLabel,
  variant = "default",
  testId,
}: {
  children: ReactNode;
  onClick: () => void;
  className?: string;
  ariaLabel?: string;
  variant?: "default" | "primary" | "ghost";
  testId?: string;
}) {
  const { editLock } = useGatewayTx();
  const btn = (
    <button
      type="button"
      aria-label={ariaLabel}
      data-testid={testId}
      disabled={editLock !== null}
      onClick={onClick}
      className={cn(
        // pointer-events-none while locked: the wrapping span gets the hover for the tooltip.
        "btn whitespace-nowrap disabled:pointer-events-none disabled:cursor-not-allowed disabled:opacity-50",
        variant === "primary" && "btn-primary",
        variant === "ghost" && "btn-ghost",
        className,
      )}
    >
      {children}
    </button>
  );
  if (!editLock) return btn;
  return (
    <Tooltip>
      <TooltipTrigger asChild>
        <span tabIndex={0} className="inline-flex cursor-not-allowed" data-testid={testId ? `${testId}-locked` : undefined}>
          {btn}
        </span>
      </TooltipTrigger>
      <TooltipContent>{editLock}</TooltipContent>
    </Tooltip>
  );
}

export function AddButton({ label, onClick, testId }: { label: string; onClick: () => void; testId?: string }) {
  return (
    <GuardedButton variant="primary" onClick={onClick} testId={testId}>
      <Plus className="h-3.5 w-3.5" />
      <span>{label}</span>
    </GuardedButton>
  );
}

// ─── Search + sort ─────────────────────────────────────

export function SearchBox({ value, onChange, placeholder }: { value: string; onChange: (v: string) => void; placeholder: string }) {
  return (
    <div className="relative w-full max-w-xs">
      <Search className="absolute left-3 top-1/2 h-4 w-4 -translate-y-1/2 text-mesh-text-mute" />
      <Input placeholder={placeholder} value={value} onChange={(e) => onChange(e.target.value)} className="h-9 pl-10" aria-label={placeholder} />
    </div>
  );
}

export type SortDir = "asc" | "desc";

export interface SortState<K extends string> {
  key: K;
  dir: SortDir;
}

function compareValues(a: unknown, b: unknown): number {
  if (typeof a === "number" && typeof b === "number") return a - b;
  const sa = String(a ?? "");
  const sb = String(b ?? "");
  // IPv4 sorts numerically.
  const ipa = /^\d+\.\d+\.\d+\.\d+$/.test(sa);
  const ipb = /^\d+\.\d+\.\d+\.\d+$/.test(sb);
  if (ipa && ipb) {
    const na = sa.split(".").map(Number);
    const nb = sb.split(".").map(Number);
    for (let i = 0; i < 4; i++) if (na[i] !== nb[i]) return na[i] - nb[i];
    return 0;
  }
  return sa.localeCompare(sb, undefined, { numeric: true, sensitivity: "base" });
}

/** Filter by a free-text query over `text(item)` and sort by `value(item, key)`. */
export function useTableView<T, K extends string>(
  items: T[] | undefined,
  text: (item: T) => string,
  value: (item: T, key: K) => unknown,
  initial: SortState<K>,
) {
  const [query, setQuery] = useState("");
  const [sort, setSort] = useState<SortState<K>>(initial);
  const rows = useMemo(() => {
    if (!items) return undefined;
    const q = query.trim().toLowerCase();
    const filtered = q ? items.filter((i) => text(i).toLowerCase().includes(q)) : items;
    const sorted = [...filtered].sort((a, b) => compareValues(value(a, sort.key), value(b, sort.key)));
    return sort.dir === "asc" ? sorted : sorted.reverse();
  }, [items, query, sort, text, value]);
  const toggle = (key: K) =>
    setSort((s) => (s.key === key ? { key, dir: s.dir === "asc" ? "desc" : "asc" } : { key, dir: "asc" }));
  return { rows, query, setQuery, sort, toggle };
}

export function SortHead<K extends string>({
  label,
  sortKey,
  sort,
  onToggle,
  className,
}: {
  label: string;
  sortKey: K;
  sort: SortState<K>;
  onToggle: (k: K) => void;
  className?: string;
}) {
  const active = sort.key === sortKey;
  const Icon = !active ? ChevronsUpDown : sort.dir === "asc" ? ArrowUp : ArrowDown;
  return (
    <TableHead
      className={cn("t-micro", className)}
      aria-sort={active ? (sort.dir === "asc" ? "ascending" : "descending") : "none"}
    >
      <button
        type="button"
        onClick={() => onToggle(sortKey)}
        className="inline-flex items-center gap-1 hover:text-mesh-text"
      >
        {label}
        <Icon className={cn("h-3 w-3", active ? "text-mesh-accent" : "text-mesh-text-faint")} />
      </button>
    </TableHead>
  );
}

// ─── Form fields ───────────────────────────────────────

export function Field({
  id,
  label,
  error,
  warning,
  hint,
  children,
}: {
  id: string;
  label: string;
  error?: string;
  warning?: string;
  hint?: string;
  children: ReactNode;
}) {
  return (
    <div className="space-y-1.5">
      <Label htmlFor={id} className="text-xs text-mesh-text-dim">
        {label}
      </Label>
      {children}
      {error ? (
        <p id={`${id}-error`} role="alert" data-testid={`${id}-error`} className="text-xs text-status-offline">
          {error}
        </p>
      ) : warning ? (
        <p id={`${id}-warning`} data-testid={`${id}-warning`} className="text-xs text-status-warning">
          {warning}
        </p>
      ) : hint ? (
        <p className="text-xs text-mesh-text-mute">{hint}</p>
      ) : null}
    </div>
  );
}

export function GatewayErrorMessage({ error }: { error: ApiErrorBody | null }) {
  if (!error) return null;
  return (
    <div role="alert" className="space-y-2 rounded-md border border-status-offline/40 p-3 text-sm text-status-offline">
      <p>{error.message}</p>
      {error.details.length > 0 && (
        <ul className="list-disc pl-4">
          {error.details.map((detail, index) => <li key={index}>{detail}</li>)}
        </ul>
      )}
      {error.request_id && <p className="font-mono text-xs">{error.code} · {error.request_id}</p>}
    </div>
  );
}

export function SaveFooter({ onCancel, onSave }: { onCancel: () => void; onSave: () => void }) {
  const { editLock } = useGatewayTx();
  return (
    <div className="space-y-2">
      {editLock && <p className="text-xs text-status-warning">{editLock}</p>}
      <div className="flex justify-end gap-2">
        <Button variant="ghost" onClick={onCancel}>Cancel</Button>
        <Button onClick={onSave} disabled={!!editLock}>Save to draft</Button>
      </div>
    </div>
  );
}

export function StagedChangesPanel() {
  const { staged, unstage, clearStaged, reviewChanges, editLock } = useGatewayTx();
  if (staged.length === 0) return null;
  return (
    <Card className="space-y-3 p-4" data-testid="gw-staged-panel">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h2 className="text-sm font-semibold">
          {staged.length} staged {staged.length === 1 ? "change" : "changes"}
        </h2>
        <div className="flex flex-wrap gap-2">
          <Button variant="outline" size="sm" onClick={clearStaged}>Discard all</Button>
          <GuardedButton variant="primary" onClick={() => void reviewChanges()}>Review changes</GuardedButton>
        </div>
      </div>
      <ul className="space-y-1">
        {staged.map((op) => (
          <li key={op.id} className="flex flex-wrap items-center gap-2 text-sm">
            <span className="capitalize">{op.action === "replace" ? "edit" : op.action}</span>
            <span className="text-mesh-text-dim">{RESOURCE_LABEL[op.resource]}</span>
            <span className="break-all font-mono text-xs">{op.label}</span>
            <Button variant="ghost" size="icon" className="size-8" aria-label={`Discard staged edit for ${op.label}`} onClick={() => unstage(op.id)}>
              <X className="size-4" />
            </Button>
          </li>
        ))}
      </ul>
      {editLock && <p className="text-xs text-mesh-text-dim">{editLock}</p>}
    </Card>
  );
}

// ─── Data hooks ────────────────────────────────────────

/** SWR read of a gateway contract path through the Controller proxy. */
export function useGw<T>(path: string | null, refreshInterval?: number) {
  return useSWR<T>(path ? gatewayKey(path) : null, () => gwFetcher<T>(path!), {
    refreshInterval,
    shouldRetryOnError: false,
  });
}

/** LAN subnet of the gateway (from the desired state), for form validation. */
export function useLan(): LanInfo | null {
  const { data } = useGw<DesiredState>(gwPaths.desiredState);
  return data?.lan ? { address: data.lan.address, prefix: data.lan.prefix } : null;
}

// ─── Editor state (sheet + save / stage / delete) ──────

export interface ResourceEditor<T> {
  open: boolean;
  mode: "create" | "edit";
  original: T | null;
  prefill: Partial<T> | null;
  openCreate: (prefill?: Partial<T>) => void;
  openEdit: (item: T) => void;
  close: () => void;
  submit: (value: T) => void;
  remove: (item: T) => void;
}

export function useResourceEditor<T>(resource: GatewayResource, keyOf: (item: T) => string): ResourceEditor<T> {
  const { stage, editLock } = useGatewayTx();
  const [open, setOpen] = useState(false);
  const [original, setOriginal] = useState<T | null>(null);
  const [prefill, setPrefill] = useState<Partial<T> | null>(null);

  return {
    open,
    mode: original === null ? "create" : "edit",
    original,
    prefill,
    openCreate: (value) => {
      setOriginal(null);
      setPrefill(value ?? null);
      setOpen(true);
    },
    openEdit: (item) => {
      setOriginal(item);
      setPrefill(null);
      setOpen(true);
    },
    close: () => setOpen(false),
    submit: (value) => {
      if (editLock) return;
      stage({
        resource, action: original === null ? "create" : "replace",
        key: original === null ? undefined : keyOf(original),
        original, value, label: keyOf(value),
      });
      setOpen(false);
    },
    remove: (item) => stage({ resource, action: "delete", key: keyOf(item), original: item, label: keyOf(item) }),
  };
}

export function EditSheet({
  open,
  onOpenChange,
  title,
  description,
  children,
  testId,
}: {
  open: boolean;
  onOpenChange: (o: boolean) => void;
  title: string;
  description?: string;
  children: ReactNode;
  testId?: string;
}) {
  return (
    <Sheet open={open} onOpenChange={onOpenChange}>
      <SheetContent side="right" className="w-full overflow-y-auto sm:max-w-md" data-testid={testId}>
        <SheetHeader>
          <SheetTitle>{title}</SheetTitle>
          {description && <SheetDescription>{description}</SheetDescription>}
        </SheetHeader>
        <div className="mt-5 space-y-4">{children}</div>
      </SheetContent>
    </Sheet>
  );
}

export function DeleteDialog({
  target,
  title,
  description,
  onCancel,
  onDelete,
}: {
  target: string | null;
  title: string;
  description: ReactNode;
  onCancel: () => void;
  onDelete: () => void;
}) {
  const { editLock } = useGatewayTx();
  return (
    <AlertDialog open={target !== null} onOpenChange={(o) => !o && onCancel()}>
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>{title}</AlertDialogTitle>
          <AlertDialogDescription>{description}</AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancel>Cancel</AlertDialogCancel>
          <AlertDialogAction disabled={!!editLock} onClick={onDelete}>Stage deletion</AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  );
}

export function TableSkeletonRows({ cols, rows = 4 }: { cols: number; rows?: number }) {
  return (
    <>
      {Array.from({ length: rows }).map((_, i) => (
        <TableRow key={i} className="border-mesh-border-strong">
          {Array.from({ length: cols }).map((_, j) => (
            <TableCell key={j}>
              <Skeleton className="h-4 w-20 bg-mesh-surface-1" />
            </TableCell>
          ))}
        </TableRow>
      ))}
    </>
  );
}

export function RowActions({ label, onEdit, onDelete }: { label: string; onEdit: () => void; onDelete: () => void }) {
  return (
    <div className="flex justify-end gap-1">
      <GuardedButton variant="ghost" className="btn-sm" ariaLabel={`Edit ${label}`} onClick={onEdit}>
        <Pencil className="h-3 w-3" />
      </GuardedButton>
      <GuardedButton variant="ghost" className="btn-sm" ariaLabel={`Delete ${label}`} onClick={onDelete}>
        <Trash2 className="h-3 w-3" />
      </GuardedButton>
    </div>
  );
}

export function GatewayLoadError({ error, onRetry }: { error: unknown; onRetry: () => void }) {
  const details = describeError(error);
  return (
    <div className="space-y-2">
      <ErrorState message={details.message} onRetry={onRetry} />
      {(details.details.length > 0 || details.request_id) && (
        <p className="break-words text-xs text-mesh-text-dim">
          {[...details.details, details.request_id].filter(Boolean).join(" · ")}
        </p>
      )}
    </div>
  );
}
