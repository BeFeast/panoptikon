"use client";

import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useHashTab } from "@/hooks/useHashTab";
import {
  AlertCircle,
  Gauge,
  Loader2,
  Network,
  Pencil,
  Plus,
  RefreshCw,
  Search,
  Trash2,
  TreePine,
} from "lucide-react";
import {
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "@/components/ui/card";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Badge } from "@/components/ui/badge";
import { Skeleton } from "@/components/ui/skeleton";
import {
  Table,
  TableBody,
  TableCell,
  TableEmptyRow,
  TableHead,
  TableHeader,
  TableRow,
} from "@/components/ui/table";
import {
  Dialog,
  DialogContent,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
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
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { PageTransition } from "@/components/PageTransition";
import {
  createMikrotikQueueTree,
  createMikrotikSimpleQueue,
  deleteMikrotikQueueTree,
  deleteMikrotikSimpleQueue,
  fetchMikrotikQueueTree,
  fetchMikrotikSimpleQueues,
  fetchQosSummary,
  updateMikrotikQueueTree,
  updateMikrotikSimpleQueue,
} from "@/lib/api";
import { EntryEdit, newEntry } from "@/lib/mikrotik-edit";
import { cn } from "@/lib/utils";
import type {
  MikrotikQueueTree,
  MikrotikQueueTreeRequest,
  MikrotikSimpleQueue,
  MikrotikSimpleQueueRequest,
  QosSummary,
} from "@/lib/types";
import { toast } from "sonner";

const LIVE_POLL_INTERVAL = 5000;

export default function QosPage() {
  const [summary, setSummary] = useState<QosSummary | null>(null);
  const [mtQueues, setMtQueues] = useState<MikrotikSimpleQueue[] | null>(null);
  const [mtTree, setMtTree] = useState<MikrotikQueueTree[] | null>(null);
  const [search, setSearch] = useState("");
  const [activeTab, setActiveTab] = useHashTab("overview", ["overview", "mikrotik"]);
  const [liveRefresh, setLiveRefresh] = useState(false);
  const liveRef = useRef<ReturnType<typeof setInterval> | null>(null);

  const [showAddMtQueue, setShowAddMtQueue] = useState(false);
  const [editMtQueue, setEditMtQueue] = useState<MikrotikSimpleQueue | null>(null);
  const [pendingDeleteMtQueue, setPendingDeleteMtQueue] =
    useState<MikrotikSimpleQueue | null>(null);

  const [showAddMtTree, setShowAddMtTree] = useState(false);
  const [editMtTree, setEditMtTree] = useState<MikrotikQueueTree | null>(null);
  const [pendingDeleteMtTree, setPendingDeleteMtTree] =
    useState<MikrotikQueueTree | null>(null);

  const load = useCallback(async () => {
    try {
      const s = await fetchQosSummary();
      setSummary(s);
    } catch {
      // best-effort summary
    }
  }, []);

  const loadMtQueues = useCallback(async () => {
    try {
      const [queues, tree] = await Promise.all([
        fetchMikrotikSimpleQueues(),
        fetchMikrotikQueueTree(),
      ]);
      setMtQueues(queues);
      setMtTree(tree);
    } catch {
      setMtQueues([]);
      setMtTree([]);
    }
  }, []);

  useEffect(() => {
    load();
  }, [load]);

  useEffect(() => {
    if (!summary) return;
    if (summary.mikrotik_available) {
      setActiveTab("mikrotik");
    }
  }, [summary]);

  useEffect(() => {
    if (activeTab === "mikrotik") loadMtQueues();
  }, [activeTab, loadMtQueues]);

  // Live polling for real-time rate updates
  useEffect(() => {
    if (liveRefresh && activeTab === "mikrotik") {
      liveRef.current = setInterval(() => {
        loadMtQueues();
      }, LIVE_POLL_INTERVAL);
    }
    return () => {
      if (liveRef.current) {
        clearInterval(liveRef.current);
        liveRef.current = null;
      }
    };
  }, [liveRefresh, activeTab, loadMtQueues]);

  const filteredMtQueues = useMemo(() => {
    if (!mtQueues) return null;
    if (!search.trim()) return mtQueues;
    const q = search.toLowerCase();
    return mtQueues.filter(
      (queue) =>
        queue.name.toLowerCase().includes(q) ||
        queue.target.toLowerCase().includes(q) ||
        (queue.comment ?? "").toLowerCase().includes(q),
    );
  }, [mtQueues, search]);

  const filteredMtTree = useMemo(() => {
    if (!mtTree) return null;
    if (!search.trim()) return mtTree;
    const q = search.toLowerCase();
    return mtTree.filter(
      (t) =>
        t.name.toLowerCase().includes(q) ||
        (t.parent ?? "").toLowerCase().includes(q) ||
        (t.packet_mark ?? "").toLowerCase().includes(q),
    );
  }, [mtTree, search]);

  async function handleDeleteMtQueue() {
    if (!pendingDeleteMtQueue || !pendingDeleteMtQueue.id) return;
    try {
      await deleteMikrotikSimpleQueue(pendingDeleteMtQueue.id);
      setMtQueues((prev) => prev?.filter((q) => q.id !== pendingDeleteMtQueue.id) ?? null);
      toast.success(`Deleted queue '${pendingDeleteMtQueue.name}'`);
      load();
    } catch {
      toast.error("Failed to delete simple queue");
    } finally {
      setPendingDeleteMtQueue(null);
    }
  }

  async function handleDeleteMtTree() {
    if (!pendingDeleteMtTree || !pendingDeleteMtTree.id) return;
    try {
      await deleteMikrotikQueueTree(pendingDeleteMtTree.id);
      setMtTree((prev) => prev?.filter((t) => t.id !== pendingDeleteMtTree.id) ?? null);
      toast.success(`Deleted queue tree entry '${pendingDeleteMtTree.name}'`);
      load();
    } catch {
      toast.error("Failed to delete queue tree entry");
    } finally {
      setPendingDeleteMtTree(null);
    }
  }

  return (
    <PageTransition>
      <div className="space-y-8">
        {/* Page header — Card with eyebrow + display title */}
        <Card className="flex flex-col gap-5 p-4 md:flex-row md:items-center md:justify-between">
          <div className="flex items-center gap-5">
            <div
              className="flex h-12 w-12 items-center justify-center text-mesh-primary"
              style={{
                borderRadius: "var(--radius-lg)",
                border: "1px solid rgba(96,144,212,0.20)",
                background: "var(--surface-2)",
              }}
            >
              <Gauge className="h-6 w-6" />
            </div>
            <div>
              <div className="t-micro">Network operations</div>
              <h1 className="t-display" style={{ margin: "4px 0 0" }}>
                QoS / Traffic Shaping
              </h1>
              <p className="t-small" style={{ marginTop: 4 }}>
                Queue policies, bandwidth limits, and hierarchical shaping.
              </p>
            </div>
          </div>

          <div className="flex items-center gap-2">
            {activeTab === "mikrotik" && (
              <button
                type="button"
                className="btn"
                onClick={() => setLiveRefresh((v) => !v)}
                style={liveRefresh ? { borderColor: "#4ade80", color: "#4ade80" } : undefined}
              >
                <RefreshCw className={cn("h-3 w-3", liveRefresh && "animate-spin")} />
                <span>{liveRefresh ? "Live" : "Auto-refresh"}</span>
              </button>
            )}
            <button
              type="button"
              className="btn"
              onClick={() => {
                load();
                if (activeTab === "mikrotik") loadMtQueues();
              }}
            >
              <RefreshCw className="h-3 w-3" />
              <span>Refresh</span>
            </button>
          </div>
        </Card>

        <section className="grid gap-5 sm:grid-cols-2">
          <SummaryCard
            title="MikroTik Simple Queues"
            value={summary?.mikrotik_simple_queue_count ?? null}
            available={summary?.mikrotik_available ?? null}
            icon={<Network className="h-4 w-4" style={{ color: "#fbbf24" }} />}
            iconBorder="rgba(251,191,36,0.40)"
          />
          <SummaryCard
            title="MikroTik Queue Tree"
            value={summary?.mikrotik_queue_tree_count ?? null}
            available={summary?.mikrotik_available ?? null}
            icon={<TreePine className="h-4 w-4 text-mesh-accent" />}
            iconBorder="rgba(96,144,212,0.40)"
          />
        </section>

        <Tabs value={activeTab} onValueChange={setActiveTab}>
          <TabsList className="h-auto mesh-card p-1">
            <TabsTrigger
              value="overview"
              className="rounded-lg px-4 data-[state=active]:bg-mesh-surface-1 data-[state=active]:text-mesh-text"
            >
              Overview
            </TabsTrigger>

            {summary?.mikrotik_available && (
              <TabsTrigger
                value="mikrotik"
                className="rounded-lg px-4 data-[state=active]:bg-mesh-surface-1 data-[state=active]:text-mesh-text"
              >
                MikroTik Queues
              </TabsTrigger>
            )}
          </TabsList>

          <TabsContent value="overview" className="space-y-4 pt-2">
            <Card className="overflow-hidden">
              <CardHeader>
                <CardTitle className="t-h3">Traffic Shaping Overview</CardTitle>
                <CardDescription className="t-small">
                  Simple queues apply per-target limits, while queue tree entries define
                  hierarchical policy and prioritization.
                </CardDescription>
              </CardHeader>
              <CardContent>
                {summary?.mikrotik_available ? (
                  <div className="grid gap-3 md:grid-cols-2">
                    <div className="mesh-card-2 p-3">
                      <p className="t-micro">Simple queues</p>
                      <p className="t-body" style={{ marginTop: 4 }}>
                        <span style={{ fontWeight: 600, color: "var(--text)" }}>
                          {summary.mikrotik_simple_queue_count}
                        </span>{" "}
                        configured
                      </p>
                    </div>
                    <div className="mesh-card-2 p-3">
                      <p className="t-micro">Queue tree</p>
                      <p className="t-body" style={{ marginTop: 4 }}>
                        <span style={{ fontWeight: 600, color: "var(--text)" }}>
                          {summary.mikrotik_queue_tree_count}
                        </span>{" "}
                        entries
                      </p>
                    </div>
                  </div>
                ) : (
                  <p className="t-small">
                    No router is configured. Configure router credentials in Settings.
                  </p>
                )}
              </CardContent>
            </Card>
          </TabsContent>

          <TabsContent value="mikrotik" className="space-y-4 pt-2">
            <div className="flex flex-col gap-3 md:flex-row md:items-center md:justify-between">
              <div className="relative max-w-md flex-1">
                <Search className="absolute left-3 top-1/2 h-4 w-4 -translate-y-1/2 text-mesh-text-mute" />
                <Input
                  placeholder="Filter by queue name, target, or comment..."
                  value={search}
                  onChange={(e) => setSearch(e.target.value)}
                  className="pl-10"
                />
              </div>

              <div className="flex gap-2">
                <button
                  type="button"
                  className="btn btn-primary"
                  onClick={() => setShowAddMtQueue(true)}
                >
                  <Plus className="h-3 w-3" />
                  <span>Add Queue</span>
                </button>
                <button
                  type="button"
                  className="btn"
                  onClick={() => setShowAddMtTree(true)}
                >
                  <Plus className="h-3 w-3" />
                  <span>Add Tree Entry</span>
                </button>
              </div>
            </div>

            {/* Simple Queues Table */}
            <Card>
              <CardHeader className="pb-3">
                <CardTitle className="t-h3">Simple Queues</CardTitle>
                <CardDescription className="t-small">
                  Per-target bandwidth limits for IPs/subnets.
                </CardDescription>
              </CardHeader>
              <CardContent className="p-0">
                  <Table wrapperClassName="rounded-none border-x-0 border-b-0">
                    <TableHeader>
                      <TableRow className="border-mesh-border-strong hover:bg-transparent">
                        <TableHead className="t-micro">Name</TableHead>
                        <TableHead className="t-micro">Target</TableHead>
                        <TableHead className="t-micro">Max Limit</TableHead>
                        <TableHead className="t-micro">Priority</TableHead>
                        <TableHead className="t-micro">Rate</TableHead>
                        <TableHead className="t-micro">Status</TableHead>
                        <TableHead className="text-right t-micro">Actions</TableHead>
                      </TableRow>
                    </TableHeader>

                    <TableBody>
                      {filteredMtQueues === null ? (
                        Array.from({ length: 3 }).map((_, i) => (
                          <TableRow key={i} className="border-mesh-border-strong">
                            {Array.from({ length: 7 }).map((_, j) => (
                              <TableCell key={j}>
                                <Skeleton className="h-4 w-20 bg-mesh-surface-1" />
                              </TableCell>
                            ))}
                          </TableRow>
                        ))
                      ) : filteredMtQueues.length === 0 ? (
                        <TableEmptyRow
                          colSpan={7}
                          title={search ? "No queues match your filter" : "No simple queues configured"}
                          description={
                            search
                              ? "Clear the filter to show all simple queues."
                              : "Add a queue to define per-target bandwidth limits."
                          }
                        />
                      ) : (
                        filteredMtQueues.map((queue) => (
                          <TableRow
                            key={queue.id ?? queue.name}
                            className="border-mesh-border hover:bg-mesh-surface-2/55"
                          >
                            <TableCell className="text-mesh-text" style={{ fontWeight: 500 }}>
                              {queue.name}
                            </TableCell>
                            <TableCell className="text-mesh-text">{queue.target}</TableCell>
                            <TableCell className="mono tabular text-xs text-mesh-text-dim">{queue.max_limit ?? "—"}</TableCell>
                            <TableCell className="text-mesh-text">{queue.priority ?? "—"}</TableCell>
                            <TableCell className="mono tabular text-xs text-mesh-text-dim">
                              <RateDisplay rate={queue.rate} />
                            </TableCell>
                            <TableCell>
                              <Badge
                                variant="outline"
                                className={cn(
                                  "rounded-md border text-[11px] uppercase",
                                  queue.disabled
                                    ? "border-mesh-border bg-mesh-surface-1 text-mesh-text-mute"
                                    : queue.dynamic
                                      ? "border-[#fbbf24]/30 bg-[#fbbf24]/10 text-[#fbbf24]"
                                      : "border-[#4ade80]/30 bg-[#4ade80]/10 text-[#4ade80]",
                                )}
                              >
                                {queue.disabled ? "disabled" : queue.dynamic ? "dynamic" : "active"}
                              </Badge>
                            </TableCell>
                            <TableCell className="text-right">
                              <div className="flex justify-end gap-1">
                                {!queue.dynamic && queue.id && (
                                  <>
                                    <button
                                      type="button"
                                      className="btn btn-ghost btn-sm"
                                      onClick={() => setEditMtQueue(queue)}
                                      aria-label="Edit queue"
                                    >
                                      <Pencil className="h-3 w-3" />
                                    </button>
                                    <button
                                      type="button"
                                      className="btn btn-ghost btn-sm"
                                      onClick={() => setPendingDeleteMtQueue(queue)}
                                      aria-label="Delete queue"
                                      style={{ color: "#fb7185" }}
                                    >
                                      <Trash2 className="h-3 w-3" />
                                    </button>
                                  </>
                                )}
                              </div>
                            </TableCell>
                          </TableRow>
                        ))
                      )}
                    </TableBody>
                  </Table>
              </CardContent>
            </Card>

            {/* Queue Tree Table */}
            <Card className="overflow-hidden">
              <CardHeader className="pb-3">
                <CardTitle className="t-h3">Queue Tree</CardTitle>
                <CardDescription className="t-small">
                  Hierarchical queue entries for packet-mark based shaping.
                </CardDescription>
              </CardHeader>
              <CardContent className="p-0">
                  <Table wrapperClassName="rounded-none border-x-0 border-b-0">
                    <TableHeader>
                      <TableRow className="border-mesh-border-strong hover:bg-transparent">
                        <TableHead className="t-micro">Name</TableHead>
                        <TableHead className="t-micro">Parent</TableHead>
                        <TableHead className="t-micro">Packet Mark</TableHead>
                        <TableHead className="t-micro">Max Limit</TableHead>
                        <TableHead className="t-micro">Priority</TableHead>
                        <TableHead className="t-micro">Rate</TableHead>
                        <TableHead className="t-micro">Status</TableHead>
                        <TableHead className="text-right t-micro">Actions</TableHead>
                      </TableRow>
                    </TableHeader>

                    <TableBody>
                      {filteredMtTree === null ? (
                        Array.from({ length: 2 }).map((_, i) => (
                          <TableRow key={i} className="border-mesh-border-strong">
                            {Array.from({ length: 8 }).map((_, j) => (
                              <TableCell key={j}>
                                <Skeleton className="h-4 w-20 bg-mesh-surface-1" />
                              </TableCell>
                            ))}
                          </TableRow>
                        ))
                      ) : filteredMtTree.length === 0 ? (
                        <TableEmptyRow
                          colSpan={8}
                          title={search ? "No tree entries match your filter" : "No queue tree entries"}
                          description={
                            search
                              ? "Clear the filter to show all queue tree entries."
                              : "Add a tree entry to shape packet-marked traffic."
                          }
                        />
                      ) : (
                        filteredMtTree.map((entry) => (
                          <TableRow
                            key={entry.id ?? entry.name}
                            className="border-mesh-border hover:bg-mesh-surface-2/55"
                          >
                            <TableCell className="text-mesh-text" style={{ fontWeight: 500 }}>
                              {entry.name}
                            </TableCell>
                            <TableCell className="text-mesh-text">{entry.parent ?? "—"}</TableCell>
                            <TableCell className="text-mesh-text">{entry.packet_mark ?? "—"}</TableCell>
                            <TableCell className="mono tabular text-xs text-mesh-text-dim">{entry.max_limit ?? "—"}</TableCell>
                            <TableCell className="text-mesh-text">{entry.priority ?? "—"}</TableCell>
                            <TableCell className="mono tabular text-xs text-mesh-text-dim">
                              <RateDisplay rate={entry.rate} />
                            </TableCell>
                            <TableCell>
                              <Badge
                                variant="outline"
                                className={cn(
                                  "rounded-md border text-[11px] uppercase",
                                  entry.disabled
                                    ? "border-mesh-border bg-mesh-surface-1 text-mesh-text-mute"
                                    : entry.dynamic
                                      ? "border-[#fbbf24]/30 bg-[#fbbf24]/10 text-[#fbbf24]"
                                      : "border-[#4ade80]/30 bg-[#4ade80]/10 text-[#4ade80]",
                                )}
                              >
                                {entry.disabled ? "disabled" : entry.dynamic ? "dynamic" : "active"}
                              </Badge>
                            </TableCell>
                            <TableCell className="text-right">
                              <div className="flex justify-end gap-1">
                                {!entry.dynamic && entry.id && (
                                  <>
                                    <button
                                      type="button"
                                      className="btn btn-ghost btn-sm"
                                      onClick={() => setEditMtTree(entry)}
                                      aria-label="Edit entry"
                                    >
                                      <Pencil className="h-3 w-3" />
                                    </button>
                                    <button
                                      type="button"
                                      className="btn btn-ghost btn-sm"
                                      onClick={() => setPendingDeleteMtTree(entry)}
                                      aria-label="Delete entry"
                                      style={{ color: "#fb7185" }}
                                    >
                                      <Trash2 className="h-3 w-3" />
                                    </button>
                                  </>
                                )}
                              </div>
                            </TableCell>
                          </TableRow>
                        ))
                      )}
                    </TableBody>
                  </Table>
              </CardContent>
            </Card>
          </TabsContent>
        </Tabs>

        {/* Simple Queue Form Dialog */}
        <MikrotikQueueFormDialog
          open={showAddMtQueue || editMtQueue !== null}
          onOpenChange={(open) => {
            if (!open) {
              setShowAddMtQueue(false);
              setEditMtQueue(null);
            }
          }}
          existing={editMtQueue}
          onSaveFailed={loadMtQueues}
          onSaved={() => {
            setShowAddMtQueue(false);
            setEditMtQueue(null);
            loadMtQueues();
            load();
          }}
        />

        {/* Queue Tree Form Dialog */}
        <QueueTreeFormDialog
          open={showAddMtTree || editMtTree !== null}
          onOpenChange={(open) => {
            if (!open) {
              setShowAddMtTree(false);
              setEditMtTree(null);
            }
          }}
          existing={editMtTree}
          onSaveFailed={loadMtQueues}
          onSaved={() => {
            setShowAddMtTree(false);
            setEditMtTree(null);
            loadMtQueues();
            load();
          }}
        />

        {/* Delete Simple Queue Confirmation */}
        <AlertDialog
          open={pendingDeleteMtQueue !== null}
          onOpenChange={(open) => {
            if (!open) setPendingDeleteMtQueue(null);
          }}
        >
          <AlertDialogContent className="border-mesh-border-strong bg-mesh-surface-1/95">
            <AlertDialogHeader>
              <AlertDialogTitle className="t-h2">Delete Simple Queue</AlertDialogTitle>
              <AlertDialogDescription className="t-small">
                Are you sure you want to delete queue{" "}
                <span style={{ fontWeight: 500, color: "var(--text)" }}>{pendingDeleteMtQueue?.name}</span>?
              </AlertDialogDescription>
            </AlertDialogHeader>
            <AlertDialogFooter>
              <AlertDialogCancel className="btn">Cancel</AlertDialogCancel>
              <AlertDialogAction
                onClick={handleDeleteMtQueue}
                style={{ background: "#fb7185", borderColor: "#fb7185", color: "#ffffff" }}
                className="btn"
              >
                Delete
              </AlertDialogAction>
            </AlertDialogFooter>
          </AlertDialogContent>
        </AlertDialog>

        {/* Delete Queue Tree Confirmation */}
        <AlertDialog
          open={pendingDeleteMtTree !== null}
          onOpenChange={(open) => {
            if (!open) setPendingDeleteMtTree(null);
          }}
        >
          <AlertDialogContent className="border-mesh-border-strong bg-mesh-surface-1/95">
            <AlertDialogHeader>
              <AlertDialogTitle className="t-h2">Delete Queue Tree Entry</AlertDialogTitle>
              <AlertDialogDescription className="t-small">
                Are you sure you want to delete queue tree entry{" "}
                <span style={{ fontWeight: 500, color: "var(--text)" }}>{pendingDeleteMtTree?.name}</span>?
              </AlertDialogDescription>
            </AlertDialogHeader>
            <AlertDialogFooter>
              <AlertDialogCancel className="btn">Cancel</AlertDialogCancel>
              <AlertDialogAction
                onClick={handleDeleteMtTree}
                style={{ background: "#fb7185", borderColor: "#fb7185", color: "#ffffff" }}
                className="btn"
              >
                Delete
              </AlertDialogAction>
            </AlertDialogFooter>
          </AlertDialogContent>
        </AlertDialog>
      </div>
    </PageTransition>
  );
}

// ── Rate Display ──────────────────────────────────────────

function RateDisplay({ rate }: { rate: string | null }) {
  if (!rate || rate === "0/0" || rate === "0") return <span className="text-mesh-text-mute">—</span>;
  return <span className="text-mesh-accent">{rate}</span>;
}

// ── Summary Card ──────────────────────────────────────────

function SummaryCard({
  title,
  value,
  available,
  icon,
  iconBorder,
}: {
  title: string;
  value: number | null;
  available: boolean | null;
  icon: React.ReactNode;
  iconBorder: string;
}) {
  return (
    <Card>
      <CardContent className="flex min-h-[96px] items-center gap-5 p-4">
        <div
          className="flex h-11 w-11 shrink-0 items-center justify-center"
          style={{
            borderRadius: "var(--radius-md)",
            border: `1px solid ${iconBorder}`,
            background: "var(--surface-2)",
          }}
        >
          {icon}
        </div>

        <div className="min-w-0">
          <p className="t-micro">{title}</p>
          {available === null ? (
            <Skeleton className="mt-2 h-6 w-14 bg-mesh-surface-1" />
          ) : available ? (
            <p className="t-h1" style={{ marginTop: 4 }}>
              {value ?? 0}
            </p>
          ) : (
            <p className="t-small" style={{ marginTop: 4 }}>
              Not configured
            </p>
          )}
        </div>
      </CardContent>
    </Card>
  );
}

// ── Simple Queue Form Dialog ──────────────────────────────

function MikrotikQueueFormDialog({
  open,
  onOpenChange,
  existing,
  onSaved,
  onSaveFailed,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  existing: MikrotikSimpleQueue | null;
  onSaved: () => void;
  onSaveFailed: () => void;
}) {
  const isEdit = existing !== null;
  const [name, setName] = useState("");
  const [target, setTarget] = useState("");
  const [maxLimit, setMaxLimit] = useState("");
  const [burstLimit, setBurstLimit] = useState("");
  const [burstThreshold, setBurstThreshold] = useState("");
  const [burstTime, setBurstTime] = useState("");
  const [priority, setPriority] = useState("");
  const [comment, setComment] = useState("");
  const [loading, setLoading] = useState(false);
  const [edit, setEdit] = useState<EntryEdit<MikrotikSimpleQueueRequest> | null>(null);
  const [formError, setFormError] = useState<string | null>(null);

  useEffect(() => {
    if (open) {
      setEdit(null);
      if (existing) {
        setEdit(new EntryEdit<MikrotikSimpleQueueRequest>({
          name: existing.name,
          target: existing.target,
          max_limit: existing.max_limit ?? "",
          burst_limit: existing.burst_limit ?? "",
          burst_threshold: existing.burst_threshold ?? "",
          burst_time: existing.burst_time ?? "",
          priority: existing.priority ?? "",
          comment: existing.comment ?? "",
        }));
        setName(existing.name);
        setTarget(existing.target);
        setMaxLimit(existing.max_limit ?? "");
        setBurstLimit(existing.burst_limit ?? "");
        setBurstThreshold(existing.burst_threshold ?? "");
        setBurstTime(existing.burst_time ?? "");
        setPriority(existing.priority ?? "");
        setComment(existing.comment ?? "");
      } else {
        setName("");
        setTarget("");
        setMaxLimit("");
        setBurstLimit("");
        setBurstThreshold("");
        setBurstTime("");
        setPriority("");
        setComment("");
      }
      setFormError(null);
    }
  }, [open, existing]);

  async function handleSubmit(e: React.FormEvent) {
    e.preventDefault();
    setFormError(null);

    if (!name.trim()) {
      setFormError("Name is required");
      return;
    }
    if (!target.trim()) {
      setFormError("Target IP/subnet is required");
      return;
    }
    if (!maxLimit.trim()) {
      setFormError("Max limit is required (e.g. 10M/10M)");
      return;
    }

    setLoading(true);
    try {
      const form: MikrotikSimpleQueueRequest = {
        name,
        target,
        max_limit: maxLimit,
        burst_limit: burstLimit,
        burst_threshold: burstThreshold,
        burst_time: burstTime,
        priority,
        comment,
      };

      if (edit && existing?.id) {
        const body = edit.changes(form);
        if (!body) {
          toast.info("Nothing was changed.");
          onOpenChange(false);
          return;
        }
        await updateMikrotikSimpleQueue(existing.id, body);
        toast.success(`Updated queue '${name.trim()}'`);
      } else {
        await createMikrotikSimpleQueue(newEntry(form));
        toast.success(`Created queue '${name.trim()}'`);
      }
      onSaved();
    } catch (err) {
      setFormError(err instanceof Error ? err.message : "Failed to save queue");
      if (edit) onSaveFailed();
    } finally {
      setLoading(false);
    }
  }

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="border-mesh-border-strong bg-mesh-surface-1/95 sm:max-w-md">
        <DialogHeader>
          <DialogTitle className="t-h2">{isEdit ? "Edit Simple Queue" : "Add Simple Queue"}</DialogTitle>
        </DialogHeader>

        <form onSubmit={handleSubmit} className="space-y-4">
          <div className="space-y-1.5">
            <Label htmlFor="queue-name" className="t-micro">
              Name
            </Label>
            <Input
              id="queue-name"
              value={name}
              onChange={(e) => setName(e.target.value)}
              placeholder="download-limit-pc"
            />
          </div>

          <div className="space-y-1.5">
            <Label htmlFor="queue-target" className="t-micro">
              Target (IP or subnet)
            </Label>
            <Input
              id="queue-target"
              value={target}
              onChange={(e) => setTarget(e.target.value)}
              placeholder="192.168.1.100/32"
            />
          </div>

          <div className="space-y-1.5">
            <Label htmlFor="queue-max-limit" className="t-micro">
              Max Limit (upload/download)
            </Label>
            <Input
              id="queue-max-limit"
              value={maxLimit}
              onChange={(e) => setMaxLimit(e.target.value)}
              placeholder="10M/10M"
            />
          </div>

          <div className="grid grid-cols-2 gap-3">
            <div className="space-y-1.5">
              <Label className="t-micro">Burst Limit</Label>
              <Input
                value={burstLimit}
                onChange={(e) => setBurstLimit(e.target.value)}
                placeholder="15M/15M"
              />
            </div>
            <div className="space-y-1.5">
              <Label className="t-micro">Burst Threshold</Label>
              <Input
                value={burstThreshold}
                onChange={(e) => setBurstThreshold(e.target.value)}
                placeholder="8M/8M"
              />
            </div>
          </div>

          <div className="grid grid-cols-2 gap-3">
            <div className="space-y-1.5">
              <Label className="t-micro">Burst Time</Label>
              <Input
                value={burstTime}
                onChange={(e) => setBurstTime(e.target.value)}
                placeholder="10s/10s"
              />
            </div>
            <div className="space-y-1.5">
              <Label className="t-micro">Priority</Label>
              <Input
                value={priority}
                onChange={(e) => setPriority(e.target.value)}
                placeholder="8"
              />
            </div>
          </div>

          <div className="space-y-1.5">
            <Label className="t-micro">Comment</Label>
            <Input
              value={comment}
              onChange={(e) => setComment(e.target.value)}
              placeholder="Optional comment"
            />
          </div>

          {formError && (
            <div
              className="flex items-center gap-2 px-3 py-2"
              style={{
                borderRadius: "var(--radius-md)",
                border: "1px solid rgba(251,113,133,0.30)",
                background: "rgba(251,113,133,0.10)",
              }}
            >
              <AlertCircle className="h-4 w-4 shrink-0" style={{ color: "#fb7185" }} />
              <p className="t-small" style={{ color: "#fb7185" }}>{formError}</p>
            </div>
          )}

          <div className="flex justify-end gap-2">
            <button
              type="button"
              className="btn"
              onClick={() => onOpenChange(false)}
            >
              Cancel
            </button>
            <button
              type="submit"
              className="btn btn-primary"
              disabled={loading}
            >
              {loading && <Loader2 className="h-3 w-3 animate-spin" />}
              {isEdit ? "Update" : "Create"}
            </button>
          </div>
        </form>
      </DialogContent>
    </Dialog>
  );
}

// ── Queue Tree Form Dialog ────────────────────────────────

function QueueTreeFormDialog({
  open,
  onOpenChange,
  existing,
  onSaved,
  onSaveFailed,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  existing: MikrotikQueueTree | null;
  onSaved: () => void;
  onSaveFailed: () => void;
}) {
  const isEdit = existing !== null;
  const [name, setName] = useState("");
  const [parent, setParent] = useState("");
  const [packetMark, setPacketMark] = useState("");
  const [priority, setPriority] = useState("");
  const [maxLimit, setMaxLimit] = useState("");
  const [burstLimit, setBurstLimit] = useState("");
  const [burstThreshold, setBurstThreshold] = useState("");
  const [burstTime, setBurstTime] = useState("");
  const [comment, setComment] = useState("");
  const [loading, setLoading] = useState(false);
  const [edit, setEdit] = useState<EntryEdit<MikrotikQueueTreeRequest> | null>(null);
  const [formError, setFormError] = useState<string | null>(null);

  useEffect(() => {
    if (open) {
      setEdit(null);
      if (existing) {
        setEdit(new EntryEdit<MikrotikQueueTreeRequest>({
          name: existing.name,
          parent: existing.parent ?? "",
          packet_mark: existing.packet_mark ?? "",
          priority: existing.priority ?? "",
          max_limit: existing.max_limit ?? "",
          burst_limit: existing.burst_limit ?? "",
          burst_threshold: existing.burst_threshold ?? "",
          burst_time: existing.burst_time ?? "",
          comment: existing.comment ?? "",
        }));
        setName(existing.name);
        setParent(existing.parent ?? "");
        setPacketMark(existing.packet_mark ?? "");
        setPriority(existing.priority ?? "");
        setMaxLimit(existing.max_limit ?? "");
        setBurstLimit(existing.burst_limit ?? "");
        setBurstThreshold(existing.burst_threshold ?? "");
        setBurstTime(existing.burst_time ?? "");
        setComment(existing.comment ?? "");
      } else {
        setName("");
        setParent("global");
        setPacketMark("");
        setPriority("");
        setMaxLimit("");
        setBurstLimit("");
        setBurstThreshold("");
        setBurstTime("");
        setComment("");
      }
      setFormError(null);
    }
  }, [open, existing]);

  async function handleSubmit(e: React.FormEvent) {
    e.preventDefault();
    setFormError(null);

    if (!name.trim()) {
      setFormError("Name is required");
      return;
    }
    if (!parent.trim()) {
      setFormError("Parent is required (e.g. global)");
      return;
    }

    setLoading(true);
    try {
      const form: MikrotikQueueTreeRequest = {
        name,
        parent,
        packet_mark: packetMark,
        priority,
        max_limit: maxLimit,
        burst_limit: burstLimit,
        burst_threshold: burstThreshold,
        burst_time: burstTime,
        comment,
      };

      if (edit && existing?.id) {
        const body = edit.changes(form);
        if (!body) {
          toast.info("Nothing was changed.");
          onOpenChange(false);
          return;
        }
        await updateMikrotikQueueTree(existing.id, body);
        toast.success(`Updated tree entry '${name.trim()}'`);
      } else {
        await createMikrotikQueueTree(newEntry(form));
        toast.success(`Created tree entry '${name.trim()}'`);
      }
      onSaved();
    } catch (err) {
      setFormError(err instanceof Error ? err.message : "Failed to save queue tree entry");
      if (edit) onSaveFailed();
    } finally {
      setLoading(false);
    }
  }

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="border-mesh-border-strong bg-mesh-surface-1/95 sm:max-w-md">
        <DialogHeader>
          <DialogTitle className="t-h2">{isEdit ? "Edit Queue Tree Entry" : "Add Queue Tree Entry"}</DialogTitle>
        </DialogHeader>

        <form onSubmit={handleSubmit} className="space-y-4">
          <div className="space-y-1.5">
            <Label htmlFor="tree-name" className="t-micro">
              Name
            </Label>
            <Input
              id="tree-name"
              value={name}
              onChange={(e) => setName(e.target.value)}
              placeholder="voip-priority"
            />
          </div>

          <div className="space-y-1.5">
            <Label htmlFor="tree-parent" className="t-micro">
              Parent
            </Label>
            <Input
              id="tree-parent"
              value={parent}
              onChange={(e) => setParent(e.target.value)}
              placeholder="global"
            />
          </div>

          <div className="space-y-1.5">
            <Label htmlFor="tree-packet-mark" className="t-micro">
              Packet Mark
            </Label>
            <Input
              id="tree-packet-mark"
              value={packetMark}
              onChange={(e) => setPacketMark(e.target.value)}
              placeholder="voip-mark"
            />
          </div>

          <div className="grid grid-cols-2 gap-3">
            <div className="space-y-1.5">
              <Label className="t-micro">Max Limit</Label>
              <Input
                value={maxLimit}
                onChange={(e) => setMaxLimit(e.target.value)}
                placeholder="10M"
              />
            </div>
            <div className="space-y-1.5">
              <Label className="t-micro">Priority</Label>
              <Input
                value={priority}
                onChange={(e) => setPriority(e.target.value)}
                placeholder="1"
              />
            </div>
          </div>

          <div className="grid grid-cols-2 gap-3">
            <div className="space-y-1.5">
              <Label className="t-micro">Burst Limit</Label>
              <Input
                value={burstLimit}
                onChange={(e) => setBurstLimit(e.target.value)}
                placeholder="15M"
              />
            </div>
            <div className="space-y-1.5">
              <Label className="t-micro">Burst Threshold</Label>
              <Input
                value={burstThreshold}
                onChange={(e) => setBurstThreshold(e.target.value)}
                placeholder="8M"
              />
            </div>
          </div>

          <div className="grid grid-cols-2 gap-3">
            <div className="space-y-1.5">
              <Label className="t-micro">Burst Time</Label>
              <Input
                value={burstTime}
                onChange={(e) => setBurstTime(e.target.value)}
                placeholder="10s"
              />
            </div>
            <div className="space-y-1.5">
              <Label className="t-micro">Comment</Label>
              <Input
                value={comment}
                onChange={(e) => setComment(e.target.value)}
                placeholder="Optional comment"
              />
            </div>
          </div>

          {formError && (
            <div
              className="flex items-center gap-2 px-3 py-2"
              style={{
                borderRadius: "var(--radius-md)",
                border: "1px solid rgba(251,113,133,0.30)",
                background: "rgba(251,113,133,0.10)",
              }}
            >
              <AlertCircle className="h-4 w-4 shrink-0" style={{ color: "#fb7185" }} />
              <p className="t-small" style={{ color: "#fb7185" }}>{formError}</p>
            </div>
          )}

          <div className="flex justify-end gap-2">
            <button
              type="button"
              className="btn"
              onClick={() => onOpenChange(false)}
            >
              Cancel
            </button>
            <button
              type="submit"
              className="btn btn-primary"
              disabled={loading}
            >
              {loading && <Loader2 className="h-3 w-3 animate-spin" />}
              {isEdit ? "Update" : "Create"}
            </button>
          </div>
        </form>
      </DialogContent>
    </Dialog>
  );
}
