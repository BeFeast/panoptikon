/** Pretty JSON for diffing; empty string for a missing value. */
export function prettyJson(v: unknown): string {
  if (v === null || v === undefined) return "";
  return JSON.stringify(v, null, 2);
}

/**
 * Line diff (LCS) rendered as unified-diff lines ("+", "-", " " prefixes)
 * that `DiffView` colours. Returns "" when nothing changed.
 */
export function lineDiff(before: string, after: string): string {
  const a = before ? before.split("\n") : [];
  const b = after ? after.split("\n") : [];
  const n = a.length;
  const m = b.length;
  const t = Array.from({ length: n + 1 }, () => new Int32Array(m + 1));
  for (let i = n - 1; i >= 0; i--) {
    for (let j = m - 1; j >= 0; j--) {
      t[i][j] = a[i] === b[j] ? t[i + 1][j + 1] + 1 : Math.max(t[i + 1][j], t[i][j + 1]);
    }
  }
  const out: string[] = [];
  let i = 0;
  let j = 0;
  let changed = false;
  while (i < n && j < m) {
    if (a[i] === b[j]) {
      out.push(`  ${a[i]}`);
      i++;
      j++;
    } else if (t[i + 1][j] >= t[i][j + 1]) {
      out.push(`- ${a[i++]}`);
      changed = true;
    } else {
      out.push(`+ ${b[j++]}`);
      changed = true;
    }
  }
  while (i < n) {
    out.push(`- ${a[i++]}`);
    changed = true;
  }
  while (j < m) {
    out.push(`+ ${b[j++]}`);
    changed = true;
  }
  return changed ? out.join("\n") : "";
}
