import { AlertCircle } from "lucide-react";

/** Time of day, with the date when it was not today. */
function formatLoadedAt(date: Date): string {
  const time = date.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
  return date.toDateString() === new Date().toDateString()
    ? time
    : `${date.toLocaleDateString([], { month: "short", day: "numeric" })}, ${time}`;
}

/**
 * Says that the last refresh failed and that the page still shows older data.
 * `partial`: only some parts of the page could not be refreshed.
 */
export function RefreshFailedNote({ loadedAt, partial = false }: { loadedAt: Date; partial?: boolean }) {
  return (
    <p
      role="status"
      className="flex items-center gap-2 rounded-md border border-[#fbbf24]/30 bg-[#fbbf24]/10 px-3 py-2 text-sm text-[#fbbf24]"
    >
      <AlertCircle className="h-4 w-4 shrink-0" />
      {partial ? "Could not refresh everything. Some data is from" : "Could not refresh. Showing data from"}{" "}
      {formatLoadedAt(loadedAt)}.
    </p>
  );
}
