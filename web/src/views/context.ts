import type { Api, Policy, Session } from "../api";
import type { Route } from "../router";

/** What every view gets from the shell. */
export interface Ctx {
  api: Api;
  session: Session;
  /** Every task type, with whether this person may create it. */
  policies: Policy[];
  navigate: (route: Route) => void;
  /** Open the New task form, on a type if one is given. */
  newTask: (type?: string) => void;
  /** A short note in the corner, read out by screen readers. */
  say: (text: string) => void;
  /** Report a failed call: a lost session goes back to sign-in. */
  fail: (error: unknown) => void;
}

/** A view on the page. `refresh` reloads it in place; the shell calls it on a timer. */
export interface View {
  refresh?(): Promise<void>;
  dispose?(): void;
}
