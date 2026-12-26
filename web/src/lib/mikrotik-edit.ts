/**
 * The value of an optional field in a MikroTik write request.
 *
 * The API keeps a field that the request leaves out and removes a field that
 * is sent empty. So an empty string is sent only for a field that had a value
 * when the dialog opened; a field that was empty before stays out.
 */
export function editedValue(
  value: string | null | undefined,
  original: string | null | undefined,
): string | undefined {
  return value?.trim() || (original ? "" : undefined);
}
