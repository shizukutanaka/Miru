import { describe, it, expect, vi, afterEach } from "vitest";
import { storageGet, storageSet } from "./storage";
import connectScreenSource from "../components/ConnectScreen.tsx?raw";
import onboardingWizardSource from "../components/OnboardingWizard.tsx?raw";

const original = globalThis.localStorage;

afterEach(() => {
  Object.defineProperty(globalThis, "localStorage", {
    value: original,
    configurable: true,
  });
  vi.restoreAllMocks();
});

function stubStorage(impl: Partial<Storage>) {
  Object.defineProperty(globalThis, "localStorage", {
    value: impl,
    configurable: true,
  });
}

describe("storageGet/storageSet", () => {
  it("round-trips through a working localStorage", () => {
    const backing = new Map<string, string>();
    stubStorage({
      getItem: (k: string) => backing.get(k) ?? null,
      setItem: (k: string, v: string) => void backing.set(k, v),
    } as Storage);
    storageSet("miru.signal", "ws://example");
    expect(storageGet("miru.signal")).toBe("ws://example");
    expect(storageGet("missing")).toBeNull();
  });

  it("returns null instead of throwing when storage access is blocked", () => {
    stubStorage({
      getItem: () => {
        throw new Error("STORAGE_BLOCKED");
      },
      setItem: () => {
        throw new Error("STORAGE_BLOCKED");
      },
    } as unknown as Storage);
    expect(storageGet("miru.signal")).toBeNull();
    expect(() => storageSet("miru.signal", "ws://example")).not.toThrow();
  });
});

describe("guard: components must not touch localStorage directly", () => {
  const components: Array<[string, string]> = [
    ["ConnectScreen.tsx", connectScreenSource],
    ["OnboardingWizard.tsx", onboardingWizardSource],
  ];
  for (const [name, source] of components) {
    it(`${name} routes storage access through lib/storage`, () => {
      expect(source).not.toMatch(/localStorage\./);
      expect(source).toMatch(/from "\.\.\/lib\/storage"/);
    });
  }
});
