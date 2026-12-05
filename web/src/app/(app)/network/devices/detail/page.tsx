"use client";

import { Suspense } from "react";
import { useSearchParams } from "next/navigation";
import { Skeleton } from "@/components/ui/skeleton";
import { DeviceDetail } from "@/components/catalog/DeviceDetail";

export default function DevicePage() {
  return (
    <Suspense fallback={<Skeleton className="h-64 w-full" />}>
      <DeviceRoute />
    </Suspense>
  );
}

function DeviceRoute() {
  const id = useSearchParams().get("id") ?? "";
  return <DeviceDetail key={id} id={id} />;
}
