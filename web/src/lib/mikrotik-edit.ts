/**
 * Write requests of the MikroTik dialogs.
 *
 * The API keeps a field that an update leaves out and removes a field that is
 * sent empty. An update holds only what the user changed: a dialog can be old,
 * and an unchanged value could undo a change that was made elsewhere.
 */

type Fields = Record<string, unknown>;

/** A value of spaces only is a mistake, not a request to remove the value. */
function clean(field: string, value: unknown): unknown {
  if (typeof value !== "string" || value === "") return value;
  const trimmed = value.trim();
  if (!trimmed) throw new Error(`The field "${field.replaceAll("_", " ")}" cannot be only spaces.`);
  return trimmed;
}

/** The body for a new entry. Throws if a value is only spaces. */
export function newEntry<T extends object>(form: T): T {
  return Object.fromEntries(Object.entries(form).map(([field, value]) => [field, clean(field, value)])) as T;
}

/** An open edit dialog of one entry. */
export class EntryEdit<T extends object> {
  private readonly opened: Fields;
  /** A failed save can be applied in part, so these fields stay in every later save. */
  private readonly sent = new Set<string>();

  constructor(opened: T) {
    this.opened = { ...opened } as Fields;
  }

  /** The changed fields, or null without a change. Throws if a changed value is only spaces. */
  changes(form: T): Partial<T> | null {
    const now = form as Fields;
    const body: Fields = {};
    for (const field of new Set([...Object.keys(this.opened), ...Object.keys(now)])) {
      const value = now[field] ?? "";
      if (value !== (this.opened[field] ?? "") || this.sent.has(field)) body[field] = clean(field, value);
    }
    const fields = Object.keys(body);
    fields.forEach((field) => this.sent.add(field));
    return fields.length > 0 ? (body as Partial<T>) : null;
  }
}
