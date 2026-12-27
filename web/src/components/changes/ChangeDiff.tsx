"use client";

import { cn } from "@/lib/utils";
import { fieldLabel, formatFieldValue, type FieldChange } from "@/lib/changes";
import { diffParts, escapeUntrustedText, type Part } from "@/lib/gateway/confirm";

/**
 * No ligatures in a diff. The font draws `->` as one arrow, and next to letters
 * from right to left the browser shapes it backwards, so it points the wrong way.
 */
export const PLAIN_GLYPHS = "[font-feature-settings:'calt'_0,'liga'_0]";

/** Text with every value of somebody else in a `<bdi>`, so it cannot reorder what is next to it. */
export function Parts({ parts }: { parts: Part[] }) {
  return parts.map((p, i) => (typeof p === "string" ? p : <bdi key={i}>{p.value}</bdi>));
}

/** Per-field diff: label, old value struck through, → new value. */
export function ChangeFieldsTable({
  fields,
  showHost,
  className,
}: {
  fields: FieldChange[];
  /** Prefix each row with the host (bulk changes). Default: when >1 host. */
  showHost?: boolean;
  className?: string;
}) {
  if (fields.length === 0) {
    return <p className="text-sm text-mesh-text-mute">No changes yet.</p>;
  }
  const multi = showHost ?? new Set(fields.map((f) => f.host)).size > 1;
  return (
    <div data-testid="change-fields" className={cn("grid gap-1.5 text-sm", className)}>
      {fields.map((f, i) => {
        const host = escapeUntrustedText(f.host);
        const label = escapeUntrustedText(fieldLabel(f.field));
        return (
          <div
            key={`${f.host}-${f.field}-${i}`}
            className="grid grid-cols-[minmax(7rem,11rem)_minmax(0,1fr)_auto_minmax(0,1fr)] items-baseline gap-x-3"
          >
            <span className="truncate text-mesh-text-dim" title={multi ? `${host} · ${label}` : undefined}>
              {multi ? (
                <>
                  <bdi className="font-mono text-mesh-text">{host}</bdi>
                  <span className="text-mesh-text-mute"> · {label}</span>
                </>
              ) : (
                label
              )}
            </span>
            <span className="break-all font-mono text-xs text-[color:var(--diff-del)] line-through decoration-1">
              {f.before === null || f.before === undefined ? "—" : escapeUntrustedText(formatFieldValue(f.before))}
            </span>
            <span aria-hidden className="text-mesh-text-mute">→</span>
            <span className="break-all font-mono text-xs text-[color:var(--diff-add)]">{escapeUntrustedText(formatFieldValue(f.after))}</span>
          </div>
        );
      })}
    </div>
  );
}

/** Unified diff with added / removed lines tinted (Caddy JSON). */
export function ChangeJsonDiff({
  diff,
  maxHeight = "22rem",
  className,
  testId = "change-json-diff",
  emptyText = "Caddy routes do not change.",
}: {
  diff: string;
  emptyText?: string;
  maxHeight?: string;
  className?: string;
  testId?: string;
}) {
  if (!diff.trim()) {
    return (
      <p data-testid={testId} className="text-sm text-mesh-text-mute">
        {emptyText}
      </p>
    );
  }
  const lines = escapeUntrustedText(diff).split("\n").filter((l, i) => !(i < 2 && (l.startsWith("---") || l.startsWith("+++"))));
  return (
    <pre
      data-testid={testId}
      dir="ltr"
      className={cn(
        "overflow-auto rounded-md border border-mesh-border bg-mesh-bg py-2 font-mono text-[11px] leading-relaxed",
        PLAIN_GLYPHS,
        className,
      )}
      style={{ maxHeight }}
    >
      {lines.map((line, i) => {
        const add = line.startsWith("+");
        const del = line.startsWith("-");
        const hunk = line.startsWith("@@");
        return (
          <div
            key={i}
            className={cn(
              "whitespace-pre px-3",
              add && "bg-[color:var(--diff-add-bg)] text-[color:var(--diff-add)]",
              del && "bg-[color:var(--diff-del-bg)] text-[color:var(--diff-del)]",
              hunk && "text-mesh-text-mute",
              !add && !del && !hunk && "text-mesh-text-dim",
            )}
          >
            <Parts parts={diffParts(line || " ")} />
          </div>
        );
      })}
    </pre>
  );
}
