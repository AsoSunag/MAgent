import { describe, expect, it } from "vitest";

import { ConfigError, loadConfig } from "../src/config.js";

const env = { BOARD_URL: "http://127.0.0.1:7700", BOARD_TOKEN: "t0ken" };

describe("loadConfig", () => {
  it("reads BOARD_URL and BOARD_TOKEN", () => {
    expect(loadConfig(env, [])).toEqual({ boardUrl: "http://127.0.0.1:7700", boardToken: "t0ken" });
  });

  it("answers help for --help", () => {
    expect(loadConfig({}, ["--help"])).toBe("help");
  });

  it.each([
    [{ BOARD_TOKEN: "t" }, /BOARD_URL is not set/],
    [{ BOARD_URL: "http://x" }, /BOARD_TOKEN is not set/],
    [{ ...env, BOARD_URL: "not a url" }, /not a URL/],
    [{ ...env, BOARD_URL: "file:///tmp/board" }, /http or https/],
    [{ ...env, BOARD_URL: "http://me:secret@127.0.0.1:7700" }, /user name or password/],
  ])("refuses %o", (bad, message) => {
    expect(() => loadConfig(bad, [])).toThrow(message);
    expect(() => loadConfig(bad, [])).toThrow(ConfigError);
  });

  it.each(["ftp://me:secret@127.0.0.1", "me:secret@127.0.0.1:7700", "http://me:secret@[bad"])(
    "does not echo a refused BOARD_URL, which may carry a password: %s",
    (url) => {
      expect(() => loadConfig({ ...env, BOARD_URL: url }, [])).toThrow(ConfigError);
      expect(() => loadConfig({ ...env, BOARD_URL: url }, [])).not.toThrow(/secret/);
    },
  );

  it("refuses an unknown argument", () => {
    expect(() => loadConfig(env, ["--http"])).toThrow(/unknown argument --http/);
  });
});
