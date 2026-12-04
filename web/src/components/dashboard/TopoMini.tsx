"use client";
import type { TopologyGraph } from "@/lib/types";

export interface TopoMiniProps {
  /** Optional live topology — used to build the node ring. */
  topology?: TopologyGraph | null;
}

/** Show discovered devices around the Controller. */
export function TopoMini({ topology }: TopoMiniProps) {
  if (topology && topology.devices.length > 0) {
    const cx = 50;
    const cy = 80;
    const devices = topology.devices.slice(0, 8);
    const ring = devices.map((d, i) => {
      const angle = (i / devices.length) * Math.PI * 2 - Math.PI / 2;
      const radius = 38;
      return {
        x: cx + Math.cos(angle) * radius,
        y: cy + Math.sin(angle) * radius,
        device: d,
      };
    });

    return (
      <svg
        viewBox="0 0 100 160"
        style={{ width: "100%", height: "100%", display: "block" }}
        aria-label="Topology preview"
        role="img"
      >
        {ring.map((n, i) => (
          <line
            key={i}
            x1={cx}
            y1={cy}
            x2={n.x}
            y2={n.y}
            stroke="hsl(var(--border))"
            strokeWidth="0.6"
            opacity={n.device.is_online ? 0.7 : 0.3}
          />
        ))}
        <circle
          cx={cx}
          cy={cy}
          r="7"
          fill="hsl(var(--primary))"
          stroke="hsl(var(--ring))"
          strokeWidth="0.6"
        />
        <text
          x={cx}
          y={cy + 12}
          textAnchor="middle"
          fontSize="3.4"
          fill="hsl(var(--muted-foreground))"
          fontFamily="var(--font-mono)"
        >
          Controller
        </text>
        {ring.map((n, i) => (
          <g key={i}>
            <circle
              cx={n.x}
              cy={n.y}
              r="4"
              fill="hsl(var(--secondary))"
              stroke={
                n.device.is_online
                  ? "hsl(var(--status-online))"
                  : "hsl(var(--status-offline))"
              }
              strokeWidth="0.5"
              opacity={n.device.is_online ? 1 : 0.55}
            />
            <text
              x={n.x}
              y={n.y + 8}
              textAnchor="middle"
              fontSize="3"
              fill="hsl(var(--muted-foreground))"
              fontFamily="var(--font-mono)"
            >
              {(
                n.device.name ||
                n.device.hostname ||
                n.device.ips?.[0] ||
                ""
              ).slice(0, 10)}
            </text>
          </g>
        ))}
      </svg>
    );
  }

  return (
    <p className="p-4 text-sm text-mesh-text-mute">No devices discovered yet.</p>
  );
}
