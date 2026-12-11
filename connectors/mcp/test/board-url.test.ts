// Week 6, design decision 17: plain http:// to another machine is refused
// unless the network is declared private, and the token may come from the
// file `board worker join` wrote. The same in each TypeScript package.

import { describe, expect, it } from "vitest";

import { boardUrlProblem, isLoopback, tokenFrom, truthy } from "../src/board-url.js";

describe("boardUrlProblem", () => {
  it.each([
    "http://127.0.0.1:7700",
    "http://127.8.0.1",
    "http://localhost:7700/",
    "http://LOCALHOST",
    "http://board.localhost",
    "http://[::1]:7700",
    "https://board.example.com",
    "https://192.168.1.20",
  ])("accepts %s", (url) => {
    expect(boardUrlProblem(url, false)).toBeUndefined();
  });

  it.each([
    "http://192.168.1.20:7700",
    "http://board:7700",
    "http://board.example.com",
    "http://localhost.example.com",
    "http://0.0.0.0:7700",
    "http://[::2]",
  ])("refuses plain http to %s unless insecure", (url) => {
    expect(boardUrlProblem(url, false)).toMatch(/^refusing plain http:\/\//);
    expect(boardUrlProblem(url, true)).toBeUndefined();
  });

  it("refuses what is not an http(s) URL, without echoing it", () => {
    expect(boardUrlProblem("me:secret@127.0.0.1", true)).not.toContain("secret");
    expect(boardUrlProblem("ftp://board", true)).toBe("BOARD_URL must be an http or https URL");
    expect(boardUrlProblem("not a url", true)).toBe("BOARD_URL is not a URL");
  });

  it("names only the host when it refuses", () => {
    expect(boardUrlProblem("http://u:pw@10.0.0.2:7700/x", false)).not.toContain("pw");
  });

  it("knows loopback", () => {
    expect(isLoopback(new URL("http://127.0.0.1"))).toBe(true);
    expect(isLoopback(new URL("http://10.0.0.1"))).toBe(false);
  });
});

describe("tokenFrom", () => {
  it("prefers BOARD_TOKEN, then reads BOARD_TOKEN_FILE", () => {
    const read = (path: string) => (path === "/t" ? "mgt_file\n" : "");
    expect(tokenFrom({ BOARD_TOKEN: " mgt_env ", BOARD_TOKEN_FILE: "/t" }, read)).toBe("mgt_env");
    expect(tokenFrom({ BOARD_TOKEN_FILE: "/t" }, read)).toBe("mgt_file");
    expect(tokenFrom({}, read)).toBeUndefined();
  });

  it("says when the file is missing or empty", () => {
    const missing = () => {
      throw new Error("ENOENT");
    };
    expect(() => tokenFrom({ BOARD_TOKEN_FILE: "/nope" }, missing)).toThrow(/could not read BOARD_TOKEN_FILE \/nope/);
    expect(() => tokenFrom({ BOARD_TOKEN_FILE: "/empty" }, () => "  \n")).toThrow(/is empty/);
  });
});

describe("truthy", () => {
  it.each([
    ["1", true],
    ["TRUE", true],
    ["yes", true],
    ["on", true],
    ["0", false],
    ["", false],
    [undefined, false],
  ])("%s is %s", (value, expected) => {
    expect(truthy(value)).toBe(expected);
  });
});
