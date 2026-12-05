import { ApiError, apiRequest } from "@/lib/api";

const prefix = "/api/v1/gateway";
const pendingHeader = "x-panoptikon-pending";

export const gwPaths = {
  access: "/access",
  desiredState: "/desired-state",
  dryRun: "/dry-run",
  changes: "/changes",
  dnsHosts: "/dns/hosts",
  dnsZones: "/dns/zones",
  dhcpScope: "/dhcp/scope",
  dhcpReservations: "/dhcp/reservations",
  dhcpLeases: "/dhcp/leases",
  natForwards: "/nat/forwards",
};

export function changePath(id: string) {
  return `${gwPaths.changes}/${encodeURIComponent(id)}`;
}

export const gatewayKey = (path: string) => `${prefix}${path}`;

let pendingListener: ((id: string) => void) | undefined;

export function observeGatewayPending(listener: (id: string) => void) {
  pendingListener = listener;
  return () => {
    if (pendingListener === listener) pendingListener = undefined;
  };
}

export async function gatewayRequest<T>(path: string, options?: RequestInit) {
  let headers: Headers | undefined;
  try {
    const response = await apiRequest<T>(gatewayKey(path), {
      ...options,
      cache: "no-store",
      timeoutMs: options?.method === "POST" ? 95_000 : 15_000,
      requireJson: true,
    });
    headers = response.headers;
    return { ...response, pending: headers.get(pendingHeader) };
  } catch (error) {
    if (error instanceof ApiError) headers = error.headers;
    throw error;
  } finally {
    // Change polling handles its header together with the matching receipt.
    if (!path.startsWith(gwPaths.changes) || options?.method === "POST") {
      const id = headers?.get(pendingHeader);
      if (id) pendingListener?.(id);
    }
  }
}

export async function gwFetcher<T>(path: string): Promise<T> {
  return (await gatewayRequest<T>(path)).data;
}
