/**
 * Write choices (filters, tabs) to the query of the current address. `null`
 * removes a parameter; the others stay.
 *
 * The address changes at once, and the next choice starts from it. A router
 * navigation would end later: a reload or a second choice before that would
 * lose this one. `useSearchParams` follows the change. The history entry is
 * replaced, so Back leaves the page.
 */
export function setAddressParams(changes: Record<string, string | null>): void {
  const next = new URLSearchParams(window.location.search);
  for (const [key, value] of Object.entries(changes)) {
    if (value === null) next.delete(key);
    else next.set(key, value);
  }
  const qs = next.toString();
  window.history.replaceState(null, "", `${window.location.pathname}${qs ? `?${qs}` : ""}`);
}
