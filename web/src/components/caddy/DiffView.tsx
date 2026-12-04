"use client";

/** Unified diff with +/- line colouring. Read-only, monospace, scrollable. */
export function DiffView({
  diff,
  maxHeight = "24rem",
  testId,
}: {
  diff: string;
  maxHeight?: string;
  testId?: string;
}) {
  const lines = diff.split("\n");
  return (
    <pre
      data-testid={testId}
      className="mesh-card-2 overflow-auto rounded-md p-3 font-mono text-[11px] leading-relaxed"
      style={{ maxHeight }}
    >
      {lines.map((line, i) => {
        let cls = "text-mesh-text-dim";
        if (line.startsWith("+++") || line.startsWith("---")) {
          cls = "text-mesh-text-mute";
        } else if (line.startsWith("@@")) {
          cls = "text-mesh-primary";
        } else if (line.startsWith("+")) {
          cls = "text-[#4ade80]";
        } else if (line.startsWith("-")) {
          cls = "text-[#fb7185]";
        }
        return (
          <div key={i} className={cls}>
            {line || " "}
          </div>
        );
      })}
    </pre>
  );
}
