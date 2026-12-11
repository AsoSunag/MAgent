import { describe, expect, it } from "vitest";

import { ConfigError, loadConfig } from "../src/config.js";

const env = { BOARD_URL: "http://127.0.0.1:7700", BOARD_TOKEN: "t0ken" };

describe("loadConfig", () => {
  it("reads BOARD_URL and BOARD_TOKEN", () => {
    expect(loadConfig(env, [])).toEqual({
      transport: "stdio",
      boardUrl: "http://127.0.0.1:7700",
      boardToken: "t0ken",
      idleMs: 60 * 60_000,
    });
  });

  it("takes --idle-minutes over stdio too", () => {
    expect(loadConfig(env, ["--idle-minutes", "15"])).toMatchObject({ transport: "stdio", idleMs: 15 * 60_000 });
    expect(() => loadConfig(env, ["--idle-minutes", "0"])).toThrow(/--idle-minutes must be a whole number/);
  });

  it("answers help for --help", () => {
    expect(loadConfig({}, ["--help"])).toBe("help");
  });

  it.each([
    [{ BOARD_TOKEN: "t" }, /BOARD_URL is not set/],
    [{ BOARD_URL: "http://127.0.0.1:7700" }, /BOARD_TOKEN is not set/],
    [{ ...env, BOARD_URL: "http://192.168.1.20:7700" }, /refusing plain http:\/\/ to 192.168.1.20/],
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
    expect(() => loadConfig(env, ["--stdio"])).toThrow(/unknown argument --stdio/);
  });
});

describe("loadConfig --http", () => {
  const board = { BOARD_URL: "http://127.0.0.1:7700" };

  it("listens on 127.0.0.1:7800 by default, with no token of its own", () => {
    expect(loadConfig(board, ["--http"])).toEqual({
      transport: "http",
      boardUrl: "http://127.0.0.1:7700",
      host: "127.0.0.1",
      port: 7800,
      allowedOrigins: [],
      idleMs: 60 * 60_000,
    });
  });

  it("reads --host, --port, --allow-origin and --idle-minutes", () => {
    expect(
      loadConfig(board, [
        "--http",
        "--host",
        "0.0.0.0",
        "--port",
        "0",
        "--allow-origin",
        "http://localhost:6274",
        "--allow-origin",
        "https://inspector.example/",
        "--idle-minutes",
        "5",
      ]),
    ).toEqual({
      transport: "http",
      boardUrl: "http://127.0.0.1:7700",
      host: "0.0.0.0",
      port: 0,
      allowedOrigins: ["http://localhost:6274", "https://inspector.example"],
      idleMs: 5 * 60_000,
    });
  });

  it("refuses BOARD_TOKEN, which would let anyone who reaches the port act as that copilot", () => {
    expect(() => loadConfig(env, ["--http"])).toThrow(/BOARD_TOKEN is for stdio only/);
  });

  it.each([
    [["--port", "7800"], /--port only goes with --http/],
    [["--http", "--port"], /--port needs a value/],
    [["--http", "--port", "--host"], /--port needs a value/],
    [["--http", "--port", "70000"], /--port must be a whole number/],
    [["--http", "--port", "7e3"], /--port must be a whole number/],
    [["--http", "--idle-minutes", "0"], /--idle-minutes must be a whole number/],
    [["--http", "--allow-origin", "*"], /not a URL/],
    [["--http", "--allow-origin", "http://localhost:6274/path"], /takes an origin/],
  ])("refuses %o", (argv, message) => {
    expect(() => loadConfig(board, argv)).toThrow(message);
  });
});
