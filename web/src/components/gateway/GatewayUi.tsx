"use client";

/** Shared building blocks of the Gateway screens. */

import { useMemo, useState, type ReactNode } from "react";
import useSWR from "swr";
import { toast } from "sonner";
import type { LucideIcon } from "lucide-react";
import { ArrowDown, ArrowUp, ChevronsUpDown, Layers, Loader2, Lock, Pencil, Plus, RefreshCw, Search, Trash2, X } from "lucide-react";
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
import { GatewayApiError, gwFetcher, gwPaths, type GatewayResource } from "@/lib/gateway/api";
import type { DesiredState } from "@/lib/gateway/types";
import type { LanInfo } from "@/lib/gateway/validate";
import { RESOURCE_LABEL } from "@/lib/gateway/staging";
import { cn } from "@/lib/utils";
import { useGatewayTx } from "./GatewayTxProvider";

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
  const { confirmTimeout, setConfirmTimeout, canWrite } = useGatewayTx();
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
        {!canWrite && (
          <span className="t-small inline-flex items-center gap-1.5 rounded-md border border-mesh-border px-2 py-1 text-mesh-text-dim">
            <Lock className="h-3 w-3" /> Read-only
          </span>
        )}
        <div className="flex items-center gap-2">
          <Label htmlFor="gw-confirm-timeout" className="t-small whitespace-nowrap text-mesh-text-dim">
            Auto-rollback after
          </Label>
          <Select value={String(confirmTimeout)} onValueChange={(v) => setConfirmTimeout(Number(v))}>
            <SelectTrigger id="gw-confirm-timeout" className="h-8 w-[96px]" aria-label="Auto-rollback window">
              <SelectValue />
            </SelectTrigger>
            <SelectContent className="border-mesh-border bg-mesh-surface-1 text-mesh-text">
              <SelectItem value="60">1 min</SelectItem>
              <SelectItem value="120">2 min</SelectItem>
              <SelectItem value="300">5 min</SelectItem>
              <SelectItem value="600">10 min</SelectItem>
            </SelectContent>
          </Select>
        </div>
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

export function describeError(e: unknown): { message: string; details: string[] } {
  if (e instanceof GatewayApiError) {
    const prefix =
      e.code === "transaction_pending"
        ? "Another change is waiting for confirm or rollback."
        : e.code === "etag_mismatch"
          ? "The gateway state changed since this page loaded. Reload and try again."
          : e.code === "protected_field"
            ? "This field can only be changed with the gateway CLI."
            : e.code === "store_write_failed"
              ? `${e.message} The gateway already rolled the change back.`
              : e.code === "already_exists"
                ? `${e.message} Edit the existing entry instead.`
            : e.status === 403
              ? "Your role may not change the gateway."
              : e.message;
    return { message: prefix, details: e.details };
  }
  return { message: e instanceof Error ? e.message : String(e), details: [] };
}

export function FormError({ error }: { error: { message: string; details: string[] } | null }) {
  if (!error) return null;
  return (
    <div role="alert" data-testid="gw-form-error" className="rounded-md border border-status-offline/40 bg-mesh-bg p-3 text-xs text-status-offline">
      <p className="font-medium">{error.message}</p>
      {error.details.length > 0 && (
        <ul className="mt-1 list-disc pl-4">
          {error.details.map((d) => (
            <li key={d}>{d}</li>
          ))}
        </ul>
      )}
    </div>
  );
}

/** Save & apply (one transaction now) or Add to batch (staged, applied together later). */
export function SaveFooter({
  saving,
  onCancel,
  onSave,
  onStage,
  saveLabel = "Save & apply",
}: {
  saving: boolean;
  onCancel: () => void;
  onSave: () => void;
  onStage?: () => void;
  saveLabel?: string;
}) {
  const { editLock, busy } = useGatewayTx();
  const locked = editLock !== null && busy !== "write";
  return (
    <div className="flex flex-col gap-2 pt-2">
      {locked && <p className="t-small text-status-warning">{editLock}</p>}
      <div className="flex flex-wrap justify-end gap-2">
        <button type="button" className="btn btn-ghost" onClick={onCancel}>
          Cancel
        </button>
        {onStage && (
          <button type="button" className="btn disabled:cursor-not-allowed disabled:opacity-50" disabled={saving || locked} onClick={onStage}>
            <Layers className="h-3 w-3" />
            Add to batch
          </button>
        )}
        <button
          type="button"
          className="btn btn-primary disabled:cursor-not-allowed disabled:opacity-50"
          disabled={saving || locked}
          onClick={onSave}
        >
          {saving && <Loader2 className="h-3 w-3 animate-spin" />}
          {saveLabel}
        </button>
      </div>
    </div>
  );
}

// ─── Staged batch panel ────────────────────────────────

export function StagedChangesPanel() {
  const { staged, unstage, clearStaged, applyStaged, busy, editLock } = useGatewayTx();
  if (staged.length === 0) return null;
  const locked = editLock !== null && busy !== "apply";
  return (
    <Card className="p-4" data-testid="gw-staged-panel">
      <div className="flex flex-col gap-3 md:flex-row md:items-start md:justify-between">
        <div className="min-w-0">
          <p className="text-sm font-medium text-mesh-text">
            {staged.length} staged {staged.length === 1 ? "change" : "changes"} — not applied yet
          </p>
          <p className="t-small text-mesh-text-dim">
            Apply sends them together as one gateway transaction with one confirm deadline.
          </p>
          <ul className="mt-2 space-y-1">
            {staged.map((op) => (
              <li key={op.id} className="flex items-center gap-2 text-xs text-mesh-text">
                <span
                  className={cn(
                    "rounded px-1.5 py-0.5 text-[10px] uppercase",
                    op.action === "delete"
                      ? "bg-status-offline/15 text-status-offline"
                      : op.action === "create"
                        ? "bg-status-online/15 text-status-online"
                        : "bg-mesh-primary-soft text-mesh-accent",
                  )}
                >
                  {op.action === "replace" ? "edit" : op.action}
                </span>
                <span className="text-mesh-text-dim">{RESOURCE_LABEL[op.resource]}</span>
                <span className="mono truncate">{op.label}</span>
                <button
                  type="button"
                  className="btn btn-ghost btn-sm"
                  aria-label={`Remove staged ${op.label}`}
                  onClick={() => unstage(op.id)}
                >
                  <X className="h-3 w-3" />
                </button>
              </li>
            ))}
          </ul>
        </div>
        <div className="flex shrink-0 gap-2">
          <button type="button" className="btn" onClick={clearStaged} disabled={busy === "apply"}>
            <Trash2 className="h-3 w-3" />
            Discard
          </button>
          <button
            type="button"
            className="btn btn-primary disabled:cursor-not-allowed disabled:opacity-50"
            disabled={locked || busy === "apply"}
            onClick={() => void applyStaged()}
          >
            {busy === "apply" && <Loader2 className="h-3 w-3 animate-spin" />}
            Apply {staged.length} {staged.length === 1 ? "change" : "changes"}
          </button>
        </div>
      </div>
    </Card>
  );
}

// ─── Data hooks ────────────────────────────────────────

/** SWR read of a gateway contract path through the Controller proxy. */
export function useGw<T>(path: string | null, refreshInterval?: number) {
  return useSWR<T>(path ? `gw:${path}` : null, () => gwFetcher<T>(path!), {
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
  saving: boolean;
  error: { message: string; details: string[] } | null;
  openCreate: (prefill?: Partial<T>) => void;
  openEdit: (item: T) => void;
  close: () => void;
  submit: (value: T, staged: boolean) => Promise<void>;
  remove: (item: T, staged: boolean) => Promise<boolean>;
}

export function useResourceEditor<T>(resource: GatewayResource, keyOf: (item: T) => string): ResourceEditor<T> {
  const { write, writeOps, stage } = useGatewayTx();
  const [open, setOpen] = useState(false);
  const [mode, setMode] = useState<"create" | "edit">("create");
  const [original, setOriginal] = useState<T | null>(null);
  const [prefill, setPrefill] = useState<Partial<T> | null>(null);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<{ message: string; details: string[] } | null>(null);
  const noun = RESOURCE_LABEL[resource];

  return {
    open,
    mode,
    original,
    prefill,
    saving,
    error,
    openCreate: (p) => {
      setMode("create");
      setOriginal(null);
      setPrefill(p ?? null);
      setError(null);
      setOpen(true);
    },
    openEdit: (item) => {
      setMode("edit");
      setOriginal(item);
      setPrefill(null);
      setError(null);
      setOpen(true);
    },
    close: () => setOpen(false),
    submit: async (value, staged) => {
      const action = mode === "create" ? "create" : "replace";
      const key = original ? keyOf(original) : undefined;
      const label = keyOf(value);
      if (staged) {
        stage({ resource, action, key, value, label });
        toast.success(`${noun} ${label} added to the batch`);
        setOpen(false);
        return;
      }
      setSaving(true);
      setError(null);
      try {
        const what = `${mode === "create" ? "Add" : "Edit"} ${noun.toLowerCase()} ${label}`;
        if (action === "replace" && key && key.toLowerCase() !== label.toLowerCase()) {
          // The key changed (rename): a fine-grained PUT never renames
          // (`422 key_mismatch`), so send it as one desired-state change.
          await writeOps([{ resource, action, key, value, label }], `${what} (was ${key})`);
        } else {
          await write({ resource, action, key, value }, what);
        }
        setOpen(false);
      } catch (e) {
        setError(describeError(e));
      } finally {
        setSaving(false);
      }
    },
    remove: async (item, staged) => {
      const key = keyOf(item);
      if (staged) {
        stage({ resource, action: "delete", key, label: key });
        toast.success(`Deletion of ${key} added to the batch`);
        return true;
      }
      try {
        await write({ resource, action: "delete", key }, `Delete ${noun.toLowerCase()} ${key}`);
        return true;
      } catch (e) {
        const d = describeError(e);
        toast.error(`${d.message}${d.details.length ? ` — ${d.details.join("; ")}` : ""}`);
        return false;
      }
    },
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
  onDelete: (staged: boolean) => void;
}) {
  return (
    <AlertDialog open={target !== null} onOpenChange={(o) => !o && onCancel()}>
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>{title}</AlertDialogTitle>
          <AlertDialogDescription>{description}</AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancel>Cancel</AlertDialogCancel>
          <button type="button" className="btn" onClick={() => onDelete(true)}>
            <Layers className="h-3 w-3" />
            Add to batch
          </button>
          <AlertDialogAction onClick={() => onDelete(false)}>Delete & apply</AlertDialogAction>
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
  const msg =
    error instanceof GatewayApiError && (error.status === 404 || error.status === 502 || error.status === 503 || error.status === 0)
      ? `${error.message}. Check that the Controller has a gateway configured and that the gateway API is reachable.`
      : error instanceof Error
        ? error.message
        : String(error);
  return <ErrorState message={msg} onRetry={onRetry} />;
}
