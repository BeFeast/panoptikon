"use client";

import type { CSSProperties, ReactNode } from "react";

const LINE = "var(--hairline) solid rgba(96,144,212,0.20)";

const MONO: CSSProperties = {
  font: "400 11.5px var(--font-mono)",
  color: "var(--text-dim)",
  overflowWrap: "anywhere",
};

/** Monospaced cell; "—" when the router reports nothing. */
export function Mono({ children }: { children: ReactNode }) {
  return <span style={MONO}>{children ?? "—"}</span>;
}

export type RouterPanelRow = {
  key: string;
  cells: ReactNode[];
  /** Disabled entries are drawn paler. */
  dim?: boolean;
};

/** What a panel without rows says. */
export function emptyText(
  source: { loading: boolean; error: string | null },
  none: string,
): string {
  if (source.loading) return "Loading…";
  return source.error ? "No data from the router." : none;
}

/** Read-only table of a router page. */
export function RouterPanel({
  id,
  title,
  label,
  grid,
  head,
  rows,
  empty,
}: {
  id: string;
  title: string;
  /** Short summary next to the title, e.g. "9 total · 1 down". */
  label?: string;
  /** `grid-template-columns` of the header and every row. */
  grid: string;
  head: string[];
  rows: RouterPanelRow[];
  /** Shown instead of the table when there are no rows. */
  empty: string;
}) {
  const row: CSSProperties = {
    display: "grid",
    gridTemplateColumns: grid,
    gap: 8,
    padding: "8px 14px",
    alignItems: "center",
    borderTop: LINE,
  };
  return (
    <div className="card" style={{ padding: 0 }} data-testid={`router-panel-${id}`}>
      <div
        style={{
          padding: "10px 14px",
          display: "flex",
          alignItems: "baseline",
          gap: 8,
          flexWrap: "wrap",
        }}
      >
        <h3 className="t-h3">{title}</h3>
        {label && (
          <span
            className="mono"
            style={{ font: "500 11px var(--font-mono)", color: "var(--text-mute)" }}
          >
            {label}
          </span>
        )}
      </div>
      {rows.length === 0 ? (
        <div
          className="t-small"
          style={{ padding: 24, textAlign: "center", color: "var(--text-mute)", borderTop: LINE }}
        >
          {empty}
        </div>
      ) : (
        <div style={{ overflowX: "auto" }}>
          <div style={{ minWidth: 640 }}>
            <div
              style={{
                ...row,
                font: "600 9.5px var(--font-sans)",
                letterSpacing: "0.08em",
                color: "var(--text-mute)",
                textTransform: "uppercase",
              }}
            >
              {head.map((name) => (
                <span key={name}>{name}</span>
              ))}
            </div>
            {rows.map((r) => (
              <div
                key={r.key}
                data-testid="router-panel-row"
                style={{ ...row, font: "400 12.5px var(--font-sans)", opacity: r.dim ? 0.55 : 1 }}
              >
                {r.cells.map((cell, i) => (
                  <span key={head[i]} style={{ minWidth: 0 }}>
                    {cell}
                  </span>
                ))}
              </div>
            ))}
          </div>
        </div>
      )}
    </div>
  );
}
