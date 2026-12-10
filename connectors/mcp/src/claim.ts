// The claim context (design decision 12, point 5): a claim made through
// this server leaves `.magent/claim.json` in the session's directory, as
// `board claim` does (crates/magent-cli/src/claim.rs), so `board transcript
// hook` finds it when the Claude Code session ends and uploads the
// session's transcript to the claim. Same file, same fields, same
// `.gitignore`, so the CLI's flow works unchanged.

import { chmod, mkdir, readFile, rm, writeFile } from "node:fs/promises";
import { join } from "node:path";

export const DIR = ".magent";
export const FILE = "claim.json";

/** What `.magent/claim.json` holds; the CLI's `ClaimFile`. */
export interface ClaimFile {
  board: string;
  task: string;
  lease: string;
  upload_token: string;
  expires_at: string;
}

/** Write the claim context in `dir`, replacing any earlier one. Its path. */
export async function writeClaim(dir: string, claim: ClaimFile): Promise<string> {
  const magent = join(dir, DIR);
  await mkdir(magent, { recursive: true });
  await writeFile(join(magent, ".gitignore"), "*\n");
  const path = join(magent, FILE);
  // Owner-only from the start where the platform has modes; chmod again in
  // case the file was already there with wider ones.
  await writeFile(path, `${JSON.stringify(claim, null, 2)}\n`, { mode: 0o600 });
  if (process.platform !== "win32") await chmod(path, 0o600);
  return path;
}

/** Remove the claim context in `dir` if it is for `lease`: the claim ended. Its path, if removed. */
export async function forgetClaim(dir: string, lease: string): Promise<string | undefined> {
  const path = join(dir, DIR, FILE);
  let claim: Partial<ClaimFile>;
  try {
    claim = JSON.parse(await readFile(path, "utf8")) as Partial<ClaimFile>;
  } catch {
    return undefined;
  }
  if (claim.lease !== lease) return undefined;
  await rm(path, { force: true });
  return path;
}
