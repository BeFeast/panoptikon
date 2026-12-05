import { describe, expect, it } from "vitest";
import {
  classifyIssuer,
  coveringGroup,
  expiryTone,
  groupCertificates,
  isPrivateTld,
  matchesFilter,
  namesNotOnCaddy,
  sanCovers,
} from "@/lib/cert-groups";
import { certificatesFixture, NPM_CERTIFICATES } from "../../e2e/certificates-fixture";

const rows = certificatesFixture().certificates;

describe("cert-groups", () => {
  it("groups by fingerprint and puts failed probes first", () => {
    const g = groupCertificates(rows, NPM_CERTIFICATES);
    expect(g.map((x) => x.subject)).toEqual([
      "No certificate", "nas.lan", "grafana.example.com", "*.example.com", "legacy.example.net",
    ]);
    const wild = g.find((x) => x.key === "fp-wild")!;
    expect(wild.domains).toEqual(["app.example.com", "grafana.example.com"]);
    expect(wild.hosts).toHaveLength(3);
    expect(wild.servedBy).toBe("caddy");
  });

  it("tells NPM from other servers honestly", () => {
    const g = groupCertificates(rows, NPM_CERTIFICATES);
    expect(g.find((x) => x.key === "fp-npm")!.servedBy).toBe("npm");
    expect(g.find((x) => x.key === "fp-npm")!.npmCertId).toBe(20);
    expect(g.find((x) => x.key === "fp-other")!.servedBy).toBe("other");
    // Without the NPM list nothing is claimed to be NPM.
    expect(groupCertificates(rows).find((x) => x.key === "fp-npm")!.servedBy).toBe("other");
  });

  it("classifies issuers", () => {
    expect(classifyIssuer("C=US, O=Let's Encrypt, CN=E6", true, true).label).toBe("Let's Encrypt · ACME DNS-01");
    expect(classifyIssuer("C=US, O=Let's Encrypt, CN=R11", true, false).label).toBe("Let's Encrypt · ACME");
    expect(classifyIssuer("CN=Caddy Local Authority - ECC Intermediate", false, false).kind).toBe("internal");
    expect(classifyIssuer("CN=router", false, false).kind).toBe("untrusted");
    expect(classifyIssuer(null, null, false).kind).toBe("none");
  });

  it("matches wildcards one label deep", () => {
    expect(sanCovers("*.example.com", "a.example.com")).toBe(true);
    expect(sanCovers("*.example.com", "a.b.example.com")).toBe(false);
    expect(sanCovers("*.example.com", "example.com")).toBe(false);
  });

  it("colours expiry by threshold and 30 days", () => {
    expect(expiryTone(-1, 14)).toBe("bad");
    expect(expiryTone(6, 14)).toBe("bad");
    expect(expiryTone(16, 14)).toBe("warn");
    expect(expiryTone(57, 14)).toBe("ok");
    expect(expiryTone(10, 0)).toBe("warn");
    expect(expiryTone(null, 14)).toBe("off");
  });

  it("filters and lookups", () => {
    const g = groupCertificates(rows, NPM_CERTIFICATES);
    expect(g.filter((x) => matchesFilter(x, "expiring", 14)).map((x) => x.key)).toEqual(["fp-int", "fp-npm"]);
    expect(g.filter((x) => matchesFilter(x, "private", 14)).map((x) => x.key)).toEqual(["fp-int"]);
    expect(coveringGroup(g, "new.example.com")?.key).toBe("fp-wild");
    // A probed name prefers the certificate Caddy serves.
    expect(coveringGroup(g, "grafana.example.com")?.key).toBe("fp-wild");
    expect(isPrivateTld("printer.lan")).toBe(true);
    expect(isPrivateTld("app.example.com")).toBe(false);
    expect(namesNotOnCaddy(rows)).toEqual(["grafana.example.com", "legacy.example.net"]);
  });
});
