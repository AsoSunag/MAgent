// The GitHub side of the intake: the issues of one repository, read and
// written with a token or as a GitHub App installed on it. The poller, the
// webhook and the write-back depend only on `IssueSource` and `IssueWriter`,
// so the tests run them against a fake.

import { createAppAuth } from "@octokit/auth-app";
import { Octokit } from "@octokit/rest";

import { turnFetch } from "./turn.js";

/** One issue, as the mapping needs it. */
export interface Issue {
  number: number;
  title: string;
  /** The issue's text: written by whoever opened it, so untrusted. */
  body: string;
  state: "open" | "closed";
  labels: string[];
  /** Who opened the issue. */
  author: string | null;
  /** RFC 3339; the poll cursor follows it. */
  updatedAt: string;
  url: string;
}

export interface IssueSource {
  /** `owner/repo`. */
  readonly repo: string;
  /**
   * The connector's own bot account, such as `magent-intake[bot]`, whose
   * issues and events are skipped; null when it signs in with a token.
   */
  botLogin(): Promise<string | null>;
  /**
   * Issues, not pull requests, updated at or after `since` (every issue
   * when absent), oldest update first.
   */
  issuesSince(since: string | undefined): AsyncIterable<Issue>;
}

/** A comment on an issue, as the write-back needs it. */
export interface IssueComment {
  id: number;
  body: string;
  author: string | null;
}

/**
 * What the write-back changes on an issue: its status comment, its
 * `magent:<state>` label and whether it is open. The tests use a fake.
 */
export interface IssueWriter {
  /** The issue as it is now, or null if it is gone. */
  issue(number: number): Promise<Issue | null>;
  comments(number: number): Promise<IssueComment[]>;
  createComment(number: number, body: string): Promise<void>;
  updateComment(id: number, body: string): Promise<void>;
  addLabel(number: number, label: string): Promise<void>;
  removeLabel(number: number, label: string): Promise<void>;
  close(number: number): Promise<void>;
}

/**
 * How the connector signs in to GitHub: a token (a fine-grained personal
 * access token limited to the repository, or any token with Issues read and
 * write), or a GitHub App installed on the repository.
 */
export type GitHubAuth =
  | { kind: "token"; token: string }
  | { kind: "app"; appId: string; privateKey: string; installationId?: number };

/** What `GitHubRepo.check` found. */
export interface SignInCheck {
  /** The account the connector writes as. */
  login: string;
  /** With an App: its installation on the repository. */
  installation?: { id: number; permissions: Record<string, string>; events: string[] };
  /** How many issues (or pull requests) the first page listed, at most 5. */
  issuesRead: number;
}

/**
 * What the App needs on the repository, as the installation reports it:
 * Issues read and write (Metadata read comes with every App). Each missing
 * one, as a line to print.
 */
export function missingPermissions(permissions: Readonly<Record<string, string>>): string[] {
  const missing: string[] = [];
  if (permissions.issues !== "write") {
    missing.push(`Issues: read and write (the installation has ${permissions.issues ?? "none"})`);
  }
  if (permissions.metadata === undefined) missing.push("Metadata: read-only");
  return missing;
}

export interface GitHubOptions {
  auth: GitHubAuth;
  /** Such as `https://api.github.com`. */
  baseUrl?: string;
  /** The `X-GitHub-Api-Version` to send; default `apiVersionFor(baseUrl)`. */
  apiVersion?: string;
}

/**
 * The REST API version every request asks for. Without one GitHub answers
 * as 2022-11-28, which it marked deprecated on 10 March 2026 (a
 * `Deprecation` header on the close, with `Sunset: 10 March 2028`). Nothing
 * the connector reads changed in 2026-03-10: it drops the singular
 * `assignee`, and the issues list still marks pull requests.
 */
export const GITHUB_API_VERSION = "2026-03-10";

/**
 * The API version to ask for: the one given (GITHUB_API_VERSION), else
 * `GITHUB_API_VERSION` on github.com and ghe.com, else none. A GitHub
 * Enterprise Server answers a version it does not know with 400, so there
 * the server's own default stands unless one is set.
 */
export function apiVersionFor(baseUrl: string | undefined, given?: string): string | undefined {
  if (given !== undefined) return given;
  if (baseUrl === undefined) return GITHUB_API_VERSION;
  try {
    const host = new URL(baseUrl).hostname;
    // github.com, and GitHub Enterprise Cloud with data residency
    // (`api.<subdomain>.ghe.com`), which follows github.com's versions.
    const cloud = host === "api.github.com" || /^api\.[a-z0-9-]+\.ghe\.com$/.test(host);
    return cloud ? GITHUB_API_VERSION : undefined;
  } catch {
    return undefined;
  }
}

/** One repository's issues, read and written through the REST API. */
export class GitHubRepo implements IssueSource, IssueWriter {
  private readonly owner: string;
  private readonly name: string;
  private client: Promise<Octokit> | undefined;
  private bot: Promise<string | null> | undefined;
  private self: Promise<string> | undefined;

  constructor(
    readonly repo: string,
    private readonly options: GitHubOptions,
  ) {
    const [owner, name] = splitRepo(repo);
    this.owner = owner;
    this.name = name;
  }

  /**
   * The App's bot account (`<slug>[bot]`). A token has none: it acts as a
   * person, whose own issues and label changes must still count, so the
   * connector tells its own writes apart by their marker instead.
   */
  async botLogin(): Promise<string | null> {
    const auth = this.options.auth;
    if (auth.kind === "token") return null;
    this.bot ??= forgetOnFailure(
      (async () => {
        const { data } = await this.appClient(auth).rest.apps.getAuthenticated();
        if (!data?.slug) throw new Error("GET /app answered without the App's slug");
        return `${data.slug}[bot]`;
      })(),
      () => (this.bot = undefined),
    );
    return this.bot;
  }

  /**
   * The account the connector writes as: the token's user (`GET /user`),
   * or the App's bot account. The write-back takes only its own comment as
   * the status comment.
   */
  async selfLogin(): Promise<string> {
    if (this.options.auth.kind === "app") {
      const bot = await this.botLogin();
      if (bot === null) throw new Error("the App has no bot account");
      return bot;
    }
    this.self ??= forgetOnFailure(
      (async () => {
        const { data } = await (await this.octokit()).rest.users.getAuthenticated();
        return data.login;
      })(),
      () => (this.self = undefined),
    );
    return this.self;
  }

  /**
   * Sign in and read, writing nothing: who the connector is, the App's
   * installation on the repository with what it may do, and how many
   * issues one page lists. `github-intake --check` prints it.
   */
  async check(): Promise<SignInCheck> {
    const auth = this.options.auth;
    const login = await this.selfLogin();
    let installation: SignInCheck["installation"];
    if (auth.kind === "app") {
      const { data } = await this.appClient(auth).rest.apps.getRepoInstallation({
        owner: this.owner,
        repo: this.name,
      });
      if (auth.installationId !== undefined && auth.installationId !== data.id) {
        throw new Error(
          `GITHUB_INSTALLATION_ID is ${String(auth.installationId)}, but the App's installation on ${this.repo} is ${String(data.id)}`,
        );
      }
      installation = {
        id: data.id,
        permissions: { ...data.permissions },
        events: data.events,
      };
    }
    const octokit = await this.octokit();
    const { data } = await octokit.rest.issues.listForRepo({
      owner: this.owner,
      repo: this.name,
      state: "all",
      per_page: 5,
    });
    return installation === undefined
      ? { login, issuesRead: data.length }
      : { login, installation, issuesRead: data.length };
  }

  async *issuesSince(since: string | undefined): AsyncIterable<Issue> {
    const octokit = await this.octokit();
    const pages = octokit.paginate.iterator(octokit.rest.issues.listForRepo, {
      owner: this.owner,
      repo: this.name,
      state: "all",
      sort: "updated",
      direction: "asc",
      per_page: 100,
      ...(since === undefined ? {} : { since }),
    });
    for await (const { data } of pages) {
      for (const issue of data) {
        // The issues API lists pull requests too.
        if (issue.pull_request !== undefined) continue;
        yield toIssue(issue);
      }
    }
  }

  async issue(number: number): Promise<Issue | null> {
    const octokit = await this.octokit();
    try {
      const { data } = await octokit.rest.issues.get({
        owner: this.owner,
        repo: this.name,
        issue_number: number,
      });
      return data.pull_request === undefined ? toIssue(data) : null;
    } catch (error) {
      if (status(error) === 404 || status(error) === 410) return null;
      throw error;
    }
  }

  async comments(number: number): Promise<IssueComment[]> {
    const octokit = await this.octokit();
    const comments: IssueComment[] = [];
    const pages = octokit.paginate.iterator(octokit.rest.issues.listComments, {
      owner: this.owner,
      repo: this.name,
      issue_number: number,
      per_page: 100,
    });
    for await (const { data } of pages) {
      for (const c of data)
        comments.push({ id: c.id, body: c.body ?? "", author: c.user?.login ?? null });
    }
    return comments;
  }

  async createComment(number: number, body: string): Promise<void> {
    const octokit = await this.octokit();
    await octokit.rest.issues.createComment({
      owner: this.owner,
      repo: this.name,
      issue_number: number,
      body,
    });
  }

  async updateComment(id: number, body: string): Promise<void> {
    const octokit = await this.octokit();
    await octokit.rest.issues.updateComment({
      owner: this.owner,
      repo: this.name,
      comment_id: id,
      body,
    });
  }

  async addLabel(number: number, label: string): Promise<void> {
    const octokit = await this.octokit();
    await octokit.rest.issues.addLabels({
      owner: this.owner,
      repo: this.name,
      issue_number: number,
      labels: [label],
    });
  }

  async removeLabel(number: number, label: string): Promise<void> {
    const octokit = await this.octokit();
    try {
      await octokit.rest.issues.removeLabel({
        owner: this.owner,
        repo: this.name,
        issue_number: number,
        name: label,
      });
    } catch (error) {
      // Already gone: someone removed it by hand.
      if (status(error) !== 404) throw error;
    }
  }

  async close(number: number): Promise<void> {
    const octokit = await this.octokit();
    await octokit.rest.issues.update({
      owner: this.owner,
      repo: this.name,
      issue_number: number,
      state: "closed",
      state_reason: "completed",
    });
  }

  /** Authenticated as the App itself (a JWT): only for App-level reads. */
  private appClient(auth: Extract<GitHubAuth, { kind: "app" }>): Octokit {
    return new Octokit({
      authStrategy: createAppAuth,
      auth: { appId: auth.appId, privateKey: auth.privateKey },
      ...this.base(),
    });
  }

  /** The client for the repository: the token, or the App's installation. */
  private async octokit(): Promise<Octokit> {
    const auth = this.options.auth;
    if (auth.kind === "token") {
      this.client ??= Promise.resolve(new Octokit({ auth: auth.token, ...this.base() }));
      return this.client;
    }
    this.client ??= forgetOnFailure(
      (async () => {
        let installationId = auth.installationId;
        if (installationId === undefined) {
          const { data } = await this.appClient(auth).rest.apps.getRepoInstallation({
            owner: this.owner,
            repo: this.name,
          });
          installationId = data.id;
        }
        return new Octokit({
          authStrategy: createAppAuth,
          auth: { appId: auth.appId, privateKey: auth.privateKey, installationId },
          ...this.base(),
        });
      })(),
      () => (this.client = undefined),
    );
    return this.client;
  }

  /**
   * What every client shares: the API URL, and requests that carry the
   * turn's signal and ask for the API version (`apiVersionFor`). The App's own requests
   * (its JWT reads and installation tokens) go through the same fetch.
   */
  private base(): { baseUrl?: string; request: { fetch: typeof fetch } } {
    const version = apiVersionFor(this.options.baseUrl, this.options.apiVersion);
    const fetch = turnFetch();
    const request = { fetch: version === undefined ? fetch : versionedFetch(fetch, version) };
    return this.options.baseUrl === undefined
      ? { request }
      : { baseUrl: this.options.baseUrl, request };
  }
}

/** `fetch` with the `X-GitHub-Api-Version` header set on every request. */
export function versionedFetch(base: typeof fetch, version: string): typeof fetch {
  return (input, init) => {
    // A Request's own headers count too, unless `init` replaces them.
    const headers = new Headers(init?.headers ?? (input instanceof Request ? input.headers : undefined));
    headers.set("x-github-api-version", version);
    return base(input, { ...init, headers });
  };
}

/**
 * Cache `promise`, but call `forget` if it fails, so a lookup that was
 * aborted with its turn or timed out is tried again on the next call
 * instead of failing every later one.
 */
function forgetOnFailure<T>(promise: Promise<T>, forget: () => void): Promise<T> {
  promise.catch(forget);
  return promise;
}

/** The fields of a REST issue (or a webhook payload's `issue`) the intake reads. */
export interface RestIssue {
  number: number;
  title: string;
  body?: string | null;
  state: string;
  labels: (string | { name?: string | null })[];
  user?: { login: string } | null;
  updated_at: string;
  html_url: string;
}

export function toIssue(issue: RestIssue): Issue {
  return {
    number: issue.number,
    title: issue.title,
    body: issue.body ?? "",
    state: issue.state === "closed" ? "closed" : "open",
    labels: issue.labels.map((l) => (typeof l === "string" ? l : (l.name ?? ""))),
    author: issue.user?.login ?? null,
    updatedAt: issue.updated_at,
    url: issue.html_url,
  };
}

function status(error: unknown): number | undefined {
  return typeof error === "object" &&
    error !== null &&
    "status" in error &&
    typeof error.status === "number"
    ? error.status
    : undefined;
}

/** `owner/repo` into its two parts; throws on anything else. */
export function splitRepo(repo: string): [string, string] {
  const match = /^([A-Za-z0-9-]+)\/([A-Za-z0-9._-]+)$/.exec(repo);
  if (match?.[1] === undefined || match[2] === undefined) {
    throw new Error(`${JSON.stringify(repo)} is not owner/repo`);
  }
  return [match[1], match[2]];
}
