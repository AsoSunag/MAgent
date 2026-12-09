// The GitHub side of the intake: the issues of one repository, read as a
// GitHub App installed on it. The poller depends only on `IssueSource`, so
// the tests run it against a fake.

import { createAppAuth } from "@octokit/auth-app";
import { Octokit } from "@octokit/rest";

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
  /** The App's own account, such as `magent-intake[bot]`, whose issues are skipped. */
  botLogin(): Promise<string>;
  /**
   * Issues, not pull requests, updated at or after `since` (every issue
   * when absent), oldest update first.
   */
  issuesSince(since: string | undefined): AsyncIterable<Issue>;
}

export interface AppCredentials {
  appId: string;
  privateKey: string;
  /** Looked up from the repository when absent. */
  installationId?: number;
  /** Such as `https://api.github.com`. */
  baseUrl?: string;
}

/** The repository's issues, read with a GitHub App installation token. */
export class GitHubAppSource implements IssueSource {
  private readonly owner: string;
  private readonly name: string;
  private installation: Promise<Octokit> | undefined;
  private bot: Promise<string> | undefined;

  constructor(
    readonly repo: string,
    private readonly credentials: AppCredentials,
  ) {
    const [owner, name] = splitRepo(repo);
    this.owner = owner;
    this.name = name;
  }

  async botLogin(): Promise<string> {
    this.bot ??= (async () => {
      const { data } = await this.appClient().rest.apps.getAuthenticated();
      if (!data?.slug) throw new Error("GET /app answered without the App's slug");
      return `${data.slug}[bot]`;
    })();
    return this.bot;
  }

  async *issuesSince(since: string | undefined): AsyncIterable<Issue> {
    const octokit = await this.installationClient();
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
        yield {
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
    }
  }

  /** Authenticated as the App itself (a JWT): only for App-level reads. */
  private appClient(): Octokit {
    return new Octokit({
      authStrategy: createAppAuth,
      auth: { appId: this.credentials.appId, privateKey: this.credentials.privateKey },
      ...this.base(),
    });
  }

  /** Authenticated as the App's installation on the repository. */
  private async installationClient(): Promise<Octokit> {
    this.installation ??= (async () => {
      let installationId = this.credentials.installationId;
      if (installationId === undefined) {
        const { data } = await this.appClient().rest.apps.getRepoInstallation({
          owner: this.owner,
          repo: this.name,
        });
        installationId = data.id;
      }
      return new Octokit({
        authStrategy: createAppAuth,
        auth: {
          appId: this.credentials.appId,
          privateKey: this.credentials.privateKey,
          installationId,
        },
        ...this.base(),
      });
    })();
    return this.installation;
  }

  private base(): { baseUrl?: string } {
    return this.credentials.baseUrl === undefined ? {} : { baseUrl: this.credentials.baseUrl };
  }
}

/** `owner/repo` into its two parts; throws on anything else. */
export function splitRepo(repo: string): [string, string] {
  const match = /^([A-Za-z0-9-]+)\/([A-Za-z0-9._-]+)$/.exec(repo);
  if (match?.[1] === undefined || match[2] === undefined) {
    throw new Error(`${JSON.stringify(repo)} is not owner/repo`);
  }
  return [match[1], match[2]];
}
