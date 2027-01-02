import { afterEach, expect, it, vi } from "vitest";

const readMetadata = vi.hoisted(() => vi.fn());
vi.mock("node:fs", () => ({ readFileSync: readMetadata }));

afterEach(() => {
  vi.unstubAllEnvs();
  vi.resetModules();
  readMetadata.mockReset();
});

it.each([
  [" v3.0.0 ", "3.0.0"],
  ["v3.0.0-rc.1", "3.0.0-rc.1"],
  ["3.1.2.dev0", "3.1.2-dev"],
  ["v1.0.0.dev1", "1.0.0.dev1"],
  ["local-build", "local-build"],
])("displays the launcher version %s without reading package.json", async (value, expected) => {
  vi.stubEnv("DECEPTICON_VERSION", value);
  expect((await import("./version.js")).CLI_VERSION).toBe(expected);
  expect(readMetadata).not.toHaveBeenCalled();
});

it.each([undefined, "", "  ", "dev", "latest", "0.0.0", "v0.0.0"])(
  "derives the checkout version when the launcher supplies %s",
  async (value) => {
    vi.stubEnv("DECEPTICON_VERSION", value);
    readMetadata.mockReturnValue(" 12.34.56\n");
    expect((await import("./version.js")).CLI_VERSION).toBe("12.34.56-dev");
    expect(readMetadata).toHaveBeenCalledTimes(1);
    expect(readMetadata).toHaveBeenCalledWith(expect.stringMatching(/[\\/]VERSION$/), "utf8");
  },
);

it.each(["", "v1.2.3", "1.2.3-rc", "1.2.3\n4.5.6"])(
  "ignores invalid checkout metadata %s",
  async (value) => {
    vi.stubEnv("DECEPTICON_VERSION", undefined);
    readMetadata.mockReturnValueOnce(value).mockReturnValueOnce('{"version":"1.2.3"}');
    expect((await import("./version.js")).CLI_VERSION).toBe("1.2.3");
  },
);

it.each([
  ['{"version":"1.2.3-dev"}', "1.2.3-dev"],
  ['{"version":"0.0.0"}', "dev"],
  ['{"version":42}', "dev"],
  ["{", "dev"],
  ["{}", "dev"],
])("reads packaged metadata %s without a root VERSION", async (data, expected) => {
  vi.stubEnv("DECEPTICON_VERSION", undefined);
  readMetadata.mockImplementationOnce(() => { throw new Error("missing VERSION"); });
  readMetadata.mockReturnValueOnce(data);
  expect((await import("./version.js")).CLI_VERSION).toBe(expected);
});

it("uses the repository's actual final version in a checkout", async () => {
  vi.stubEnv("DECEPTICON_VERSION", undefined);
  const fs = await vi.importActual<typeof import("node:fs")>("node:fs");
  readMetadata.mockImplementation(fs.readFileSync);
  const base = fs.readFileSync(new URL("../../../../VERSION", import.meta.url), "utf8").trim();
  expect((await import("./version.js")).CLI_VERSION).toBe(base + "-dev");
});
