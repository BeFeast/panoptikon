"use client";

import { useCallback, useEffect, useState } from "react";
import Link from "next/link";
import { useSearchParams, useRouter } from "next/navigation";
import { ArrowLeft, CircuitBoard, Cpu, HardDrive, MemoryStick, Monitor, Radio, Timer } from "lucide-react";
import {
  LineChart,
  Line,
  XAxis,
  YAxis,
  CartesianGrid,
  Tooltip,
  ResponsiveContainer,
} from "recharts";
import { Badge } from "@/components/ui/badge";
import { Skeleton } from "@/components/ui/skeleton";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@/components/ui/table";
import { fetchAgent, fetchAgentReports } from "@/lib/api";
import { EmptyState } from "@/components/EmptyState";
import { ErrorState } from "@/components/ErrorState";
import { RefreshFailedNote } from "@/components/RefreshFailedNote";
import type { Agent, AgentReport } from "@/lib/types";
import { formatBytes, formatPercent, timeAgo } from "@/lib/format";
import { useWsEvent } from "@/lib/ws";

export default function AgentDetailContent() {
  const id = useSearchParams().get("id");
  // The key drops the kept data when the page moves to another agent.
  return <AgentDetail key={id} id={id} />;
}

function AgentDetail({ id }: { id: string | null }) {
  const router = useRouter();

  const [agent, setAgent] = useState<Agent | null>(null);
  const [reports, setReports] = useState<AgentReport[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loadedAt, setLoadedAt] = useState<Date | null>(null);

  const load = useCallback(async () => {
    if (!id) return;
    try {
      const [a, r] = await Promise.all([
        fetchAgent(id),
        fetchAgentReports(id, 100),
      ]);
      setAgent(a);
      setReports(r);
      setLoadedAt(new Date());
      setError(null);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to load agent");
    }
  }, [id]);

  useEffect(() => {
    if (!id) {
      router.replace("/agents");
      return;
    }
    load();
    const interval = setInterval(load, 15_000);
    return () => clearInterval(interval);
  }, [id, load, router]);

  useWsEvent(["agent_report", "agent_online", "agent_offline"], load);

  if (!id) return null;

  // A failed refresh keeps the data on the page; the next load tries again.
  if (error && (!agent || !reports)) {
    return <ErrorState message={error} onRetry={load} />;
  }

  if (!agent || !reports) {
    return (
      <div className="space-y-8">
        <Skeleton className="h-8 w-64" />
        <Skeleton className="h-64 w-full" />
        <Skeleton className="h-64 w-full" />
      </div>
    );
  }

  // Reports come DESC from API, reverse for chronological charts
  const chronological = [...reports].reverse();

  const chartData = chronological.map((r) => {
    const memPercent =
      r.mem_total && r.mem_total > 0 && r.mem_used != null
        ? (r.mem_used / r.mem_total) * 100
        : null;
    return {
      time: new Date(r.reported_at).toLocaleTimeString([], {
        hour: "2-digit",
        minute: "2-digit",
      }),
      cpu: r.cpu_percent,
      ram: memPercent != null ? Math.round(memPercent * 10) / 10 : null,
    };
  });

  return (
    <div className="space-y-8">
      {/* Back link + header */}
      <div>
        <Link
          href="/agents"
          className="inline-flex items-center gap-1 text-sm text-mesh-text-dim hover:text-white transition-colors mb-3"
        >
          <ArrowLeft size={14} />
          Back to Agents
        </Link>
        <div className="flex items-center gap-3">
          <h1 className="t-display text-mesh-text">
            {agent.name ?? agent.id.slice(0, 8)}
          </h1>
          <Badge
            variant="outline"
            className={
              agent.is_online
                ? "border-[#4ade80]/50 text-[#4ade80]"
                : "border-[#fb7185]/50 text-[#fb7185]"
            }
          >
            <span
              className={`mr-1.5 inline-block h-1.5 w-1.5 rounded-full ${
                agent.is_online
                  ? "bg-[#4ade80] ring-2 ring-[#4ade80]/30 status-glow-online"
                  : "bg-[#fb7185] ring-2 ring-[#fb7185]/30 status-glow-offline"
              }`}
            />
            {agent.is_online ? "Online" : "Offline"}
          </Badge>
        </div>
        <p className="text-sm text-mesh-text-mute mt-1">
          Last seen: {agent.last_report_at ? timeAgo(agent.last_report_at) : "Never"}
          {agent.hostname && <> · {agent.hostname}</>}
          {agent.os_name && <> · {agent.os_name} {agent.os_version ?? ""}</>}
        </p>
      </div>

      {error && loadedAt && <RefreshFailedNote loadedAt={loadedAt} />}

      {/* Hardware Info */}
      <HardwareInfoCard agent={agent} />

      {/* Charts */}
      {chartData.length > 0 ? (
        <div className="grid grid-cols-1 lg:grid-cols-2 gap-5">
          {/* CPU Chart */}
          <div className="mesh-card p-4">
            <h2 className="text-sm font-medium text-mesh-text-dim mb-3">CPU Usage %</h2>
            <div className="h-48">
              <ResponsiveContainer width="100%" height="100%">
                <LineChart data={chartData}>
                  <CartesianGrid strokeDasharray="3 3" stroke="rgba(96,144,212,0.20)" />
                  <XAxis
                    dataKey="time"
                    tick={{ fill: "#5d7799", fontSize: 11 }}
                    stroke="rgba(96,144,212,0.20)"
                    interval="preserveStartEnd"
                  />
                  <YAxis
                    domain={[0, 100]}
                    tick={{ fill: "#5d7799", fontSize: 11 }}
                    stroke="rgba(96,144,212,0.20)"
                    width={35}
                  />
                  <Tooltip
                    contentStyle={{
                      backgroundColor: "#091633",
                      border: "1px solid rgba(96,144,212,0.20)",
                      borderRadius: "6px",
                      color: "#e9f0fc",
                      fontSize: "12px",
                    }}
                    formatter={(value: number) => [`${value.toFixed(1)}%`, "CPU"]}
                  />
                  <Line
                    type="monotone"
                    dataKey="cpu"
                    stroke="#38bdf8"
                    strokeWidth={2}
                    dot={false}
                    connectNulls
                    isAnimationActive={false}
                  />
                </LineChart>
              </ResponsiveContainer>
            </div>
          </div>

          {/* RAM Chart */}
          <div className="mesh-card p-4">
            <h2 className="text-sm font-medium text-mesh-text-dim mb-3">RAM Usage %</h2>
            <div className="h-48">
              <ResponsiveContainer width="100%" height="100%">
                <LineChart data={chartData}>
                  <CartesianGrid strokeDasharray="3 3" stroke="rgba(96,144,212,0.20)" />
                  <XAxis
                    dataKey="time"
                    tick={{ fill: "#5d7799", fontSize: 11 }}
                    stroke="rgba(96,144,212,0.20)"
                    interval="preserveStartEnd"
                  />
                  <YAxis
                    domain={[0, 100]}
                    tick={{ fill: "#5d7799", fontSize: 11 }}
                    stroke="rgba(96,144,212,0.20)"
                    width={35}
                  />
                  <Tooltip
                    contentStyle={{
                      backgroundColor: "#091633",
                      border: "1px solid rgba(96,144,212,0.20)",
                      borderRadius: "6px",
                      color: "#e9f0fc",
                      fontSize: "12px",
                    }}
                    formatter={(value: number) => [`${value.toFixed(1)}%`, "RAM"]}
                  />
                  <Line
                    type="monotone"
                    dataKey="ram"
                    stroke="#4ade80"
                    strokeWidth={2}
                    dot={false}
                    connectNulls
                    isAnimationActive={false}
                  />
                </LineChart>
              </ResponsiveContainer>
            </div>
          </div>
        </div>
      ) : (
        <EmptyState
          icon={Radio}
          title="No report data available yet"
          description="This agent has not submitted enough telemetry to draw CPU or RAM history."
        />
      )}

      {/* Reports table */}
      <div className="overflow-hidden mesh-card">
        <div className="px-4 py-3 border-b border-mesh-border">
          <h2 className="text-sm font-medium text-mesh-text-dim">
            Recent Reports ({reports.length})
          </h2>
        </div>
        {reports.length === 0 ? (
          <div className="p-4">
            <EmptyState
              icon={Radio}
              title="No reports yet"
              description="Reports will appear here after the agent checks in."
            />
          </div>
        ) : (
          <Table>
            <TableHeader>
              <TableRow className="border-mesh-border-strong hover:bg-transparent">
                <TableHead className="text-mesh-text-mute">Time</TableHead>
                <TableHead className="text-mesh-text-mute">CPU %</TableHead>
                <TableHead className="text-mesh-text-mute">RAM Used</TableHead>
                <TableHead className="text-mesh-text-mute">RAM Total</TableHead>
              </TableRow>
            </TableHeader>
            <TableBody>
              {reports.map((report) => (
                <TableRow key={report.id} className="border-mesh-border-strong">
                  <TableCell className="text-mesh-text-dim font-mono tabular-nums text-xs">
                    {new Date(report.reported_at).toLocaleString()}
                  </TableCell>
                  <TableCell className="text-white">
                    {report.cpu_percent != null
                      ? formatPercent(report.cpu_percent)
                      : "—"}
                  </TableCell>
                  <TableCell className="text-white">
                    {report.mem_used != null
                      ? formatBytes(report.mem_used)
                      : "—"}
                  </TableCell>
                  <TableCell className="text-white">
                    {report.mem_total != null
                      ? formatBytes(report.mem_total)
                      : "—"}
                  </TableCell>
                </TableRow>
              ))}
            </TableBody>
          </Table>
        )}
      </div>
    </div>
  );
}

// ─── Hardware Info Card ──────────────────────────────────

function formatUptime(seconds: number): string {
  const days = Math.floor(seconds / 86400);
  const hours = Math.floor((seconds % 86400) / 3600);
  const minutes = Math.floor((seconds % 3600) / 60);
  const parts: string[] = [];
  if (days > 0) parts.push(`${days}d`);
  if (hours > 0) parts.push(`${hours}h`);
  parts.push(`${minutes}m`);
  return parts.join(" ");
}

function HardwareInfoCard({ agent }: { agent: Agent }) {
  const hasAny =
    agent.hardware_model ||
    agent.cpu_name ||
    agent.gpu_name ||
    agent.disk_name ||
    agent.uptime_seconds != null ||
    agent.serial_number ||
    agent.motherboard_name ||
    agent.bios_version;

  if (!hasAny) return null;

  const cpuDetail = [
    agent.cpu_name,
    agent.cpu_cores != null || agent.cpu_speed
      ? `(${[agent.cpu_cores != null ? `${agent.cpu_cores} cores` : null, agent.cpu_speed].filter(Boolean).join(" @ ")})`
      : null,
  ]
    .filter(Boolean)
    .join(" ");

  const diskDetail = [
    agent.disk_name,
    agent.disk_size ? `(${agent.disk_size})` : null,
  ]
    .filter(Boolean)
    .join(" ");

  const gpuDetail = [
    agent.gpu_name,
    agent.gpu_vram ? `(${agent.gpu_vram})` : null,
  ]
    .filter(Boolean)
    .join(" ");

  const ramDetail = [
    agent.ram_type,
    agent.ram_speed,
  ]
    .filter(Boolean)
    .join(" @ ");

  const biosDetail = [
    agent.bios_vendor,
    agent.bios_version,
  ]
    .filter(Boolean)
    .join(" ");

  const items: { icon: React.ReactNode; label: string; value: string }[] = [];

  if (agent.hardware_model) {
    items.push({ icon: <Monitor size={14} />, label: "Model", value: agent.hardware_model });
  }
  if (agent.motherboard_name) {
    items.push({ icon: <CircuitBoard size={14} />, label: "Motherboard", value: agent.motherboard_name });
  }
  if (cpuDetail) {
    items.push({ icon: <Cpu size={14} />, label: "CPU", value: cpuDetail });
  }
  if (gpuDetail) {
    items.push({ icon: <Monitor size={14} />, label: "GPU", value: gpuDetail });
  }
  if (ramDetail) {
    items.push({ icon: <MemoryStick size={14} />, label: "RAM Type", value: ramDetail });
  }
  if (diskDetail) {
    items.push({ icon: <HardDrive size={14} />, label: "Disk", value: diskDetail });
  }
  if (biosDetail) {
    items.push({ icon: <CircuitBoard size={14} />, label: "BIOS", value: biosDetail });
  }
  if (agent.uptime_seconds != null) {
    items.push({ icon: <Timer size={14} />, label: "Uptime", value: formatUptime(agent.uptime_seconds) });
  }
  if (agent.serial_number) {
    items.push({ icon: <Monitor size={14} />, label: "Serial", value: agent.serial_number });
  }

  return (
    <div className="mesh-card p-4">
      <h2 className="text-sm font-medium text-mesh-text-dim mb-3">Hardware Info</h2>
      <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-x-6 gap-y-2">
        {items.map((item) => (
          <div key={item.label} className="flex min-w-0 items-start gap-2 text-sm">
            <span className="mt-0.5 text-mesh-text-mute">{item.icon}</span>
            <span className="text-mesh-text-mute shrink-0">{item.label}:</span>
            <span className="text-white truncate" title={item.value}>{item.value}</span>
          </div>
        ))}
      </div>
    </div>
  );
}
